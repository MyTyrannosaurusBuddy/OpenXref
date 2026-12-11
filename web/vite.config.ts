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

const envCommit = process.env.OPENXREF_BUILD_COMMIT
const gitCommit = git('git rev-parse HEAD')
const commit = envCommit || gitCommit || 'unknown'
const validCommit =
  commit === 'unknown' ||
  ((commit.length >= 7 && commit.length <= 64) &&
    [...commit].every((c) => /[0-9a-fA-F]/.test(c)))
if (!validCommit) throw new Error('OPENXREF_BUILD_COMMIT must be hex or unknown')

const envDirty = process.env.OPENXREF_BUILD_DIRTY
const gitDirty = gitCommit
  ? git('git status --porcelain --untracked-files=no')
    ? 'true'
    : 'false'
  : 'unknown'
const dirty = envDirty || gitDirty
if (!['true', 'false', 'unknown'].includes(dirty)) {
  throw new Error('OPENXREF_BUILD_DIRTY must be true, false or unknown')
}
const short = commit === 'unknown' ? 'unknown' : commit.slice(0, 12)

export default defineConfig({
  define: {
    __OPENXREF_BUILD_COMMIT__: JSON.stringify(commit),
    __OPENXREF_BUILD_SHORT__: JSON.stringify(short),
    __OPENXREF_BUILD_DIRTY__: JSON.stringify(dirty),
  },
  plugins: [
    {
      name: 'openxref-build-info',
      generateBundle() {
        this.emitFile({
          type: 'asset',
          fileName: 'build-info.json',
          source: `${JSON.stringify({ commit, short, dirty }, null, 2)}\n`,
        })
      },
    },
  ],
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
