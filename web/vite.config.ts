import { execSync } from 'node:child_process'

import { defineConfig } from 'vite'

function git(command: string): string {
  try {
    return execSync(command, { stdio: ['ignore', 'pipe', 'ignore'] })
      .toString()
      .trim()
  } catch {
    return ''
  }
}

const commit =
  process.env.OPENXREF_BUILD_COMMIT || git('git rev-parse HEAD') || 'unknown'
const dirty =
  process.env.OPENXREF_BUILD_DIRTY ||
  (git('git status --porcelain --untracked-files=no') ? 'true' : 'false')
const short = commit === 'unknown' ? 'unknown' : commit.slice(0, 12)

export default defineConfig({
  define: {
    __OPENXREF_BUILD_COMMIT__: JSON.stringify(commit),
    __OPENXREF_BUILD_SHORT__: JSON.stringify(short),
    __OPENXREF_BUILD_DIRTY__: JSON.stringify(dirty),
  },
  server: {
    port: 5173,
    proxy: {
      '/api': 'http://127.0.0.1:7890',
    },
  },
  build: {
    outDir: 'dist',
    sourcemap: false,
  },
})
