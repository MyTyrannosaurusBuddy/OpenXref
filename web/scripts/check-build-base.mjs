import fs from 'node:fs'
import path from 'node:path'

const [dir, prefix] = process.argv.slice(2)
if (!dir || prefix === undefined) {
  console.error('usage: node scripts/check-build-base.mjs <dist-dir> <url-prefix>')
  process.exit(1)
}
const normalized = prefix.endsWith('/') ? prefix : `${prefix}/`
const index = path.join(dir, 'index.html')
if (!fs.existsSync(index)) {
  console.error(`missing ${index}`)
  process.exit(1)
}
const html = fs.readFileSync(index, 'utf8')
const urls = [...html.matchAll(/(?:src|href)="([^"]+)"/g)].map((m) => m[1])
const assets = urls.filter((url) => url.includes('/assets/'))
if (assets.length === 0) {
  console.error(`no hashed assets found in ${index}`)
  process.exit(1)
}
for (const url of assets) {
  if (!url.startsWith(normalized)) {
    console.error(`${url} is not under ${normalized}`)
    process.exit(1)
  }
  const file = path.join(dir, url.slice(normalized.length))
  if (!fs.existsSync(file)) {
    console.error(`asset ${url} does not exist at ${file}`)
    process.exit(1)
  }
}
console.log(`OK ${dir}: ${assets.length} asset(s) under ${normalized}`)
