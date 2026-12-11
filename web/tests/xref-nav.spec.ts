import { expect, test, type Page } from '@playwright/test'

const APP_URL =
  process.env.OPENXREF_URL ??
  'https://competitor-opengrok.x-ringtek1.com/openxref/'

async function openPanicFile(page: Page, expectSymbols = true) {
  await page.goto(APP_URL, { waitUntil: 'domcontentloaded' })
  await expect(page.locator('#stats')).toContainText('files')
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  await page
    .locator('.hit')
    .filter({ hasText: 'unix_syscall' })
    .first()
    .click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  if (expectSymbols) {
    await expect(page.locator('.xref-symbol').first()).toBeVisible()
  }
}

async function clickSymbol(page: Page, text: string) {
  const symbol = page.locator('.xref-symbol').filter({ hasText: text }).first()
  await symbol.scrollIntoViewIfNeeded()
  await symbol.click()
}

test('clickable symbols navigate to definition and references', async ({ page }) => {
  await openPanicFile(page)
  expect(await page.locator('.xref-symbol').count()).toBeGreaterThan(20)
  await clickSymbol(page, 'throttle_lowpri_io')
  await expect(page.locator('#filebar')).toContainText('spec_vnops.c')
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-ref').first()).toBeVisible()
})

test('source viewer is read-only but remains selectable', async ({ page }) => {
  await openPanicFile(page)
  const content = page.locator('.cm-content')
  const before = await content.innerText()
  await content.click()
  await page.keyboard.type('THIS_MUST_NOT_EDIT')
  expect(await content.innerText()).toBe(before)
  await expect(content).toHaveAttribute('contenteditable', 'false')
})

test('blank and unresolved clicks do not issue xref requests', async ({ page }) => {
  let xrefRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/xref?')) xrefRequests++
  })
  await openPanicFile(page)
  const before = xrefRequests

  const unresolved = page.locator('.xref-unresolved').first()
  if ((await unresolved.count()) > 0) {
    await unresolved.scrollIntoViewIfNeeded()
    await unresolved.click()
    await page.waitForTimeout(400)
    expect(xrefRequests).toBe(before)
  }

  const blank = await page.evaluate(() => {
    const line = [...document.querySelectorAll('.cm-line')].find(
      (element) =>
        element.textContent !== null &&
        element.textContent.trim().length > 0 &&
        element.querySelector('.xref-symbol') === null,
    )
    if (!line) return null
    line.scrollIntoView({ block: 'center' })
    const rect = line.getBoundingClientRect()
    return { x: rect.left + 3, y: rect.top + rect.height / 2 }
  })
  expect(blank).not.toBeNull()
  await page.mouse.click(blank!.x, blank!.y)
  await page.waitForTimeout(400)
  expect(xrefRequests).toBe(before)
})

test('truncated spans keep the point-query fallback', async ({ page }) => {
  await page.route(/\/api\/v1\/xref\/spans/, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        snapshot_id: 'test',
        path: 'test.c',
        start_line: 0,
        end_line: 1000,
        complete: false,
        truncated: true,
        spans: [],
      }),
    }),
  )
  let xrefRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/xref?')) xrefRequests++
  })
  await openPanicFile(page, false)
  expect(await page.locator('.xref-symbol').count()).toBe(0)
  const before = xrefRequests
  const line = page.locator('.cm-line').filter({ hasText: 'panic(' }).first()
  await expect(line).toBeVisible()
  await line.click({ position: { x: 12, y: 5 } })
  await page.waitForTimeout(500)
  expect(xrefRequests).toBeGreaterThan(before)
})

test('slow spans for A cannot overwrite a faster B', async ({ page }) => {
  await page.route(/\/api\/v1\/xref\/spans/, async (route) => {
    if (route.request().url().includes('systemcalls.c')) {
      await new Promise((resolve) => setTimeout(resolve, 1800))
    }
    await route.continue()
  })
  await page.goto(APP_URL, { waitUntil: 'domcontentloaded' })
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  await page
    .locator('.hit')
    .filter({ hasText: 'unix_syscall' })
    .first()
    .click()
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await page.waitForTimeout(2200)
  await expect(page.locator('#filebar')).toContainText('README.md')
  expect(await page.locator('.xref-symbol').count()).toBe(0)
})

test('slow xref/refs for A cannot overwrite a faster B', async ({ page }) => {
  await page.route(/\/api\/v1\/xref\?/, async (route) => {
    if (route.request().url().includes('systemcalls.c')) {
      await new Promise((resolve) => setTimeout(resolve, 1800))
    }
    await route.continue()
  })
  await page.route(/\/api\/v1\/refs\?/, async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 1800))
    await route.continue()
  })
  await openPanicFile(page)
  const symbol = page
    .locator('.xref-symbol')
    .filter({ hasText: 'throttle_lowpri_io' })
    .first()
  await symbol.scrollIntoViewIfNeeded()
  await symbol.click()
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await page.waitForTimeout(2200)
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#xref')).toContainText('Cross references appear here')
  expect(await page.locator('.xref-ref').count()).toBe(0)
})

test('primary_symbol_id, not targets[0], controls navigation', async ({ page }) => {
  await openPanicFile(page)
  await page.route(/\/api\/v1\/xref\?/, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        snapshot_id: 'test',
        status: 'resolved',
        primary_symbol_id: 2,
        targets: [
          {
            symbol_id: 1,
            rank: 0,
            confidence: 'heuristic',
            name: 'wrong',
            kind: 'function',
            role: 'definition',
            scheme: 'l1',
            raw_symbol: 'wrong',
            location: {
              path: 'bsd/dev/arm/systemcalls.c',
              start_line: 200,
              start_character: 0,
              end_line: 200,
              end_character: 5,
            },
            definition: {
              path: 'bsd/dev/arm/systemcalls.c',
              start_line: 200,
              start_character: 0,
              end_line: 200,
              end_character: 5,
            },
            via: null,
            origins: ['l1'],
          },
          {
            symbol_id: 2,
            rank: 0,
            confidence: 'heuristic',
            name: 'right',
            kind: 'function',
            role: 'definition',
            scheme: 'l1',
            raw_symbol: 'right',
            // The clicked occurrence is a declaration in the current file;
            // navigation must use the separate real definition below.
            location: {
              path: 'bsd/dev/arm/systemcalls.c',
              start_line: 200,
              start_character: 0,
              end_line: 200,
              end_character: 5,
            },
            definition: {
              path: 'bsd/kern/kern_shutdown.c',
              start_line: 100,
              start_character: 0,
              end_line: 100,
              end_character: 5,
            },
            via: null,
            origins: ['l1'],
          },
        ],
        refs_for: 2,
        refs_endpoint: '/api/v1/refs',
        via_reference: true,
        candidate_count: 2,
        candidates_truncated: false,
      }),
    }),
  )
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('kern_shutdown.c')
  await expect(page.locator('#xref')).toContainText('right')
})
