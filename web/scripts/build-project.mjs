import { build } from 'vite'

const base = process.argv[2] || process.env.OPENXREF_BASE
if (!base || !base.startsWith('/') || !base.endsWith('/')) {
  console.error(
    'project base is required: npm run build:project -- /openxref/<project>/',
  )
  process.exit(1)
}
await build({
  base,
  build: { outDir: 'dist-openxref', sourcemap: false },
})
