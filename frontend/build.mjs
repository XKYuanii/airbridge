import { cp, mkdir, mkdtemp, readFile, realpath, rename, rm, writeFile } from 'node:fs/promises'
import { createServer, request } from 'node:http'
import { basename, dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { build, context } from 'esbuild'

const development = process.argv.includes('--dev')
const outdir = development ? '.dev' : 'dist'
const options = {
  entryPoints: ['src/main.tsx'],
  bundle: true,
  minify: !development,
  treeShaking: true,
  charset: 'utf8',
  legalComments: 'none',
  drop: development ? [] : ['debugger'],
  format: 'esm',
  target: 'es2022',
  loader: { '.svg': 'dataurl' },
  outdir,
  entryNames: development ? 'assets/[name]' : 'assets/[name]-[hash]',
  metafile: true,
  logLevel: development ? 'warning' : 'info',
}

const template = await readFile('index.html', 'utf8')
async function writeIndex(js, css, directory = outdir) {
  const html = template
    .replace('/src/main.tsx', js)
    .replace('</head>', `  <link rel="stylesheet" href="${css}" />\n  </head>`)
  await mkdir(directory, { recursive: true })
  await cp('public', directory, { recursive: true })
  await writeFile(join(directory, 'index.html'), html)
}

if (development) {
  await writeIndex('/assets/main.js', '/assets/main.css')
  const bundler = await context(options)
  const assets = await bundler.serve({ host: '127.0.0.1', port: 0, servedir: outdir })
  const apiPort = process.env.AIRBRIDGE_API_PORT || '54880'
  const server = createServer((incoming, outgoing) => {
    const isBackend = /^\/(api|dav|drop|shortcuts)(?:\/|\?|$)/.test(incoming.url || '')
    const targetPort = isBackend ? Number(apiPort) : assets.port
    const proxy = request({
      hostname: '127.0.0.1',
      port: targetPort,
      path: incoming.url,
      method: incoming.method,
      headers: { ...incoming.headers, host: isBackend ? (incoming.headers.host || `127.0.0.1:${apiPort}`) : `127.0.0.1:${assets.port}` },
    }, response => {
      outgoing.writeHead(response.statusCode || 502, response.headers)
      response.pipe(outgoing)
    })
    proxy.on('error', () => {
      if (!outgoing.headersSent) outgoing.writeHead(502, { 'Content-Type': 'application/json; charset=utf-8' })
      outgoing.end(JSON.stringify({ detail: '无法连接本地传输服务' }))
    })
    outgoing.on('close', () => proxy.destroy())
    incoming.pipe(proxy)
  })
  server.listen(5175, '127.0.0.1', () => console.log('AirBridge dev server http://127.0.0.1:5175'))
} else {
  const root = await realpath(dirname(fileURLToPath(import.meta.url)))
  const dest = resolve(root, outdir)
  const work = await mkdtemp(join(root, '.publish-'))
  const stage = join(work, 'next'), previous = join(work, 'previous')
  let moved = false
  try {
    const { metafile } = await build({ ...options, outdir: stage })
    const [, output] = Object.entries(metafile.outputs).find(([, file]) => file.entryPoint)
    const entry = Object.keys(metafile.outputs).find(k => metafile.outputs[k].entryPoint)
    await writeIndex('/assets/' + basename(entry), '/assets/' + basename(output.cssBundle), stage)
    try {
      await rename(dest, previous)
      moved = true
    } catch (error) {
      if (error.code !== 'ENOENT') throw error
    }
    await rename(stage, dest)
    moved = false
  } finally {
    if (moved) await rename(previous, dest)
    await rm(work, { recursive: true, force: true })
  }
}
