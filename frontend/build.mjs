import { cp, mkdir, mkdtemp, readdir, readFile, realpath, rename, rm, writeFile } from 'node:fs/promises'
import { createServer, request } from 'node:http'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import zlib from 'node:zlib'
import { build, context } from 'esbuild'

const development = process.argv.includes('--dev')
const outdir = development ? '.dev' : 'dist'
const options = {
  entryPoints: ['src/main.tsx', 'src/mobile-entry.tsx', 'src/capsule-entry.ts'],
  bundle: true,
  splitting: true,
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
  chunkNames: 'assets/chunk-[name]-[hash]',
  metafile: true,
  logLevel: development ? 'warning' : 'info',
}

const template = await readFile('index.html', 'utf8')

function collectStaticImportChunks(metafile, entryKey) {
  const seen = new Set()
  const out = []
  function walk(k) {
    if (!k || seen.has(k) || !metafile.outputs[k]) return
    seen.add(k)
    for (const imp of metafile.outputs[k].imports || []) {
      if (imp.kind === 'import-statement' && metafile.outputs[imp.path]) {
        out.push('/assets/' + basename(imp.path))
        walk(imp.path)
      }
    }
  }
  walk(entryKey)
  return [...new Set(out)]
}

async function writeHtmlPage(filename, js, css, preloads = [], directory = outdir) {
  const preloadTags = preloads
    .map(href => `  <link rel="modulepreload" href="${href}" />`)
    .join('\n')
  const headInsert = [
    css ? `  <link rel="stylesheet" href="${css}" />` : '',
    preloadTags,
  ]
    .filter(Boolean)
    .join('\n')
  const html = template
    .replace('/src/main.tsx', js)
    .replace('</head>', `${headInsert}\n  </head>`)
  await writeFile(join(directory, filename), html)
}

async function precompressAssets(stageDir) {
  const assetsDir = join(stageDir, 'assets')
  const names = await readdir(assetsDir)
  await Promise.all(
    names
      .filter(n => n.endsWith('.js') || n.endsWith('.css') || n.endsWith('.svg'))
      .map(async name => {
        const full = join(assetsDir, name)
        const raw = await readFile(full)
        if (raw.length < 512) return
        const gz = zlib.gzipSync(raw, { level: 9 })
        if (gz.length + 64 < raw.length) {
          await writeFile(`${full}.gz`, gz)
        }
      }),
  )
}

if (development) {
  await mkdir(outdir, { recursive: true })
  await cp('public', outdir, { recursive: true })
  await writeHtmlPage('index.html', '/assets/main.js', '/assets/main.css')
  await writeHtmlPage('drop.html', '/assets/mobile-entry.js', '/assets/mobile-entry.css')
  await writeHtmlPage('capsule.html', '/assets/capsule-entry.js', '/assets/capsule-entry.css')
  const bundler = await context(options)
  const assets = await bundler.serve({ host: '127.0.0.1', port: 0, servedir: outdir })
  const apiPort = process.env.AIRBRIDGE_API_PORT || '54880'
  const server = createServer((incoming, outgoing) => {
    const rawUrl = incoming.url || '/'
    const isBackend = /^\/(api|dav|shortcuts)(?:\/|\?|$)/.test(rawUrl)
    const targetPort = isBackend ? Number(apiPort) : assets.port
    let forwardPath = rawUrl
    if (!isBackend) {
      const [p, q = ''] = rawUrl.split('?')
      const isDocRoute =
        p === '/' || p === '/index.html' || p === '/drop' || p.startsWith('/drop/') || p === '/capsule.html'
      if (isDocRoute) {
        const sp = new URLSearchParams(q)
        if (sp.get('window') === 'capsule' || p === '/capsule.html') {
          forwardPath = `/capsule.html${q ? '?' + q : ''}`
        } else if (p === '/drop' || p.startsWith('/drop/') || sp.get('mode') === 'mobile') {
          forwardPath = `/drop.html${q ? '?' + q : ''}`
        }
      }
    }
    const proxy = request(
      {
        hostname: '127.0.0.1',
        port: targetPort,
        path: forwardPath,
        method: incoming.method,
        headers: {
          ...incoming.headers,
          host: isBackend
            ? incoming.headers.host || `127.0.0.1:${apiPort}`
            : `127.0.0.1:${assets.port}`,
        },
      },
      response => {
        outgoing.writeHead(response.statusCode || 502, response.headers)
        response.pipe(outgoing)
      },
    )
    proxy.on('error', () => {
      if (!outgoing.headersSent)
        outgoing.writeHead(502, { 'Content-Type': 'application/json; charset=utf-8' })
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
  const stage = join(work, 'next'),
    previous = join(work, 'previous')
  let moved = false
  try {
    const { metafile } = await build({ ...options, outdir: stage })
    await mkdir(stage, { recursive: true })
    await cp('public', stage, { recursive: true })

    const findEntry = suffix =>
      Object.entries(metafile.outputs).find(
        ([, file]) => file.entryPoint && file.entryPoint.replace(/\\/g, '/').endsWith(suffix),
      )

    const [mainKey, mainOut] = findEntry('src/main.tsx')
    const [mobKey, mobOut] = findEntry('src/mobile-entry.tsx')
    const [capKey, capOut] = findEntry('src/capsule-entry.ts')

    const sharedCssHref = '/assets/' + basename(mainOut.cssBundle)
    for (const dupCss of [mobOut.cssBundle, capOut.cssBundle]) {
      if (dupCss && basename(dupCss) !== basename(mainOut.cssBundle)) {
        await rm(join(stage, 'assets', basename(dupCss)), { force: true })
      }
    }

    await writeHtmlPage(
      'index.html',
      '/assets/' + basename(mainKey),
      sharedCssHref,
      collectStaticImportChunks(metafile, mainKey),
      stage,
    )
    await writeHtmlPage(
      'drop.html',
      '/assets/' + basename(mobKey),
      sharedCssHref,
      collectStaticImportChunks(metafile, mobKey),
      stage,
    )
    await writeHtmlPage(
      'capsule.html',
      '/assets/' + basename(capKey),
      sharedCssHref,
      collectStaticImportChunks(metafile, capKey),
      stage,
    )

    await precompressAssets(stage)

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
