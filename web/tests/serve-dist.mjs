import http from 'node:http'
import fs from 'node:fs'
import path from 'node:path'

const root = path.resolve('dist-openxref')
const port = 4173

const types = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
}

const server = http.createServer((req, res) => {
  const raw = new URL(req.url ?? '/', 'http://127.0.0.1').pathname
  let pathname = decodeURIComponent(raw)
  if (pathname === '/openxref' || pathname === '/openxref/') pathname = '/'
  else if (pathname.startsWith('/openxref/')) pathname = pathname.slice('/openxref'.length)
  if (!path.extname(pathname)) pathname = '/index.html'
  const file = path.resolve(root, `.${pathname}`)
  if (!file.startsWith(root + path.sep)) {
    res.writeHead(403)
    res.end('forbidden')
    return
  }
  fs.readFile(file, (error, body) => {
    if (error) {
      res.writeHead(error.code === 'ENOENT' ? 404 : 500)
      res.end(error.code ?? 'error')
      return
    }
    res.writeHead(200, { 'Content-Type': types[path.extname(file)] ?? 'application/octet-stream' })
    res.end(body)
  })
})

server.listen(port, '127.0.0.1', () => {
  console.log(`fixture UI on http://127.0.0.1:${port}/openxref/`)
})
