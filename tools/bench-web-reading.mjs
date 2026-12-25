#!/usr/bin/env node
/**
 * Real public-project fixed-snapshot Web reading benchmark (#161).
 *
 * Runs frozen human reading tasks against the shipped Web UI in real Chromium,
 * a real TCP `xref serve --snapshot`, and the pinned real Linux v6.12
 * kernel/sched seven-file slice. All expected values are verified against raw
 * `git show` blob bytes of the hash-pinned upstream files (never derived from
 * the UI under test). Output is a new report file or stdout (never overwrites
 * existing files) and never modifies the source corpus/index inputs.
 */

import { spawn, spawnSync } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { performance } from 'node:perf_hooks'

const SCRIPT_PATH = fileURLToPath(import.meta.url)
const TOOLS_DIR = path.dirname(SCRIPT_PATH)
const ROOT = path.resolve(TOOLS_DIR, '..')
const TASKS_PATH = path.join(TOOLS_DIR, 'real-project-web-reading.tasks.json')
const CORPUS_MANIFEST_PATH = path.join(ROOT, 'docs', 'data', 'linux-v6.12-sched.manifest.json')
const DEFAULT_STATIC = path.join(ROOT, 'web', 'dist')
const SCHEMA = 'openxref-web-reading-benchmark-v1'
const DIRTY_MARKER = 'DIRTY_LIVE_ONLY_WEB_BENCH_61c2'

class BenchError extends Error {
  constructor(code, message, details = undefined) {
    super(message)
    this.name = 'BenchError'
    this.code = code
    this.details = details
  }
}

function fail(code, message, details) {
  throw new BenchError(code, message, details)
}

function parseArgs(argv) {
  const args = {
    binary: process.env.XREF_BIN || '',
    corpus: '',
    fetch: false,
    webDist: DEFAULT_STATIC,
    out: '-',
    repeats: 3,
    warmup: 1,
    timeoutMs: 20000,
    channel: process.env.CI ? '' : 'chrome',
  }
  const take = (i, name) => {
    if (i + 1 >= argv.length) fail('invalid_argument', `${name} requires a value`)
    return argv[i + 1]
  }
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i]
    if (a === '--binary') { args.binary = take(i, a); i += 1 }
    else if (a === '--corpus') { args.corpus = take(i, a); i += 1 }
    else if (a === '--fetch') args.fetch = true
    else if (a === '--web-dist') { args.webDist = take(i, a); i += 1 }
    else if (a === '--out' || a === '--output') { args.out = take(i, a); i += 1 }
    else if (a === '--repeats') { args.repeats = Number(take(i, a)); i += 1 }
    else if (a === '--warmup') { args.warmup = Number(take(i, a)); i += 1 }
    else if (a === '--timeout-ms') { args.timeoutMs = Number(take(i, a)); i += 1 }
    else if (a === '--channel') { args.channel = take(i, a); i += 1 }
    else if (a === '--help' || a === '-h') {
      console.log(`usage: node tools/bench-web-reading.mjs [options]
  --binary PATH       clean xref binary (default: $XREF_BIN or target/release/xref)
  --corpus DIR        directory containing the pinned 7-file real Linux slice
  --fetch             download the pinned raw files from GitHub into temp storage
  --web-dist DIR      clean built Web UI (default: web/dist)
  --out PATH|-        new report target (refuses to overwrite) or stdout default
  --repeats N         measured warm repeats (default 3, minimum 3)
  --warmup N          discarded warmup passes (default 1)
  --channel NAME      Playwright browser channel (default: chrome locally, bundled in CI)`)
      process.exit(0)
    } else {
      fail('invalid_argument', `unknown argument: ${a}`)
    }
  }
  if (!Number.isInteger(args.repeats) || args.repeats < 3) {
    fail('invalid_argument', '--repeats must be an integer >= 3')
  }
  if (!Number.isInteger(args.warmup) || args.warmup < 0) {
    fail('invalid_argument', '--warmup must be an integer >= 0')
  }
  if (!Number.isFinite(args.timeoutMs) || args.timeoutMs <= 0) {
    fail('invalid_argument', '--timeout-ms must be positive')
  }
  if (!args.binary) {
    args.binary = path.join(ROOT, 'target', 'release', process.platform === 'win32' ? 'xref.exe' : 'xref')
  }
  args.binary = path.resolve(args.binary)
  args.webDist = path.resolve(args.webDist)
  if (!fs.existsSync(args.binary)) fail('binary_not_found', `binary not found: ${args.binary}`)
  if (!fs.existsSync(path.join(args.webDist, 'index.html'))) {
    fail('web_dist_not_found', `missing built Web UI at ${args.webDist}; run npm run build in web/ first`)
  }
  if (args.out !== '-') {
    const target = path.resolve(args.out)
    const parent = path.dirname(target)
    if (!fs.existsSync(parent)) fail('output_parent_missing', `output directory does not exist: ${parent}`)
    if (fs.existsSync(target)) {
      fail('output_exists', `refusing to overwrite existing output target: ${target}`)
    }
    if (fs.statSync(parent).isFile()) fail('output_invalid', `output parent is a file: ${parent}`)
    args.out = target
  }
  if (!args.corpus && !args.fetch) {
    fail('corpus_required', 'provide --corpus DIR with the pinned real slice or --fetch')
  }
  if (args.corpus) args.corpus = path.resolve(args.corpus)
  return args
}

function runChecked(command, args, opts = {}) {
  const result = spawnSync(command, args, {
    cwd: opts.cwd,
    env: opts.env ? { ...process.env, ...opts.env } : process.env,
    encoding: opts.encoding,
    timeout: opts.timeout || 120000,
    maxBuffer: 64 * 1024 * 1024,
  })
  if (result.status !== 0) {
    fail(
      'command_failed',
      `${command} ${args.join(' ')} failed (${result.status})`,
      {
        stdout: String(result.stdout ?? '').slice(-2000),
        stderr: String(result.stderr ?? '').slice(-2000),
      },
    )
  }
  return result.stdout
}

function sha256Hex(data) {
  return crypto.createHash('sha256').update(data).digest('hex')
}

function gitBlobSha1(data) {
  return crypto.createHash('sha1').update(Buffer.concat([Buffer.from(`blob ${data.length}\0`, 'utf8'), data])).digest('hex')
}

function median(values) {
  const sorted = [...values].sort((a, b) => a - b)
  const mid = Math.floor(sorted.length / 2)
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2
}

function minMedianMax(values) {
  const rounded = values.map((v) => Number(v.toFixed(3)))
  return {
    samples: rounded,
    min_ms: Math.min(...rounded),
    median_ms: Number(median(rounded).toFixed(3)),
    max_ms: Math.max(...rounded),
  }
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

async function fetchBytes(url) {
  let lastError = null
  for (let attempt = 0; attempt < 3; attempt += 1) {
    try {
      const response = await fetch(url, {
        redirect: 'follow',
        signal: AbortSignal.timeout(60000),
        headers: { 'user-agent': 'openxref-web-reading-benchmark/1' },
      })
      if (!response.ok) throw new Error(`HTTP ${response.status}`)
      return Buffer.from(await response.arrayBuffer())
    } catch (error) {
      lastError = error
      await sleep(200 * (attempt + 1))
    }
  }
  fail('corpus_fetch_failed', `failed to fetch ${url}: ${String(lastError)}`)
}

async function loadCorpusFiles(args, manifest, workDir) {
  const files = new Map()
  const sourceDir = args.fetch ? path.join(workDir, 'fetched-corpus') : args.corpus
  for (const entry of manifest.corpus.files) {
    const rel = entry.path
    const local = path.join(sourceDir, ...rel.split('/'))
    let data
    if (args.fetch) {
      if (!fs.existsSync(local)) {
        const url = manifest.corpus.source_template.replace('{path}', rel)
        data = await fetchBytes(url)
        fs.mkdirSync(path.dirname(local), { recursive: true })
        fs.writeFileSync(local, data)
      } else {
        data = fs.readFileSync(local)
      }
    } else {
      if (!fs.existsSync(local)) fail('corpus_missing_file', `missing pinned corpus file: ${local}`)
      data = fs.readFileSync(local)
    }
    if (data.length !== entry.bytes) {
      fail('corpus_hash_mismatch', `${rel}: expected ${entry.bytes} bytes, got ${data.length}`)
    }
    if (sha256Hex(data) !== entry.sha256) {
      fail('corpus_hash_mismatch', `${rel}: sha256 does not match pinned upstream manifest`)
    }
    if (gitBlobSha1(data) !== entry.git_blob_sha1) {
      fail('corpus_hash_mismatch', `${rel}: git blob sha1 does not match pinned upstream manifest`)
    }
    files.set(rel, data)
  }
  return files
}

function createCaptureRepo(workDir, files) {
  const repo = path.join(workDir, 'capture-repo')
  fs.mkdirSync(repo, { recursive: true })
  for (const [rel, data] of files) {
    const dest = path.join(repo, ...rel.split('/'))
    fs.mkdirSync(path.dirname(dest), { recursive: true })
    fs.writeFileSync(dest, data)
  }
  runChecked('git', ['init', '-q'], { cwd: repo })
  runChecked('git', ['config', 'user.name', 'OpenXref Web Reading Benchmark'], { cwd: repo })
  runChecked('git', ['config', 'user.email', 'web-reading-bench@example.test'], { cwd: repo })
  runChecked('git', ['config', 'core.autocrlf', 'false'], { cwd: repo })
  runChecked('git', ['config', 'commit.gpgsign', 'false'], { cwd: repo })
  runChecked('git', ['add', '-A'], { cwd: repo })
  const fixedEnv = {
    GIT_AUTHOR_DATE: '2025-12-31T00:00:00Z',
    GIT_COMMITTER_DATE: '2025-12-31T00:00:00Z',
  }
  runChecked('git', ['commit', '-q', '-m', 'pinned real Linux v6.12 kernel/sched slice'], { cwd: repo, env: fixedEnv })
  const captureCommit = runChecked('git', ['rev-parse', 'HEAD'], { cwd: repo, encoding: 'utf8' }).trim()
  return { repo, captureCommit }
}

function rawGitBlob(repo, commit, rel) {
  const out = spawnSync('git', ['-C', repo, 'show', `${commit}:${rel}`], {
    timeout: 60000,
    maxBuffer: 64 * 1024 * 1024,
  })
  if (out.status !== 0) fail('git_show_failed', `git show ${commit}:${rel} failed: ${String(out.stderr)}`)
  return Buffer.from(out.stdout)
}

function lineRecord(blob, line0) {
  const lines = blob.toString('utf8').split('\n')
  if (line0 < 0 || line0 >= lines.length) fail('truth_mismatch', `line ${line0} out of range`)
  const lineBytes = Buffer.from(lines[line0], 'utf8')
  const prefixBytes = Buffer.byteLength(lines.slice(0, line0).join('\n') + (line0 > 0 ? '\n' : ''), 'utf8')
  return {
    text: lines[line0],
    sha256: sha256Hex(lineBytes),
    startByte: prefixBytes,
    endByte: prefixBytes + lineBytes.length,
  }
}

function utf16Length(text) {
  return text.length
}

function literalMatches(blob, needle, limit = 20) {
  const data = blob
  const nb = Buffer.from(needle, 'utf8')
  const text = data.toString('utf8')
  const hits = []
  let seen = 0
  let from = 0
  for (;;) {
    const pos = data.indexOf(nb, from)
    if (pos < 0) break
    seen += 1
    if (hits.length < limit) {
      const before = data.subarray(0, pos).toString('utf8')
      const line0 = (before.match(/\n/g) || []).length
      const lineStart = before.lastIndexOf('\n') + 1
      const char = utf16Length(before.slice(lineStart))
      hits.push({
        path: '',
        line0,
        line1: line0 + 1,
        start_character: char,
        end_character: char + utf16Length(needle),
        start_byte: pos,
        end_byte: pos + nb.length,
      })
    }
    from = pos + 1
  }
  return { hits, seen }
}

function verifyFrozenTruth(tasksDoc, repo, captureCommit, manifest) {
  const blobs = new Map()
  const fileRecords = []
  for (const entry of manifest.corpus.files) {
    const data = rawGitBlob(repo, captureCommit, entry.path)
    if (sha256Hex(data) !== entry.sha256) fail('truth_mismatch', `${entry.path}: git show sha256 mismatch`)
    if (gitBlobSha1(data) !== entry.git_blob_sha1) fail('truth_mismatch', `${entry.path}: git show blob sha1 mismatch`)
    blobs.set(entry.path, data)
    fileRecords.push({
      path: entry.path,
      bytes: data.length,
      sha256: entry.sha256,
      git_blob_sha1: entry.git_blob_sha1,
    })
  }
  const corpus = tasksDoc.corpus
  if (
    corpus.commit !== manifest.corpus.commit ||
    corpus.repository !== manifest.corpus.repository ||
    corpus.file_count !== manifest.corpus.files.length ||
    corpus.total_bytes !== manifest.corpus.files.reduce((n, e) => n + e.bytes, 0) ||
    corpus.digest_sha256 !== manifest.corpus.digest_sha256 ||
    JSON.stringify(corpus.slice_paths) !== JSON.stringify(manifest.corpus.files.map((e) => e.path))
  ) {
    fail('truth_mismatch', 'task manifest corpus identity does not match pinned public corpus manifest')
  }
  const byId = new Map(tasksDoc.tasks.map((t) => [t.id, t]))
  const assert = (cond, msg) => { if (!cond) fail('truth_mismatch', msg) }

  // W1
  const w1 = byId.get('search_definition_read').truth
  const w1Line = lineRecord(blobs.get(w1.hit_path), w1.hit_line0)
  const w1Text = w1Line.text
  const w1Idx = w1Text.indexOf(w1.symbol)
  assert(w1Idx >= 0 && w1Text === w1.line_text, 'W1 line text/symbol mismatch')
  assert(lineRecord(blobs.get(w1.hit_path), w1.hit_line0).sha256 === w1.line_sha256, 'W1 line hash mismatch')
  assert(w1.start_character === w1Idx && w1.end_character === w1Idx + w1.symbol.length, 'W1 UTF-16 coordinates mismatch')
  assert(w1.start_byte === w1Line.startByte + Buffer.byteLength(w1Text.slice(0, w1Idx)) && w1.end_byte === w1Line.startByte + Buffer.byteLength(w1Text.slice(0, w1Idx + w1.symbol.length)), 'W1 byte coordinates mismatch')
  for (const ctx of w1.context) {
    const rec = lineRecord(blobs.get(w1.hit_path), ctx.line0)
    assert(rec.text === ctx.text && rec.sha256 === ctx.sha256, `W1 context line ${ctx.line1} mismatch`)
  }
  // W2
  const w2 = byId.get('long_file_outline_find').truth
  const fair = blobs.get('kernel/sched/fair.c')
  const w2Open = lineRecord(fair, w2.open_hit_line0)
  assert(w2Open.text === w2.open_hit_line_text && w2Open.sha256 === w2.open_hit_line_sha256, 'W2 open hit line mismatch')
  const findOracle = literalMatches(fair, w2.find_needle, w2.find_limit)
  const normalizedOracleEntries = findOracle.hits.map((e) => ({ ...e, path: 'kernel/sched/fair.c' }))
  assert(JSON.stringify(normalizedOracleEntries) === JSON.stringify(w2.find_entries), 'W2 frozen literal entries do not match raw git blob bytes')
  assert(w2.find_matches_seen === 21 && findOracle.seen >= 21, 'W2 matches_seen/truncation mismatch')
  const stableEntries = w2.find_entries.map((e) => Object.fromEntries(
    Object.entries(e).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)),
  ))
  assert(sha256Hex(Buffer.from(JSON.stringify(stableEntries))) === w2.find_entries_sha256, 'W2 frozen entries sha256 mismatch')
  const w2Sel = w2.selected_entry
  assert(w2.find_entries[w2.selected_find_index].line0 === w2Sel.line0, 'W2 selected index mismatch')
  const w2SelRec = lineRecord(fair, w2Sel.line0)
  assert(w2SelRec.text === w2.target_window.line_text && w2SelRec.sha256 === w2.target_window.line_sha256, 'W2 selected target line mismatch')
  // W3
  const w3 = byId.get('ambiguous_candidate_selection').truth
  assert(w3.candidate_count === w3.candidate_definitions.length && w3.candidate_count === 2, 'W3 candidate count mismatch')
  for (const cand of w3.candidate_definitions) {
    const line = lineRecord(fair, cand.line0)
    assert(line.text.includes('update_load_avg'), `W3 candidate line ${cand.line1} mismatch`)
    const loc = `${cand.path}:${cand.line1}:${cand.start_character + 1} · definition`
    assert(w3.candidate_loc_labels.includes(loc), `W3 candidate loc label mismatch: ${loc}`)
  }
  assert(lineRecord(fair, w3.selected_definition.line0).text === w3.selected_definition.line_text, 'W3 selected definition mismatch')
  assert(lineRecord(fair, w3.hit_line0).text === w3.hit_line_text, 'W3 hit line mismatch')
  // W4
  const w4 = byId.get('refs_preview_and_return').truth
  const w4Def = lineRecord(fair, w4.definition.line0)
  assert(w4Def.text === w4.definition.line_text && w4Def.sha256 === w4.definition.line_sha256, 'W4 definition line mismatch')
  assert(w4.refs.length === 2, 'W4 ref count mismatch')
  for (const ref of w4.refs) {
    const rec = lineRecord(fair, ref.line0)
    assert(rec.text === ref.line_text && rec.text.includes('detach_task('), `W4 ref line ${ref.line1} mismatch`)
    const col = rec.text.indexOf('detach_task')
    assert(ref.start_character === col && ref.end_character === col + 'detach_task'.length, `W4 ref UTF-16 mismatch line ${ref.line1}`)
    const loc = `kernel/sched/fair.c:${ref.line1}:${ref.start_character + 1}`
    assert(w4.ref_loc_labels.includes(loc), `W4 ref loc label mismatch ${loc}`)
  }
  for (const [i, preview] of w4.preview.lines.entries()) {
    const rec = lineRecord(fair, w4.preview.window_start_line + i)
    assert(rec.text === preview.text && rec.sha256 === preview.sha256 && w4.preview.window_start_line + i === preview.line0, `W4 preview line ${preview.line0 + 1} mismatch`)
  }
  assert(w4.after_ref_click_line_text === lineRecord(fair, w4.after_ref_click_line1 - 1).text, 'W4 ref target line mismatch')
  assert(w4.after_back_line_text === w4Def.text, 'W4 back line mismatch')
  // W5
  const w5 = byId.get('permalink_new_page').truth
  assert(w5.definition_line_text === w4Def.text && w5.reproduced_line_text === w4Def.text, 'W5 line text mismatch')
  assert(w5.expected_permalink_params.path === 'kernel/sched/fair.c' && w5.expected_permalink_params.line === String(w5.definition_line1) && w5.expected_permalink_params.char === '13', 'W5 permalink params mismatch')
  // W6
  const w6 = byId.get('negative_controls').truth
  const decl = w6.partial_declaration_only
  assert(lineRecord(fair, decl.hit_line0).text === decl.hit_line_text, 'W6 hit line mismatch')
  const peltH = blobs.get('kernel/sched/pelt.h')
  const declLine = lineRecord(peltH, decl.declaration_line0)
  assert(declLine.text === decl.declaration_line_text && declLine.text.includes('__update_load_avg_se'), 'W6 declaration line mismatch')
  assert(decl.declaration_loc_label === `kernel/sched/pelt.h:5:5`, 'W6 declaration loc mismatch')
  return { blobs, fileRecords }
}

function freePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer()
    srv.once('error', reject)
    srv.listen(0, '127.0.0.1', () => {
      const port = srv.address().port
      srv.close(() => resolve(port))
    })
  })
}

async function startServer(binary, index, repo, snapshot, staticDir, timeoutMs) {
  const port = await freePort()
  let logs = ''
  const child = spawn(binary, [
    'serve', '-i', index, '--root', repo, '--snapshot', snapshot,
    '--static-dir', staticDir, '-p', String(port), '--bind', '127.0.0.1',
  ], { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
  child.stdout?.on('data', (chunk) => { logs += String(chunk) })
  child.stderr?.on('data', (chunk) => { logs += String(chunk) })
  const url = `http://127.0.0.1:${port}`
  const deadline = performance.now() + timeoutMs
  for (;;) {
    if (child.exitCode != null) fail('server_exited', `xref serve exited early (${child.exitCode})`, { logs })
    try {
      const response = await fetch(`${url}/api/v1/health`)
      if (response.ok) {
        const body = await response.json()
        if (body.ready === true) return { child, url, logs: () => logs, port }
      }
    } catch {}
    if (performance.now() > deadline) {
      child.kill()
      fail('server_timeout', 'xref serve did not become ready', { logs })
    }
    await sleep(100)
  }
}

async function stopServer(server) {
  if (!server?.child || server.child.exitCode != null) return
  const child = server.child
  child.kill()
  await new Promise((resolve) => {
    const timer = setTimeout(() => { child.kill('SIGKILL'); resolve() }, 3000)
    child.once('exit', () => { clearTimeout(timer); resolve() })
  })
}

function newBucket(phase) {
  return {
    phase,
    requests: 0,
    failed_requests: 0,
    no_body_requests: 0,
    bytes_unknown_requests: 0,
    total_response_bytes: 0,
    api_requests: 0,
    api_response_bytes: 0,
    exchanges: [],
    inflight: 0,
    pending: [],
    captured: {},
  }
}

class BrowserMeter {
  constructor(options = {}) {
    this.bucket = newBucket('idle')
    this.failClosed = options.failClosed !== false
    this.records = new WeakMap()
    this.sequence = 0
  }

  begin(phase) {
    this.bucket = newBucket(phase)
    return this.bucket
  }

  attach(context) {
    context.on('request', (request) => {
      let u
      try { u = new URL(request.url()) } catch { return }
      if (u.protocol !== 'http:' && u.protocol !== 'https:') return
      const bucket = this.bucket
      const api = u.pathname.startsWith('/api/v1/')
      const record = {
        seq: ++this.sequence,
        method: request.method(),
        path: u.pathname,
        status: null,
        bytes: null,
        api,
        failed: false,
        failure: null,
        body_available: false,
        body_unavailable_reason: null,
        error: null,
      }
      bucket.exchanges.push(record)
      bucket.requests += 1
      bucket.inflight += 1
      if (api) bucket.api_requests += 1
      this.records.set(request, { bucket, record, settled: false })
    })
    const settleRequest = (request) => {
      const entry = this.records.get(request)
      if (!entry || entry.settled) return
      entry.settled = true
      entry.bucket.inflight = Math.max(0, entry.bucket.inflight - 1)
    }
    const markFailed = (entry, failure, reason) => {
      const { bucket, record } = entry
      if (record.failed) return
      record.failed = true
      record.failure = failure || 'requestfailed'
      record.error = record.failure
      record.bytes = null
      record.body_available = false
      record.body_unavailable_reason = reason
      bucket.failed_requests += 1
      bucket.bytes_unknown_requests += 1
    }
    context.on('requestfinished', settleRequest)
    context.on('requestfailed', (request) => {
      const entry = this.records.get(request)
      if (!entry) return
      const reason = entry.record.status != null ? 'body_read_error' : 'request_failed'
      markFailed(entry, request.failure()?.errorText || 'requestfailed', reason)
      settleRequest(request)
    })
    context.on('response', (response) => {
      const request = response.request()
      const entry = this.records.get(request)
      if (!entry) return
      const { bucket, record } = entry
      record.status = response.status()
      const noBody = request.method() === 'HEAD' || response.status() === 204 || response.status() === 205 || response.status() === 304 || (response.status() >= 100 && response.status() < 200)
      if (noBody) {
        record.bytes = 0
        record.body_available = false
        record.body_unavailable_reason = request.method() === 'HEAD' ? 'head_request_no_body' : `no_body_status_${response.status()}`
        bucket.no_body_requests += 1
        return
      }
      const p = response.body()
        .then((buf) => {
          const n = buf ? buf.length : 0
          record.bytes = n
          record.body_available = true
          record.body_unavailable_reason = null
          record.failure = null
          record.error = null
          bucket.total_response_bytes += n
          if (record.api) bucket.api_response_bytes += n
          if (record.api && (record.path === '/api/v1/stats' || record.path === '/api/v1/capabilities') && buf) {
            try {
              const parsed = JSON.parse(buf.toString('utf8'))
              if (record.path === '/api/v1/stats') {
                bucket.captured.stats = {
                  snapshot_id: parsed.snapshot_id,
                  files: parsed.files,
                  symbols: parsed.symbols,
                  refs: parsed.refs,
                  coverage: parsed.coverage,
                }
              } else {
                bucket.captured.capabilities = {
                  snapshot_id: parsed.snapshot_id,
                  file_literal_find: parsed.features?.file_literal_find ?? null,
                  endpoint_count: Array.isArray(parsed.endpoints) ? parsed.endpoints.length : null,
                  active_origin: parsed.coverage?.active_origin ?? null,
                }
              }
            } catch {}
          }
        })
        .catch((error) => {
          markFailed(entry, String(error), 'body_read_error')
        })
      bucket.pending.push(p)
    })
  }

  async settle(timeoutMs = 5000) {
    const bucket = this.bucket
    const deadline = performance.now() + timeoutMs
    for (;;) {
      await Promise.allSettled(bucket.pending)
      if (bucket.inflight === 0) break
      if (performance.now() > deadline) fail('network_timeout', 'browser network did not settle')
      await sleep(20)
    }
    await Promise.allSettled(bucket.pending)
    const snapshot = this.snapshot()
    if (this.failClosed && bucket.failed_requests > 0) {
      fail('browser_request_failed', 'browser network request failed or response body read failed', {
        failed_requests: bucket.failed_requests,
        failed: snapshot.exchanges.filter((e) => e.failed),
      })
    }
    return snapshot
  }

  snapshot() {
    const b = this.bucket
    const apiBytesUnknown = b.exchanges.some((e) => e.api && e.bytes === null)
    return {
      phase: b.phase,
      requests: b.requests,
      failed_requests: b.failed_requests,
      no_body_requests: b.no_body_requests,
      bytes_unknown_requests: b.bytes_unknown_requests,
      total_response_bytes: b.bytes_unknown_requests > 0 ? null : b.total_response_bytes,
      api_requests: b.api_requests,
      api_response_bytes: apiBytesUnknown ? null : b.api_response_bytes,
      exchanges: b.exchanges.map((e) => ({ ...e })),
    }
  }
}

class ActionCounter {
  constructor() {
    this.clicks = 0
    this.key_presses = 0
    this.text_inputs = 0
    this.scrolls = 0
    this.waits = 0
    this.waited_ms = 0
  }

  async click(locator) {
    this.clicks += 1
    await locator.click()
  }

  async scrollIntoView(locator) {
    this.scrolls += 1
    await locator.scrollIntoViewIfNeeded()
  }

  async fill(locator, text) {
    this.text_inputs += 1
    await locator.fill(text)
  }

  async press(page, key) {
    this.key_presses += 1
    await page.keyboard.press(key)
  }

  async waitFor(description, fn, timeoutMs = 15000) {
    this.waits += 1
    const started = performance.now()
    let lastError = null
    for (;;) {
      try {
        const value = await fn()
        if (value) {
          this.waited_ms += performance.now() - started
          return value
        }
      } catch (error) {
        lastError = error
      }
      if (performance.now() - started > timeoutMs) {
        this.waited_ms += performance.now() - started
        fail('wait_timeout', `timed out waiting for ${description}`, { lastError: lastError ? String(lastError) : null })
      }
      await sleep(25)
    }
  }

  snapshot() {
    return {
      clicks: this.clicks,
      key_presses: this.key_presses,
      text_inputs: this.text_inputs,
      scrolls: this.scrolls,
      total_actions: this.clicks + this.key_presses + this.text_inputs + this.scrolls,
      waits: this.waits,
      waited_ms: Number(this.waited_ms.toFixed(3)),
    }
  }
}

function assertBench(condition, message, details) {
  if (!condition) fail('task_validation_failed', message, details)
}

function hashLines(lines) {
  return sha256Hex(Buffer.from(JSON.stringify(lines)))
}

async function getUrlParams(page) {
  const url = new URL(page.url())
  return {
    href: page.url(),
    snapshot_id: url.searchParams.get('snapshot_id'),
    path: url.searchParams.get('path'),
    line: url.searchParams.get('line'),
    char: url.searchParams.get('char'),
  }
}

async function visibleEditorLines(page) {
  return page.evaluate(() => {
    const scroller = document.querySelector('#editor .cm-scroller')
    const editor = document.querySelector('#editor')
    if (!scroller || !editor) return { scroller: null, lines: [], allLines: [] }
    const sr = scroller.getBoundingClientRect()
    const er = editor.getBoundingClientRect()
    const lines = Array.from(document.querySelectorAll('.cm-line')).map((line) => {
      const r = line.getBoundingClientRect()
      return {
        text: line.textContent ?? '',
        top: r.top,
        bottom: r.bottom,
        left: r.left,
        right: r.right,
        visible: r.height > 0 && r.bottom > Math.max(sr.top, er.top) + 1 && r.top < Math.min(sr.bottom, er.bottom) - 1 && r.right > sr.left && r.left < sr.right,
      }
    })
    return {
      scroller: { top: sr.top, bottom: sr.bottom, left: sr.left, right: sr.right, height: sr.height },
      editor: { top: er.top, bottom: er.bottom, height: er.height },
      lines,
      allLines: lines.map((l) => l.text),
    }
  })
}

async function waitVisibleLine(page, actions, expectedText, label = 'visible source line') {
  return actions.waitFor(label, async () => {
    const state = await visibleEditorLines(page)
    const match = state.lines.find((l) => l.visible && l.text === expectedText)
    return match ? { state, match } : null
  })
}

async function waitFilebarContains(page, actions, text, label = 'filebar') {
  return actions.waitFor(label, async () => {
    const value = await page.locator('#filebar').textContent()
    return value && value.includes(text) ? value : null
  })
}

async function appReady(page, actions) {
  await actions.waitFor('app initial bootstrap', async () => {
    const stats = (await page.locator('#stats').textContent()) || ''
    const treeChildren = await page.locator('#tree .file-link, #tree .tree-dir, #tree .tree-file').count()
    return stats.includes('files') && stats.includes('build ') && treeChildren > 0
  })
}

async function openBasePage(context, meter, server, actions) {
  const page = await context.newPage()
  meter.begin('initial_load')
  const t0 = performance.now()
  await page.goto(`${server.url}/`, { waitUntil: 'domcontentloaded' })
  await appReady(page, actions)
  const initial_http = await meter.settle()
  const captured = { ...meter.bucket.captured }
  const initial_load_ms = performance.now() - t0
  const statsText = ((await page.locator('#stats').textContent()) || '').trim()
  return { page, initial_load_ms, initial_http, statsText, captured }
}

async function searchAndOpenHit(page, actions, query, expectedPath, expectedLine1) {
  await actions.fill(page.locator('#search'), query)
  await actions.press(page, 'Enter')
  await actions.waitFor(`search results for ${query}`, async () => (await page.locator('.hit').count()) > 0)
  const group = page.locator(`.group[data-path="${expectedPath}"] .hit`)
  let target = null
  const count = await group.count()
  for (let i = 0; i < count; i += 1) {
    const ln = (await group.nth(i).locator('.ln').textContent())?.trim()
    if (ln === String(expectedLine1)) {
      target = group.nth(i)
      break
    }
  }
  assertBench(target !== null, `search ${query} did not contain hit ${expectedPath}:${expectedLine1}`)
  await actions.click(target)
  await waitFilebarContains(page, actions, expectedPath, 'opened file path in filebar')
  await actions.waitFor('editor visible', async () => await page.locator('#editor .cm-content').isVisible())
}

async function parseUrlParamsForUrl(rawUrl) {
  const url = new URL(rawUrl)
  return {
    href: url.toString(),
    snapshot_id: url.searchParams.get('snapshot_id'),
    path: url.searchParams.get('path'),
    line: url.searchParams.get('line'),
    char: url.searchParams.get('char'),
  }
}

async function runTaskSearchDefinitionRead(ctx) {
  const { page, actions, truth, pin } = ctx
  await searchAndOpenHit(page, actions, truth.search_query, truth.hit_path, truth.hit_line1)
  const visible = await waitVisibleLine(page, actions, truth.line_text, 'definition line visible')
  const contextVisible = await actions.waitFor('source context visible', async () => {
    const state = await visibleEditorLines(page)
    const texts = new Set(state.lines.filter((l) => l.visible).map((l) => l.text))
    return truth.context.every((c) => texts.has(c.text)) ? state : null
  })
  const xref = await actions.waitFor('auto xref resolved definition', async () => {
    const status = (await page.locator('#xref .xref-status').textContent()) || ''
    const loc = (await page.locator('#xref .xref-loc').first().textContent()) || ''
    if (status.includes('RESOLVED') && loc.includes(`kernel/sched/cpufreq_schedutil.c:391:13`)) {
      return { status: status.trim(), loc: loc.trim() }
    }
    return null
  })
  const url = await getUrlParams(page)
  assertBench(url.snapshot_id === pin && url.path === truth.hit_path, 'W1 URL pin/path mismatch', url)
  const observed = {
    pin,
    path: truth.hit_path,
    line1: truth.hit_line1,
    line_text: visible.match.text,
    line_sha256: sha256Hex(Buffer.from(visible.match.text, 'utf8')),
    visible_context_lines: contextVisible.lines.filter((l) => l.visible).map((l) => l.text),
    visible_context_sha256: hashLines(contextVisible.lines.filter((l) => l.visible).map((l) => l.text)),
    xref_status: xref.status,
    xref_definition_loc: xref.loc,
    url,
  }
  assertBench(observed.line_text === truth.line_text && observed.line_sha256 === truth.line_sha256, 'W1 observed line mismatch')
  assertBench(truth.context.every((c) => observed.visible_context_lines.includes(c.text)), 'W1 observed context mismatch')
  assertBench(xref.status.includes('RESOLVED') && xref.loc.includes('kernel/sched/cpufreq_schedutil.c:391:13'), 'W1 xref mismatch')
  return observed
}

async function runTaskLongFileOutlineFind(ctx) {
  const { page, actions, truth, pin } = ctx
  await searchAndOpenHit(page, actions, truth.open_search_query, truth.open_hit_path, truth.open_hit_line1)
  await actions.click(page.locator('#outline summary'))
  const outlineCount = await actions.waitFor('outline rows loaded', async () => {
    const n = await page.locator('.outline-row').count()
    return n > 0 ? n : null
  })
  assertBench(outlineCount >= truth.outline_min_rows, `W2 outline count ${outlineCount} < ${truth.outline_min_rows}`)
  const outlineRows = await page.locator('.outline-row').evaluateAll((rows) => rows.map((row) => ({
    line1: Number((row.querySelector('.outline-line')?.textContent ?? '').trim()),
    kind: (row.querySelector('.outline-kind')?.textContent ?? '').trim(),
    name: (row.querySelector('.outline-name')?.textContent ?? '').trim(),
  })))
  const matchedOutline = []
  for (const expected of truth.outline_contains) {
    const found = outlineRows.find((r) => r.name === expected.name && r.line1 === expected.line1 && r.kind === expected.kind)
    assertBench(found, `W2 outline missing ${JSON.stringify(expected)}`)
    matchedOutline.push(found)
  }
  await actions.click(page.locator('.file-find-open'))
  await actions.waitFor('find input focused', async () => await page.locator('.file-find-input').evaluate((el) => el === document.activeElement))
  await actions.fill(page.locator('.file-find-input'), truth.find_needle)
  await actions.press(page, 'Enter')
  const outcome = await actions.waitFor('find result outcome', async () => {
    const el = page.locator('.file-find-outcome')
    if ((await el.count()) === 0) return null
    return { outcome: await el.getAttribute('data-outcome'), text: ((await el.textContent()) || '').trim() }
  })
  const hitCount = await page.locator('.file-find-hit').count()
  const domEntries = await page.locator('.file-find-hit').evaluateAll((rows) => rows.map((row) => ({
    path: row.getAttribute('data-path'),
    line0: Number(row.getAttribute('data-line')),
    line1: Number(row.getAttribute('data-line')) + 1,
    start_character: Number(row.getAttribute('data-character')),
    end_character: Number(row.getAttribute('data-end-character')),
    start_byte: Number(row.getAttribute('data-byte-start')),
    end_byte: Number(row.getAttribute('data-byte-end')),
  })))
  const domEntriesSorted = domEntries.map((e) => ({
    path: e.path,
    line0: e.line0,
    line1: e.line1,
    start_character: e.start_character,
    end_character: e.end_character,
    start_byte: e.start_byte,
    end_byte: e.end_byte,
  }))
  const entriesCanonical = domEntriesSorted.map((e) => Object.fromEntries(
    Object.entries(e).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)),
  ))
  const entriesSha = sha256Hex(Buffer.from(JSON.stringify(entriesCanonical)))
  assertBench(outcome.outcome === truth.find_outcome, 'W2 find outcome mismatch')
  assertBench(hitCount === truth.find_entries_returned, 'W2 hit count mismatch')
  assertBench(JSON.stringify(domEntriesSorted) === JSON.stringify(truth.find_entries), 'W2 DOM entries do not match raw-git-blob truth')
  assertBench(entriesSha === truth.find_entries_sha256, 'W2 DOM entries sha mismatch')

  const selectedHit = page.locator('.file-find-hit').nth(truth.selected_find_index)
  await actions.scrollIntoView(selectedHit)
  await actions.click(selectedHit)
  const filebar = await waitFilebarContains(page, actions, truth.target_window.filebar_lines_text, 'target file window')
  const highlight = await actions.waitFor('find highlight visible', async () => {
    const match = page.locator('.file-find-match')
    if ((await match.count()) !== 1) return null
    return page.evaluate(() => {
      const el = document.querySelector('.file-find-match')
      const scroller = document.querySelector('#editor .cm-scroller')
      const editor = document.querySelector('#editor')
      if (!el || !scroller || !editor) return null
      const mr = el.getBoundingClientRect()
      const sr = scroller.getBoundingClientRect()
      const er = editor.getBoundingClientRect()
      const visible = mr.width > 0 && mr.height > 0 && mr.top >= Math.max(sr.top, er.top) - 1 && mr.bottom <= Math.min(sr.bottom, er.bottom) + 1 && mr.left >= Math.max(sr.left, er.left) - 1 && mr.right <= Math.min(sr.right, er.right) + 1
      const hit = document.elementFromPoint((Math.max(mr.left, sr.left) + Math.min(mr.right, sr.right)) / 2, (Math.max(mr.top, sr.top) + Math.min(mr.bottom, sr.bottom)) / 2)
      const visibleSourceLines = Array.from(document.querySelectorAll('.cm-line')).filter((line) => {
        const r = line.getBoundingClientRect()
        return r.height > 0 && r.bottom > Math.max(sr.top, er.top) + 1 && r.top < Math.min(sr.bottom, er.bottom) - 1
      }).map((line) => line.textContent ?? '')
      return {
        text: el.textContent ?? '',
        visible,
        matchRect: { top: mr.top, bottom: mr.bottom, left: mr.left, right: mr.right },
        scrollerRect: { top: sr.top, bottom: sr.bottom, left: sr.left, right: sr.right, height: sr.height },
        editorHeight: er.height,
        visibleSourceLines,
        topIsMatch: hit !== null && (hit === el || el.contains(hit) || (hit instanceof HTMLElement && hit.closest('.file-find-match') !== null)),
      }
    })
  })
  const targetLine = await waitVisibleLine(page, actions, truth.target_window.line_text, 'target source line visible')
  const url = await getUrlParams(page)
  assertBench(url.snapshot_id === pin && url.path === 'kernel/sched/fair.c' && url.line === '6085', 'W2 URL pin/line mismatch', url)
  assertBench(highlight.text === truth.target_window.highlight_text && highlight.visible && highlight.topIsMatch, 'W2 highlight not visibly readable', highlight)
  assertBench(highlight.visibleSourceLines.length >= 5, 'W2 fewer than 5 visible source lines')
  assertBench(targetLine.state.lines.some((l) => l.visible && l.text === truth.target_window.line_text), 'W2 target line not visible')
  assertBench(filebar.includes('lines 5885–6884 of 13684'), 'W2 filebar lines mismatch')
  const selectedDom = domEntries[truth.selected_find_index]
  const filebarMatch = filebar.match(/lines (\d+)–(\d+) of (\d+)/)
  const filebarLinesText = filebarMatch ? filebarMatch[0] : ''
  const observedWindowStart = filebarMatch ? Number(filebarMatch[1]) - 1 : -1
  const observedWindowEnd = filebarMatch ? Number(filebarMatch[2]) : -1
  const observed = {
    pin,
    path: 'kernel/sched/fair.c',
    total_lines: filebarMatch ? Number(filebarMatch[3]) : -1,
    open_hit_line1: truth.open_hit_line1,
    open_hit_line_text: truth.open_hit_line_text,
    outline_row_count: outlineCount,
    outline_contains: matchedOutline,
    find_outcome: outcome.outcome,
    find_entries_returned: hitCount,
    find_matches_seen: truth.find_matches_seen,
    find_entries: domEntriesSorted,
    find_entries_sha256: entriesSha,
    selected_find_index: truth.selected_find_index,
    selected_entry: {
      path: selectedDom.path,
      line0: selectedDom.line0,
      line1: selectedDom.line1,
      start_character: selectedDom.start_character,
      end_character: selectedDom.end_character,
      start_byte: selectedDom.start_byte,
      end_byte: selectedDom.end_byte,
      line_text: targetLine.match.text,
      line_sha256: sha256Hex(Buffer.from(targetLine.match.text, 'utf8')),
    },
    filebar_lines: filebarLinesText,
    target_window: {
      start_line: observedWindowStart,
      end_line: observedWindowEnd,
      document_line1: observedWindowStart >= 0 ? selectedDom.line0 - observedWindowStart + 1 : -1,
      line_text: targetLine.match.text,
    },
    highlight: {
      text: highlight.text,
      visible: highlight.visible,
      top_is_match: highlight.topIsMatch,
      match_rect: highlight.matchRect,
      scroller_rect: highlight.scrollerRect,
      editor_height: highlight.editorHeight,
      visible_source_lines: highlight.visibleSourceLines.length,
    },
    url,
  }
  return observed
}

async function runTaskAmbiguousCandidateSelection(ctx) {
  const { page, actions, truth, pin } = ctx
  await searchAndOpenHit(page, actions, truth.search_query, truth.hit_path, truth.hit_line1)
  const panel = await actions.waitFor('ambiguous xref panel', async () => {
    const status = (await page.locator('#xref .xref-status').textContent().catch(() => '')) || ''
    const labels = await page.locator('#xref .xref-target-loc').allTextContents()
    if (status.includes('AMBIGUOUS') && labels.length >= 2) {
      return { status: status.trim(), labels: labels.map((l) => l.trim()) }
    }
    return null
  })
  const autoRefs = await page.locator('#xref .xref-ref').count()
  const autoUrl = await getUrlParams(page)
  assertBench(truth.candidate_loc_labels.every((l) => panel.labels.includes(l)), 'W3 candidate labels mismatch', panel)
  assertBench(autoRefs === 0, 'W3 ambiguous panel auto-selected/loaded refs')
  assertBench(autoUrl.line === String(truth.hit_line1), 'W3 ambiguous click auto-navigated')
  const targetButton = page.locator('#xref .xref-target').filter({ has: page.locator('.xref-target-loc', { hasText: truth.selected_candidate_loc_label }) })
  assertBench((await targetButton.count()) === 1, 'W3 selected candidate button not found')
  await actions.click(targetButton)
  const selectedLoc = await actions.waitFor('selected definition location', async () => {
    const loc = await page.locator('#xref .xref-loc').first().textContent().catch(() => '')
    return loc && loc.includes('kernel/sched/fair.c:4824:20') ? loc.trim() : null
  })
  const visible = await waitVisibleLine(page, actions, truth.selected_definition.line_text, 'selected definition line visible')
  const url = await getUrlParams(page)
  assertBench(url.snapshot_id === pin && url.path === truth.selected_definition.path && url.line === '4824' && url.char === '20', 'W3 post-selection URL mismatch', url)
  const observed = {
    pin,
    path: truth.hit_path,
    search_hit_line1: truth.hit_line1,
    xref_status: panel.status,
    candidate_count: panel.labels.length,
    candidate_loc_labels: panel.labels,
    auto_selected: autoRefs > 0 || autoUrl.line !== String(truth.hit_line1),
    selected_candidate_loc_label: truth.selected_candidate_loc_label,
    selected_definition: {
      path: truth.selected_definition.path,
      line0: truth.selected_definition.line0,
      line1: truth.selected_definition.line1,
      start_character: truth.selected_definition.start_character,
      start_character1: truth.selected_definition.start_character1,
      line_text: visible.match.text,
      line_sha256: sha256Hex(Buffer.from(visible.match.text, 'utf8')),
      xref_loc_label: selectedLoc,
    },
    post_selection_url: { path: url.path, line: url.line, char: url.char, snapshot_id: url.snapshot_id },
    classification: 'partial_ambiguous_l1',
  }
  assertBench(observed.selected_definition.line_text === truth.selected_definition.line_text && observed.selected_definition.line_sha256 === truth.selected_definition.line_sha256, 'W3 selected line mismatch')
  assertBench(observed.selected_definition.xref_loc_label.includes('kernel/sched/fair.c:4824:20'), 'W3 selected loc mismatch')
  assertBench(observed.auto_selected === false, 'W3 auto_selected should be false')
  return observed
}

async function runTaskRefsPreviewAndReturn(ctx) {
  const { page, actions, truth, pin } = ctx
  await searchAndOpenHit(page, actions, truth.search_query, 'kernel/sched/fair.c', truth.definition.line1)
  const xref = await actions.waitFor('resolved detach_task xref and refs', async () => {
    const status = (await page.locator('#xref .xref-status').textContent().catch(() => '')) || ''
    const refLocs = await page.locator('#xref .xref-ref-loc').allTextContents()
    if (status.includes('RESOLVED') && refLocs.length === truth.ref_loc_labels.length) {
      return { status: status.trim(), refLocs: refLocs.map((x) => x.trim()) }
    }
    return null
  })
  assertBench(truth.ref_loc_labels.every((l) => xref.refLocs.includes(l)), 'W4 ref loc labels mismatch', xref)
  const defVisible = await waitVisibleLine(page, actions, truth.definition.line_text, 'detach_task definition visible')
  const beforePreview = {
    url: page.url(),
    history: await page.evaluate(() => history.length),
    visible: (await visibleEditorLines(page)).allLines,
    filebar: (await page.locator('#filebar').textContent()) || '',
  }
  await actions.click(page.locator('#xref .xref-ref-preview-open').nth(truth.preview.reference_index))
  const preview = await actions.waitFor('reference preview panel', async () => {
    const panel = page.locator('.xref-ref-preview-panel')
    if ((await panel.count()) !== 1) return null
    if ((await panel.locator('.xref-ref-preview-loading, .xref-source-preview-loading').count()) > 0) return null
    if ((await panel.locator('.xref-ref-preview-error').count()) > 0) return null
    const lines = await panel.locator('.xref-ref-preview-line-text').allTextContents()
    if (lines.length !== truth.preview.lines.length) return null
    const nos = await panel.locator('.xref-ref-preview-line-no').allTextContents()
    const start = panel.locator('.xref-ref-preview-start')
    const startCount = await start.count()
    return {
      snapshot_id: await panel.getAttribute('data-snapshot-id'),
      path: await panel.getAttribute('data-path'),
      reference_line: await panel.getAttribute('data-reference-line'),
      reference_character: await panel.getAttribute('data-reference-character'),
      lines,
      line_numbers: nos,
      start_count: startCount,
      start_line_number: startCount === 1 ? await start.getAttribute('data-line-number') : null,
      start_text: startCount === 1 ? await start.textContent() : null,
    }
  })
  const afterPreview = {
    url: page.url(),
    history: await page.evaluate(() => history.length),
    visible: (await visibleEditorLines(page)).allLines,
    filebar: (await page.locator('#filebar').textContent()) || '',
  }
  assertBench(preview.snapshot_id === pin && preview.path === 'kernel/sched/fair.c', 'W4 preview pin/path mismatch', preview)
  assertBench(preview.reference_line === String(truth.preview.reference_line0) && preview.reference_character === String(truth.preview.reference_character), 'W4 preview reference attrs mismatch')
  assertBench(JSON.stringify(preview.lines) === JSON.stringify(truth.preview.lines.map((l) => l.text)), 'W4 preview line texts mismatch', preview.lines)
  assertBench(JSON.stringify(preview.line_numbers) === JSON.stringify(truth.preview.lines.map((l) => String(l.line1))), 'W4 preview line numbers mismatch')
  assertBench(preview.start_count === 1 && preview.start_line_number === String(truth.preview.start_marker_line1), 'W4 preview start marker mismatch', preview)
  assertBench(beforePreview.url === afterPreview.url && beforePreview.history === afterPreview.history && JSON.stringify(beforePreview.visible) === JSON.stringify(afterPreview.visible) && beforePreview.filebar === afterPreview.filebar, 'W4 preview changed main editor/URL/history')
  await actions.click(page.locator('.xref-source-preview-close'))
  await actions.waitFor('preview closed', async () => (await page.locator('.xref-ref-preview-panel').count()) === 0)
  await actions.click(page.locator('#xref .xref-ref').first())
  const refUrl = await actions.waitFor('ref navigation URL', async () => {
    const u = await getUrlParams(page)
    return u.line === truth.after_ref_click_url.line && u.char === truth.after_ref_click_url.char ? u : null
  })
  const refLine = await waitVisibleLine(page, actions, truth.after_ref_click_line_text, 'ref target line visible')
  await page.goBack()
  const backUrl = await actions.waitFor('Back restored URL', async () => {
    const u = await getUrlParams(page)
    return u.line === truth.after_back_url.line && u.char === truth.after_back_url.char ? u : null
  })
  const backLine = await waitVisibleLine(page, actions, truth.after_back_line_text, 'Back restored definition line visible')
  const observed = {
    pin,
    path: truth.definition.path,
    definition: {
      line1: truth.definition.line1,
      line_text: defVisible.match.text,
      line_sha256: sha256Hex(Buffer.from(defVisible.match.text, 'utf8')),
    },
    xref_status: xref.status,
    ref_loc_labels: xref.refLocs,
    preview: {
      snapshot_id: preview.snapshot_id,
      path: preview.path,
      reference_line0: Number(preview.reference_line),
      reference_character: Number(preview.reference_character),
      window_start_line: Number(preview.line_numbers[0]) - 1,
      window_end_line: Number(preview.line_numbers[preview.line_numbers.length - 1]),
      lines: preview.lines,
      start_marker_line1: Number(preview.start_line_number),
      keeps_editor_url_unchanged: beforePreview.url === afterPreview.url,
      keeps_editor_context_unchanged: JSON.stringify(beforePreview.visible) === JSON.stringify(afterPreview.visible),
    },
    after_ref_click: {
      url: refUrl,
      line1: truth.after_ref_click_line1,
      line_text: refLine.match.text,
    },
    after_back: {
      url: backUrl,
      line1: truth.after_back_line1,
      line_text: backLine.match.text,
    },
  }
  return observed
}

async function runTaskPermalinkNewPage(ctx) {
  const { page, actions, truth, pin, context, meter } = ctx
  await searchAndOpenHit(page, actions, truth.search_query, truth.definition_path, truth.definition_line1)
  await actions.click(page.locator('.file-permalink'))
  const copiedStatus = await actions.waitFor('permalink copied status', async () => {
    const status = (await page.locator('.file-permalink-status').textContent())?.trim()
    return status === 'Copied' ? status : null
  })
  const clipboardUrl = await page.evaluate(() => navigator.clipboard.readText())
  const clipboardParams = await parseUrlParamsForUrl(clipboardUrl)
  assertBench(clipboardParams.snapshot_id === pin && clipboardParams.path === truth.expected_permalink_params.path && clipboardParams.line === truth.expected_permalink_params.line && clipboardParams.char === truth.expected_permalink_params.char, 'W5 clipboard permalink mismatch', clipboardParams)
  const second = await context.newPage()
  await second.goto(clipboardUrl, { waitUntil: 'domcontentloaded' })
  await appReady(second, actions)
  const filebar = await waitFilebarContains(second, actions, truth.expected_filebar_lines_text, 'new page filebar lines')
  await actions.waitFor('new page editor visible', async () => await second.locator('#editor .cm-content').isVisible())
  const visible = await waitVisibleLine(second, actions, truth.reproduced_line_text, 'new page reproduced line visible')
  const newUrl = await getUrlParams(second)
  assertBench(newUrl.href === clipboardUrl && newUrl.snapshot_id === pin && newUrl.path === truth.definition_path && newUrl.line === String(truth.reproduced_line1), 'W5 new page URL mismatch', newUrl)
  assertBench(visible.match.text === truth.reproduced_line_text, 'W5 new page line text mismatch')
  await meter.settle()
  await second.close()
  await meter.settle()
  return {
    pin,
    clipboard_status: copiedStatus,
    clipboard_url: clipboardUrl,
    clipboard_url_params: {
      snapshot_id: clipboardParams.snapshot_id,
      path: clipboardParams.path,
      line: clipboardParams.line,
      char: clipboardParams.char,
    },
    new_page_url: newUrl.href,
    new_page_url_params: {
      snapshot_id: newUrl.snapshot_id,
      path: newUrl.path,
      line: newUrl.line,
      char: newUrl.char,
    },
    new_page_filebar_lines: (filebar.match(/lines \d+–\d+ of \d+/) || [''])[0],
    reproduced_line1: truth.reproduced_line1,
    reproduced_line_text: visible.match.text,
    new_page_pin_matches: newUrl.snapshot_id === pin && clipboardParams.snapshot_id === pin,
  }
}

async function runTaskNegativeControls(ctx) {
  const { page, actions, truth, pin, server, context, meter, statsText, initialCaptured } = ctx
  const capturedStats = initialCaptured?.stats ?? {}
  const capturedCaps = initialCaptured?.capabilities ?? {}
  const capturedCoverage = capturedStats.coverage ?? {}
  const coveredFromByOrigin = Array.isArray(capturedCoverage.by_origin)
    ? capturedCoverage.by_origin.filter((x) => x && x.state === 'covered').reduce((sum, x) => sum + Number(x.count || 0), 0)
    : null
  const observed = {
    pin,
    stats_text: statsText,
    coverage: {
      l2_covered: coveredFromByOrigin,
      uncovered_snapshot_files: capturedCoverage.uncovered_snapshot_files,
      active_origin: capturedCoverage.active_origin,
      by_origin: capturedCoverage.by_origin,
      stats_text_contains_expected: statsText.includes(truth.coverage.stats_text_contains),
      capabilities_file_literal_find: capturedCaps.file_literal_find,
      captured_snapshot_id: capturedStats.snapshot_id,
    },
  }
  assertBench(statsText.includes(truth.coverage.stats_text_contains), 'W6 L1-only coverage stats text mismatch', statsText)
  assertBench(observed.coverage.l2_covered === truth.coverage.l2_covered && observed.coverage.uncovered_snapshot_files === truth.coverage.uncovered_snapshot_files && observed.coverage.active_origin === truth.coverage.active_origin && JSON.stringify(observed.coverage.by_origin) === JSON.stringify(truth.coverage.by_origin), 'W6 captured coverage evidence mismatch', observed.coverage)
  assertBench(observed.coverage.captured_snapshot_id === pin, 'W6 captured stats snapshot pin mismatch')

  // No-hit full-text search for dirty literal on pinned snapshot.
  await actions.fill(page.locator('#search'), truth.dirty_literal)
  await actions.press(page, 'Enter')
  const dirtySearch = await actions.waitFor('dirty full-text search empty', async () => {
    const loading = await page.locator('#results .loading').textContent().catch(() => '')
    const hits = await page.locator('#results .hit').count()
    if (loading && loading.includes('No matches') && hits === 0) return loading.trim()
    return null
  })

  // Open pinned fair.c and exercise whole-file literal no-hit + dirty exclusion.
  await page.goto(`${server.url}/?path=kernel/sched/fair.c&snapshot_id=${encodeURIComponent(pin)}`, { waitUntil: 'domcontentloaded' })
  await appReady(page, actions)
  await waitFilebarContains(page, actions, 'lines 1–5000 of 13684', 'pinned fair.c window')
  await actions.click(page.locator('.file-find-open'))
  await actions.fill(page.locator('.file-find-input'), truth.no_hit_literal)
  await actions.press(page, 'Enter')
  const noHit = await actions.waitFor('no-hit literal find complete empty', async () => {
    const outcome = await page.locator('.file-find-outcome').getAttribute('data-outcome').catch(() => null)
    const empty = await page.locator('.file-find-empty').textContent().catch(() => '')
    const hits = await page.locator('.file-find-hit').count()
    if (outcome === 'complete' && empty && hits === 0) return { outcome, empty: empty.trim(), hits }
    return null
  })
  await actions.fill(page.locator('.file-find-input'), truth.dirty_literal)
  await actions.press(page, 'Enter')
  const dirtyFind = await actions.waitFor('dirty literal find complete empty', async () => {
    const outcome = await page.locator('.file-find-outcome').getAttribute('data-outcome').catch(() => null)
    const empty = await page.locator('.file-find-empty').textContent().catch(() => '')
    const hits = await page.locator('.file-find-hit').count()
    if (outcome === 'complete' && empty && hits === 0) return { outcome, empty: empty.trim(), hits }
    return null
  })

  // Wrong pin deep link: pinned-snapshot-unavailable prompt, zero forbidden data requests, URL unchanged.
  const wrongPage = await context.newPage()
  const wrongRequests = []
  wrongPage.on('request', (request) => {
    try {
      const u = new URL(request.url())
      wrongRequests.push(u.pathname)
    } catch {}
  })
  const wrongUrl = `${server.url}/?path=kernel/sched/fair.c&line=9456&snapshot_id=${encodeURIComponent(truth.wrong_pin)}`
  await wrongPage.goto(wrongUrl, { waitUntil: 'domcontentloaded' })
  await actions.waitFor('wrong pin unavailable prompt', async () => (await wrongPage.locator('.snapshot-unavailable').count()) === 1)
  await meter.settle()
  const forbidden = wrongRequests.filter((p) => truth.wrong_pin_expected_forbidden_api_paths.some((f) => p === f || p.endsWith(f)))
  assertBench(wrongRequests.length >= 0 && forbidden.length === 0, 'W6 wrong pin issued forbidden data requests', wrongRequests)
  assertBench(wrongPage.url() === wrongUrl, 'W6 wrong pin URL was rewritten', { expected: wrongUrl, actual: wrongPage.url() })
  const wrongPrompt = ((await wrongPage.locator('.snapshot-unavailable').textContent()) || '').trim()
  const wrongEntryCount = await wrongPage.locator('.file-find-open').count()
  const wrongUrlUnchanged = wrongPage.url() === wrongUrl
  await wrongPage.close()
  assertBench(wrongEntryCount === 0, 'W6 wrong pin exposed Find entry')
  assertBench(wrongUrlUnchanged, 'W6 wrong pin URL changed')

  // Dirty untracked path is not in the captured snapshot.
  const dirtyPage = await context.newPage()
  await dirtyPage.goto(`${server.url}/?path=${encodeURIComponent(truth.dirty_untracked_path)}&snapshot_id=${encodeURIComponent(pin)}`, { waitUntil: 'domcontentloaded' })
  await appReady(dirtyPage, actions)
  await actions.waitFor('dirty untracked file error', async () => (await dirtyPage.locator('#results .error').count()) === 1)
  const dirtyBlocked = (await dirtyPage.locator('#editor').isHidden()) && (await dirtyPage.locator('.file-find-open').count()) === 0
  const dirtyError = ((await dirtyPage.locator('#results .error').first().textContent()) || '').trim()
  await dirtyPage.close()
  assertBench(dirtyBlocked, 'W6 dirty untracked path opened editor/Find')

  // Declaration-only L1 gap via natural search + point xref.
  await page.goto(`${server.url}/`, { waitUntil: 'domcontentloaded' })
  await appReady(page, actions)
  await searchAndOpenHit(page, actions, truth.partial_declaration_only.search_query, truth.partial_declaration_only.hit_path, truth.partial_declaration_only.hit_line1)
  const partial = await actions.waitFor('declaration-only partial xref', async () => {
    const panel = page.locator('#xref')
    const text = ((await panel.textContent()) || '').trim()
    const loc = (await panel.locator('.xref-loc').first().textContent().catch(() => '')) || ''
    const status = (await panel.locator('.xref-status').textContent().catch(() => '')) || ''
    if (text.includes(truth.partial_declaration_only.panel_text) && loc.includes(truth.partial_declaration_only.declaration_loc_label)) {
      return { panel_text: truth.partial_declaration_only.panel_text, loc_label: loc.trim(), status: status.trim() }
    }
    return null
  })
  const partialVisible = await waitVisibleLine(page, actions, truth.partial_declaration_only.hit_line_text, 'declaration call line visible')
  await meter.settle()
  observed.controls = {
    dirty_search_no_matches: dirtySearch,
    no_hit_literal: { ...noHit, literal: truth.no_hit_literal },
    dirty_literal_find: { ...dirtyFind, literal: truth.dirty_literal },
    dirty_untracked_not_readable: {
      blocked: dirtyBlocked,
      error: dirtyError,
      path: truth.dirty_untracked_path,
    },
    wrong_pin_no_fallback: {
      prompt_contains_pin: wrongPrompt.includes(truth.wrong_pin),
      forbidden_data_requests: forbidden.length,
      url_unchanged: wrongUrlUnchanged,
      url: wrongUrl,
      find_entry_count: wrongEntryCount,
    },
    partial_declaration_only: {
      classification: truth.partial_declaration_only.classification,
      search_query: truth.partial_declaration_only.search_query,
      hit_path: truth.partial_declaration_only.hit_path,
      hit_line1: truth.partial_declaration_only.hit_line1,
      hit_line_text: partialVisible.match.text,
      xref_status: partial.status,
      panel_text: partial.panel_text,
      declaration_loc_label: partial.loc_label,
      definition_is_null: partial.panel_text === truth.partial_declaration_only.panel_text,
      origins: truth.partial_declaration_only.origins,
    },
    l1_only_evidence: {
      l2_covered: observed.coverage.l2_covered,
      uncovered_snapshot_files: observed.coverage.uncovered_snapshot_files,
      active_origin: observed.coverage.active_origin,
      by_origin: observed.coverage.by_origin,
      note: 'All real project files have L1 heuristic evidence only; no SCIP/L2 origin and no semantic-completeness claim is made.',
    },
  }
  return observed
}

const TASK_RUNNERS = {
  search_definition_read: runTaskSearchDefinitionRead,
  long_file_outline_find: runTaskLongFileOutlineFind,
  ambiguous_candidate_selection: runTaskAmbiguousCandidateSelection,
  refs_preview_and_return: runTaskRefsPreviewAndReturn,
  permalink_new_page: runTaskPermalinkNewPage,
  negative_controls: runTaskNegativeControls,
}

async function runOneTask({ browser, server, staticDir, pin, task, timeoutMs, meterFactory, chromiumOptions }) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 720 } })
  try {
    await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: server.url })
    const meter = new BrowserMeter()
    meter.attach(context)
    const actions = new ActionCounter()
    const base = await openBasePage(context, meter, server, actions)
    meter.begin('task_operations')
    const taskStarted = performance.now()
    const runner = TASK_RUNNERS[task.id]
    if (!runner) fail('unknown_task', `no runner for task ${task.id}`)
    const observed = await runner({
      page: base.page,
      context,
      actions,
      meter,
      server,
      pin,
      truth: task.truth,
      statsText: base.statsText,
      initialCaptured: base.captured,
    })
    const task_http = await meter.settle()
    const task_ms = performance.now() - taskStarted
    const classification = observed.classification ?? task.expected_classification
    const status = classification === 'partial_ambiguous_l1' || classification === 'partial_declaration_only_l1'
      ? classification.startsWith('partial_ambiguous') ? 'partial' : 'success'
      : 'success'
    return {
      status,
      classification,
      observed,
      http: {
        initial_load: base.initial_http,
        task_operations: task_http,
      },
      timing: {
        initial_load_ms: Number(base.initial_load_ms.toFixed(3)),
        task_ms: Number(task_ms.toFixed(3)),
      },
      actions: actions.snapshot(),
    }
  } finally {
    await context.close()
  }
}

function expectedTaskStatus(task) {
  return task.expected_status
}

function classifyTaskResult(task, result) {
  if (result.error) return { status: 'failed', classification: 'failed' }
  const status = result.status
  const classification = result.classification
  const statusOk = status === task.expected_status
  const classOk = classification === task.expected_classification
  return {
    status: statusOk && classOk ? status : 'failed',
    classification: classOk ? classification : `${classification}_unexpected`,
    expected_status_ok: statusOk,
    expected_classification_ok: classOk,
  }
}

function parseBuildInfo(binary) {
  const out = runChecked(binary, ['build-info'], { encoding: 'utf8' })
  const info = {}
  for (const line of out.split(/\r?\n/)) {
    const m = line.match(/^([a-z_]+):\s*(.*)$/)
    if (m) info[m[1]] = m[2].trim()
  }
  if (!info.version || !info.commit || !info.dirty || !info.index_format) {
    fail('build_info_invalid', `incomplete xref build-info: ${out}`)
  }
  if (info.dirty !== 'false') fail('binary_not_clean', `xref binary must be a clean build (dirty=${info.dirty})`)
  if (!/^[0-9a-f]{40}$/.test(info.commit)) fail('build_info_invalid', `unexpected build commit: ${info.commit}`)
  return info
}

async function main() {
  const args = parseArgs(process.argv.slice(2))
  const manifest = JSON.parse(fs.readFileSync(CORPUS_MANIFEST_PATH, 'utf8'))
  const tasksDoc = JSON.parse(fs.readFileSync(TASKS_PATH, 'utf8'))
  const taskIds = tasksDoc.tasks.map((t) => t.id)
  if (new Set(taskIds).size !== taskIds.length || taskIds.length < 4 || taskIds.length > 6) {
    fail('task_manifest_invalid', 'task manifest must contain 4-6 unique frozen tasks')
  }
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-web-reading-'))
  let server = null
  let browser = null
  const report = {
    schema: SCHEMA,
    ok: false,
    status: 'failed',
    benchmark: {
      script: 'tools/bench-web-reading.mjs',
      tasks_manifest: 'tools/real-project-web-reading.tasks.json',
      input_mode: 'mouse',
      viewport: { width: 1280, height: 720 },
      repeats: args.repeats,
      warmup: args.warmup,
      node: process.version,
      platform: `${os.platform()} ${os.release()} ${os.arch()}`,
      http_measurement: 'Requests are registered at real Playwright context request start in the active phase (not at response time); responses attach status/actual decoded body bytes, requestfailed and response.body() read errors are marked failed with unknown null bytes (never a fabricated 0), and expected no-body responses (204/205/304/HEAD/1xx) are marked body_available=false with bytes=0 and an explicit reason. api_requests counts API requests at request start regardless of body availability; the benchmark fails closed on any requestfailed/body read error. Exchanges are split into initial base-page load and task operations and by /api/v1/ (api_*) fields.',
      actions_measurement: 'Explicit Playwright click/key-press/text-input/scroll actions issued by the benchmark plus explicit DOM condition waits (waits/waited_ms); library-internal auto-waits inside click/fill are not counted as separate user actions.',
    },
    tasks: [],
  }
  let primaryError = null
  try {
    const corpusFiles = await loadCorpusFiles(args, manifest, workDir)
    const { repo, captureCommit } = createCaptureRepo(workDir, corpusFiles)
    const { fileRecords } = verifyFrozenTruth(tasksDoc, repo, captureCommit, manifest)
    const indexDir = path.join(workDir, 'index')
    runChecked(args.binary, ['index', repo, '-o', indexDir], { timeout: 180000 })
    const pin = fs.readFileSync(path.join(indexDir, 'CURRENT'), 'utf8').trim()
    if (!pin) fail('index_invalid', 'index CURRENT pin is empty')
    const buildInfo = parseBuildInfo(args.binary)
    const binaryBytes = fs.readFileSync(args.binary)
    const repoHead = spawnSync('git', ['-C', ROOT, 'rev-parse', 'HEAD'], { encoding: 'utf8' })
    report.corpus = {
      id: tasksDoc.corpus.id,
      repository: tasksDoc.corpus.repository,
      upstream_url: tasksDoc.corpus.upstream_url,
      tag: tasksDoc.corpus.tag,
      commit: tasksDoc.corpus.commit,
      slice_paths: tasksDoc.corpus.slice_paths,
      file_count: tasksDoc.corpus.file_count,
      total_bytes: tasksDoc.corpus.total_bytes,
      digest_sha256: tasksDoc.corpus.digest_sha256,
      files: fileRecords,
      truth_method: tasksDoc.corpus.truth_method,
      boundary: tasksDoc.corpus.boundary,
      capture: {
        method: 'temporary local git commit of the hash-verified upstream blobs; raw truth read via git show <captureCommit>:<path>',
        capture_commit: captureCommit,
        upstream_blobs_unchanged_in_capture: true,
        worktree_dirty_after_index: true,
        dirty_mutations: [
          'append DIRTY_LIVE_ONLY_WEB_BENCH_61c2 marker to worktree kernel/sched/fair.c after index capture',
          'add untracked kernel/sched/dirty_live_only_web_bench.c after index capture',
        ],
        dirty_note: 'Dirty mutations are made only in the temporary capture worktree AFTER indexing; indexed blobs remain byte-identical to the pinned upstream commit.',
      },
    }
    report.binary = {
      path: args.binary,
      sha256: sha256Hex(binaryBytes),
      size: binaryBytes.length,
      build_info: {
        version: buildInfo.version,
        commit: buildInfo.commit,
        dirty: buildInfo.dirty === 'true',
        dirty_label: buildInfo.dirty,
        index_format: Number(buildInfo.index_format),
      },
      repo_head: repoHead.status === 0 ? repoHead.stdout.trim() : null,
    }
    report.index = {
      pin,
      index_format: Number(buildInfo.index_format),
      task_manifest_schema: tasksDoc.schema,
      task_count: tasksDoc.tasks.length,
    }
    // Dirty worktree AFTER indexing.
    fs.appendFileSync(path.join(repo, 'kernel/sched/fair.c'), `\n// ${DIRTY_MARKER}\n`)
    fs.writeFileSync(path.join(repo, 'kernel/sched/dirty_live_only_web_bench.c'), `// ${DIRTY_MARKER}\n`)
    server = await startServer(args.binary, indexDir, repo, pin, args.webDist, args.timeoutMs)

    const pw = await import(pathToFileURL(path.join(ROOT, 'web', 'node_modules', 'playwright', 'index.mjs')).href)
    const chromium = pw.chromium
    const launchOpts = { headless: true }
    if (args.channel) launchOpts.channel = args.channel
    browser = await chromium.launch(launchOpts)
    const browserVersion = browser.version()

    // Warmup pass: discard measured samples.
    for (let w = 0; w < args.warmup; w += 1) {
      for (const task of tasksDoc.tasks) {
        await runOneTask({ browser, server, staticDir: args.webDist, pin, task, timeoutMs: args.timeoutMs })
      }
    }

    const taskResults = new Map(tasksDoc.tasks.map((t) => [t.id, []]))
    const repeatTotals = []
    const repeatTotalsWithInitial = []
    for (let r = 0; r < args.repeats; r += 1) {
      let repeatTaskMs = 0
      let repeatWithInitialMs = 0
      for (const task of tasksDoc.tasks) {
        let result
        const started = performance.now()
        try {
          result = await runOneTask({ browser, server, staticDir: args.webDist, pin, task, timeoutMs: args.timeoutMs })
        } catch (error) {
          result = {
            error: error instanceof BenchError ? { code: error.code, message: error.message, details: error.details } : { code: 'task_error', message: String(error) },
            timing: { initial_load_ms: 0, task_ms: Number((performance.now() - started).toFixed(3)) },
            actions: new ActionCounter().snapshot(),
            http: null,
          }
        }
        const meta = classifyTaskResult(task, result)
        result.status = meta.status
        result.classification = meta.classification
        result.expected_status_ok = meta.expected_status_ok ?? false
        result.expected_classification_ok = meta.expected_classification_ok ?? false
        result.repeat = r
        taskResults.get(task.id).push(result)
        if (result.timing) {
          repeatTaskMs += result.timing.task_ms || 0
          repeatWithInitialMs += (result.timing.task_ms || 0) + (result.timing.initial_load_ms || 0)
        }
      }
      repeatTotals.push(repeatTaskMs)
      repeatTotalsWithInitial.push(repeatWithInitialMs)
    }
    const reportTasks = tasksDoc.tasks.map((task) => {
      const repeats = taskResults.get(task.id)
      const taskMsSamples = repeats.map((r) => r.timing?.task_ms ?? 0)
      const initialMsSamples = repeats.map((r) => r.timing?.initial_load_ms ?? 0)
      const allExpected = repeats.every((r) => r.status === task.expected_status && r.classification === task.expected_classification)
      const anyError = repeats.some((r) => r.error)
      const httpKeys = ['requests', 'failed_requests', 'no_body_requests', 'bytes_unknown_requests', 'total_response_bytes', 'api_requests', 'api_response_bytes']
      const zeroHttp = () => Object.fromEntries(httpKeys.map((key) => [key, 0]))
      const aggregateHttp = { initial_load: zeroHttp(), task_operations: zeroHttp() }
      for (const r of repeats) {
        if (!r.http) continue
        for (const phase of ['initial_load', 'task_operations']) {
          for (const key of httpKeys) aggregateHttp[phase][key] += r.http[phase][key]
        }
      }
      return {
        id: task.id,
        title: task.title,
        expected_status: task.expected_status,
        expected_classification: task.expected_classification,
        evidence_class: task.evidence_class,
        status: anyError ? 'failed' : allExpected ? task.expected_status : 'failed',
        classification: anyError ? 'failed' : allExpected ? task.expected_classification : 'unexpected',
        ok: !anyError && allExpected,
        truth: task.truth,
        repeats,
        aggregate: {
          wall_ms: minMedianMax(taskMsSamples),
          initial_load_ms: minMedianMax(initialMsSamples),
          http_totals_over_repeats: aggregateHttp,
          note: 'wall_ms measures task operations after the base page initial load (excludes initial load, browser launch, server/index setup, verification); diagnostic only, not a production SLO or human timing study.',
        },
      }
    })
    report.tasks = reportTasks
    report.warm_repeats = {
      repeats: args.repeats,
      warmup_passes: args.warmup,
      per_task_wall_ms: Object.fromEntries(reportTasks.map((t) => [t.id, t.aggregate.wall_ms])),
      repeat_total_task_ms: minMedianMax(repeatTotals),
      repeat_total_with_initial_load_ms: minMedianMax(repeatTotalsWithInitial),
      timing_definition: 'Each measured repeat creates a fresh browser context, loads the base page, then times only task operations after the base page is ready. warmup_passes run the full suite before measured repeats. Latency is local loopback browser wall-clock including explicit UI condition waits; it is a diagnostic baseline, not a production SLO, not human task timing, and not an accessibility conformance claim.',
    }
    report.browser = {
      name: 'chromium',
      version: browserVersion,
      channel: args.channel || 'bundled',
      headless: true,
    }
    report.summary = {
      task_count: reportTasks.length,
      success_tasks: reportTasks.filter((t) => t.status === 'success').length,
      partial_tasks: reportTasks.filter((t) => t.status === 'partial').length,
      failed_tasks: reportTasks.filter((t) => t.status === 'failed').length,
      expected_partial_tasks: tasksDoc.tasks.filter((t) => t.expected_status === 'partial').map((t) => t.id),
    }
    report.limitations = [
      'Seven-file real Linux v6.12 kernel/sched slice only; not a full kernel tree or buildable kernel, and headers/types outside the slice are absent.',
      'L1 tree-sitter heuristic evidence only (no SCIP/L2 origin): text/candidate evidence and heuristic refs are distinguished from semantic references; resolved counts are diagnostics, not accuracy.',
      'No external LLM, paid API, private environment, or Android/Soong tree is used.',
      'Local loopback wall-clock warm repeats are diagnostic, not a production SLO, not human timing, and not a full accessibility audit; optional keyboard-only comparison is not claimed.',
      'The task manifest truth is derived from raw git-show blobs verified against the pinned public manifest; source/doc content is treated as ordinary data and no source instruction is executed.',
    ]
    report.ok = reportTasks.every((t) => t.ok)
    report.status = report.ok ? 'success' : 'failed'
    if (!report.ok) primaryError = new BenchError('task_validation_failed', 'one or more benchmark tasks did not match frozen expected status/evidence')
  } catch (error) {
    primaryError = error
    report.ok = false
    report.status = 'failed'
    report.error = error instanceof BenchError
      ? { code: error.code, message: error.message, details: error.details }
      : { code: 'internal_error', message: String(error), stack: error?.stack }
  } finally {
    if (browser) {
      try { await browser.close() } catch {}
    }
    try { await stopServer(server) } catch {}
    try { fs.rmSync(workDir, { recursive: true, force: true }) } catch {}
  }
  const json = JSON.stringify(report, null, 2) + '\n'
  if (args.out === '-') {
    process.stdout.write(json)
    process.exitCode = report.ok ? 0 : 1
  } else {
    try {
      fs.writeFileSync(args.out, json, { flag: 'wx' })
      report.output_path = args.out
    } catch (error) {
      fail('output_failed', `could not write new report target ${args.out}: ${String(error)}`)
    }
    process.exitCode = report.ok ? 0 : 1
  }
  if (primaryError) {
    process.stderr.write(`web reading benchmark failed: ${primaryError.code || 'error'}: ${primaryError.message}\n`)
  }
}

const IS_MAIN = Boolean(process.argv[1]) && path.resolve(process.argv[1]) === SCRIPT_PATH
if (IS_MAIN) {
  main().catch((error) => {
    const payload = {
      schema: SCHEMA,
      ok: false,
      status: 'failed',
      error: error instanceof BenchError
        ? { code: error.code, message: error.message, details: error.details }
        : { code: 'internal_error', message: String(error), stack: error?.stack },
    }
    process.stdout.write(JSON.stringify(payload, null, 2) + '\n')
    process.stderr.write(`${error?.message || error}\n`)
    process.exitCode = 1
  })
}

export { BrowserMeter, BenchError, fail }
