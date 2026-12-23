import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: './tests',
  testMatch: [
    '**/file-history-real.e2e.ts',
    '**/file-history-pages-real.e2e.ts',
    '**/file-blame-real.e2e.ts',
    '**/file-diff-real.e2e.ts',
    '**/file-basename-real.e2e.ts',
    '**/file-basename-prefix-real.e2e.ts',
    '**/file-basename-prefix-suggestions-real.e2e.ts',
    '**/file-path-prefix-real.e2e.ts',
    '**/file-path-prefix-suggestions-real.e2e.ts',
    '**/symbol-prefix-real.e2e.ts',
    '**/symbol-prefix-suggestions-real.e2e.ts',
    '**/symbol-substring-real.e2e.ts',
    '**/symbol-qualified-real.e2e.ts',
    '**/directory-history-real.e2e.ts',
    '**/directory-history-pages-real.e2e.ts',
    '**/tree-descendant-real.e2e.ts',
  ],
  timeout: 120_000,
  expect: { timeout: 15_000 },
  fullyParallel: false,
  workers: 1,
  reporter: 'list',
  use: {
    channel: process.env.CI ? undefined : 'chrome',
    headless: true,
    screenshot: 'only-on-failure',
    trace: 'retain-on-failure',
  },
})
