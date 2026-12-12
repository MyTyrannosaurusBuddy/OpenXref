import { execSync } from 'node:child_process'

import { defineConfig } from 'vite'

interface GitResult {
  ok: boolean
  value: string
}

function git(command: string): GitResult {
  try {
    return {
      ok: true,
      value: execSync(command, { stdio: ['ignore', 'pipe', 'ignore'] })
        .toString()
        .trim(),
    }
  } catch {
    return { ok: false, value: '' }
  }
}

const envCommit = process.env.OPENXREF_BUILD_COMMIT
const gitCommit = git('git rev-parse HEAD')
const commit = envCommit || gitCommit.value || 'unknown'
const validCommit =
  commit === 'unknown' ||
  ((commit.length === 40 || commit.length === 64) &&
    [...commit].every((c) => /[0-9a-fA-F]/.test(c)))
if (!validCommit) {
  throw new Error('OPENXREF_BUILD_COMMIT must be a full 40/64 hex SHA or unknown')
}

const envDirty = process.env.OPENXREF_BUILD_DIRTY
const status = gitCommit.ok
  ? git('git status --porcelain --untracked-files=no')
  : { ok: false, value: '' }
const gitDirty = !gitCommit.ok || !status.ok
  ? 'unknown'
  : status.value
    ? 'true'
    : 'false'
const dirty = envDirty || gitDirty
if (!['true', 'false', 'unknown'].includes(dirty)) {
  throw new Error('OPENXREF_BUILD_DIRTY must be true, false or unknown')
}
const short = commit === 'unknown' ? 'unknown' : commit.slice(0, 12)
const base = process.env.OPENXREF_BASE || '/'
const apiPrefix = (base.replace(/\/+$/, '') || '') + '/api'

export default defineConfig({
  // Standalone/root builds are the default. Project builds pass
  // OPENXREF_BASE=/openxref/<project>/ explicitly.
  base,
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
      // The editor calls `${BASE_URL}api/v1/...`. In dev the Rust server is
      // root-mounted, so strip a project base before forwarding.
      [apiPrefix]: {
        target: process.env.OPENXREF_DEV_API || 'http://127.0.0.1:7890',
        rewrite: (path) => path.replace(apiPrefix, '/api'),
      },
    },
  },
  build: {
    outDir: 'dist',
    sourcemap: false,
  },
})
