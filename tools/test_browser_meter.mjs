#!/usr/bin/env node
/**
 * Real-Chromium negative-control test for BrowserMeter (#161 review fix):
 * request-start registration, failed/body-unavailable accounting, unknown
 * failed bytes (never fabricated zero), api request-start counting and
 * fail-closed behavior for requestfailed / response body read errors.
 */

import assert from 'node:assert/strict'
import http from 'node:http'
import { BrowserMeter, BenchError } from './bench-web-reading.mjs'

function startFixtureServer() {
  const server = http.createServer((req, res) => {
    if (req.url === '/good') {
      res.writeHead(200, { 'Content-Type': 'text/plain' })
      res.end('hello')
      return
    }
    if (req.url === '/api/v1/ok') {
      res.writeHead(200, { 'Content-Type': 'application/json' })
      res.end('{"ok":true}')
      return
    }
    if (req.url === '/api/v1/aborted') {
      req.socket.destroy()
      return
    }
    if (req.url === '/api/v1/truncated') {
      res.writeHead(200, { 'Content-Type': 'text/plain', 'Content-Length': '100' })
      res.write('abc')
      setTimeout(() => {
        try { res.socket.destroy() } catch {}
      }, 20)
      return
    }
    if (req.url === '/api/v1/204') {
      res.writeHead(204)
      res.end()
      return
    }
    res.writeHead(404, { 'Content-Type': 'text/plain' })
    res.end('not found')
  })
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => resolve({ server, port: server.address().port }))
  })
}

async function main() {
  const hardTimeout = setTimeout(() => { console.error('HARD TIMEOUT'); process.exit(2) }, 45000)
  const { chromium } = await import('../web/node_modules/playwright/index.mjs')
  const { server, port } = await startFixtureServer()
  const base = `http://127.0.0.1:${port}`
  let browser
  try {
    browser = await chromium.launch({ headless: true })
  } catch (bundledError) {
    const channel = process.env.BROWSER_CHANNEL || 'chrome'
    browser = await chromium.launch({ headless: true, channel })
  }
  try {
    const context = await browser.newContext()
    const meter = new BrowserMeter({ failClosed: false })
    meter.attach(context)
    meter.begin('task_operations')
    const page = await context.newPage()
    await page.goto(`${base}/good`, { waitUntil: 'load' })
    await page.evaluate(async () => {
      for (const path of ['/api/v1/ok', '/api/v1/aborted', '/api/v1/truncated', '/api/v1/204']) {
        try {
          const response = await fetch(path, { cache: 'no-store' })
          await response.text()
        } catch {}
      }
    })
    const snapshot = await meter.settle()
    await context.close()

    const byPath = Object.fromEntries(snapshot.exchanges.map((e) => [e.path, e]))
    assert.equal(snapshot.requests, 5, `expected 5 started requests, got ${snapshot.requests}`)
    assert.equal(snapshot.exchanges.length, 5)
    assert.equal(snapshot.failed_requests, 2)
    assert.equal(snapshot.bytes_unknown_requests, 2)
    assert.equal(snapshot.no_body_requests, 1)
    assert.equal(snapshot.api_requests, 4, 'api_requests must count failed/no-body API requests started')
    assert.equal(snapshot.total_response_bytes, null, 'failed unknown bytes must not be reported as a known total')
    assert.equal(snapshot.api_response_bytes, null, 'failed unknown API bytes must not be reported as known zero')

    assert.equal(byPath['/good'].failed, false)
    assert.equal(byPath['/good'].body_available, true)
    assert.equal(byPath['/good'].bytes, 5)
    assert.equal(byPath['/good'].api, false)
    assert.equal(byPath['/api/v1/ok'].status, 200)
    assert.equal(byPath['/api/v1/ok'].failed, false)
    assert.equal(byPath['/api/v1/ok'].body_available, true)
    assert.equal(byPath['/api/v1/ok'].bytes, 11)
    assert.equal(byPath['/api/v1/ok'].api, true)

    assert.equal(byPath['/api/v1/aborted'].failed, true)
    assert.equal(byPath['/api/v1/aborted'].failure != null, true)
    assert.equal(byPath['/api/v1/aborted'].status, null)
    assert.equal(byPath['/api/v1/aborted'].bytes, null)
    assert.equal(byPath['/api/v1/aborted'].body_available, false)
    assert.equal(byPath['/api/v1/aborted'].body_unavailable_reason, 'request_failed')

    assert.equal(byPath['/api/v1/truncated'].failed, true)
    assert.equal(byPath['/api/v1/truncated'].status, 200)
    assert.equal(byPath['/api/v1/truncated'].bytes, null)
    assert.equal(byPath['/api/v1/truncated'].body_available, false)
    assert.equal(byPath['/api/v1/truncated'].body_unavailable_reason, 'body_read_error')
    assert.equal(byPath['/api/v1/truncated'].api, true)

    assert.equal(byPath['/api/v1/204'].failed, false)
    assert.equal(byPath['/api/v1/204'].status, 204)
    assert.equal(byPath['/api/v1/204'].bytes, 0)
    assert.equal(byPath['/api/v1/204'].body_available, false)
    assert.equal(byPath['/api/v1/204'].body_unavailable_reason, 'no_body_status_204')
    assert.equal(byPath['/api/v1/204'].api, true)

    // Default fail-closed meter must throw typed error on requestfailed / body error.
    const strictContext = await browser.newContext()
    const strictMeter = new BrowserMeter()
    strictMeter.attach(strictContext)
    strictMeter.begin('task_operations')
    const strictPage = await strictContext.newPage()
    await strictPage.goto(`${base}/good`, { waitUntil: 'load' })
    await strictPage.evaluate(async () => {
      try { await fetch('/api/v1/aborted') } catch {}
    })
    await assert.rejects(() => strictMeter.settle(), (error) => error instanceof BenchError && error.code === 'browser_request_failed')
    await strictContext.close()
    console.log(JSON.stringify({ ok: true, snapshot: { requests: snapshot.requests, failed_requests: snapshot.failed_requests, no_body_requests: snapshot.no_body_requests, api_requests: snapshot.api_requests, total_response_bytes: snapshot.total_response_bytes, api_response_bytes: snapshot.api_response_bytes } }))
  } finally {
    if (browser) await browser.close()
    server.close()
    server.closeAllConnections?.()
    clearTimeout(hardTimeout)
  }
}

main().catch((error) => {
  console.error(error?.stack || String(error))
  process.exitCode = 1
})
