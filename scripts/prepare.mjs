import fs from 'fs'
import path from 'path'
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { pipeline } from 'node:stream/promises'

const cwd = process.cwd()
const platform = process.platform

// 目标架构解析优先级：命令行参数 > npm_config_arch 环境变量 > 当前进程架构
const SUPPORTED_ARCHS = ['x64', 'ia32', 'arm64']
const FLAGS = new Set(['--native', '--concord-only', '--geo-only', '--pinned'])
function resolveTargetArch() {
  const args = process.argv.slice(2).filter((arg) => !FLAGS.has(arg))
  if (args.length !== 0) {
    return args[0].replace('--', '')
  }
  const npmArch = process.env.npm_config_arch
  if (npmArch && SUPPORTED_ARCHS.includes(npmArch)) {
    return npmArch
  }
  return process.arch
}
const arch = resolveTargetArch()
const targetKey = `${platform}-${arch}`
const usePinned = process.argv.includes('--pinned')

function loadPins() {
  return JSON.parse(fs.readFileSync(new URL('./native-concord.json', import.meta.url), 'utf8'))
}

const LEGACY_TSNET_LIBRARIES = [
  'libconcord_tsnet.dylib',
  'libconcord_tsnet.so',
  'concord_tsnet.dll'
]

function concordPin(manifest) {
  const { source, sources, targets } = manifest
  const asset = targets[targetKey]
  if (!asset) throw new Error(`Unsupported Concord target "${targetKey}"`)
  const targetFile = platform === 'win32' ? 'concord.exe' : 'concord'
  if (!usePinned && source?.release) {
    if (
      !/^[\w.-]+\/[\w.-]+$/.test(source.repository || '') ||
      !/^[\w.-]+$/.test(source.release || '')
    ) {
      throw new Error(`Invalid Concord rolling release pin for "${targetKey}"`)
    }
    return {
      mode: 'release',
      target: targetKey,
      targetFile,
      repository: source.repository,
      release: source.release,
      expectedLibrary: asset.library || null,
      manifestURL: `https://github.com/${source.repository}/releases/download/${source.release}/concord-manifest.json`,
      checksumsURL: `https://github.com/${source.repository}/releases/download/${source.release}/SHA256SUMS`
    }
  }
  const {
    name,
    sha256,
    binarySha256,
    library = null,
    librarySha256 = null,
    source: sourceKey
  } = asset
  const { repository, version, tag = version } = sources[sourceKey]
  const hasLibrary = library != null || librarySha256 != null
  if (
    !version ||
    !/^concord-[\w.-]+\.(?:tar\.gz|zip)$/.test(name) ||
    ![sha256, binarySha256].every((hash) => /^[a-f0-9]{64}$/.test(hash)) ||
    (hasLibrary &&
      (!/^(?:libconcord_tsnet\.(?:so|dylib)|concord_tsnet\.dll)$/.test(library || '') ||
        !/^[a-f0-9]{64}$/.test(librarySha256 || '')))
  ) {
    throw new Error(`Invalid Concord pin for "${targetKey}" in scripts/native-concord.json`)
  }
  return {
    mode: 'pinned',
    target: targetKey,
    targetFile,
    name,
    downloadURL: `https://github.com/${repository}/releases/download/${tag}/${name}`,
    sha256,
    binarySha256,
    library,
    librarySha256
  }
}

function geoPins(manifest) {
  const geo = manifest.geo
  if (
    !geo ||
    !/^[\w.-]+\/[\w.-]+$/.test(geo.repository || '') ||
    !/^[a-f0-9]{40}$/.test(geo.commit || '') ||
    !geo.files
  ) {
    throw new Error('Invalid Geo database pin in scripts/native-concord.json')
  }
  const required = ['country.mmdb', 'geoip.metadb', 'geosite.dat', 'ASN.mmdb']
  return required.map((file) => {
    const entry = geo.files[file]
    if (
      !entry ||
      !/^[\w.-]+$/.test(entry.source || '') ||
      !/^[a-f0-9]{64}$/.test(entry.sha256 || '')
    ) {
      throw new Error(`Invalid Geo pin for "${file}" in scripts/native-concord.json`)
    }
    return {
      file,
      sha256: entry.sha256,
      downloadURLs: [
        `https://raw.githubusercontent.com/${geo.repository}/${geo.commit}/${entry.source}`,
        `https://cdn.jsdelivr.net/gh/${geo.repository}@${geo.commit}/${entry.source}`
      ]
    }
  })
}

const DEFAULT_RETRY_DELAY_MS = 1000
const MAX_RETRY_DELAY_MS = 30_000

function baseRetryDelayMs() {
  const raw = process.env.PREPARE_RETRY_DELAY_MS
  if (raw == null || raw === '') return DEFAULT_RETRY_DELAY_MS
  const parsed = Number(raw)
  return Number.isFinite(parsed) && parsed >= 0 ? parsed : DEFAULT_RETRY_DELAY_MS
}

function parseRetryAfter(header) {
  if (!header) return 0
  const trimmed = header.trim()
  if (/^\d+$/.test(trimmed)) return Number(trimmed) * 1000
  const dateMs = Date.parse(trimmed)
  return Number.isNaN(dateMs) ? 0 : Math.max(0, dateMs - Date.now())
}

function retryDelayMs(attempt, err) {
  const base = baseRetryDelayMs()
  if (base === 0) return 0
  const backoff = Math.min(base * 2 ** attempt, MAX_RETRY_DELAY_MS)
  const retryAfter = typeof err?.retryAfterMs === 'number' ? err.retryAfterMs : 0
  return Math.min(Math.max(backoff, retryAfter), MAX_RETRY_DELAY_MS)
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

async function verifySha256(file, expected) {
  const hash = createHash('sha256')
  for await (const chunk of fs.createReadStream(file)) hash.update(chunk)
  const actual = hash.digest('hex')
  if (actual !== expected) {
    throw new Error(
      `SHA-256 mismatch for ${path.basename(file)}: expected ${expected}, got ${actual}`
    )
  }
}

async function fetchText(url) {
  const response = await fetch(url, {
    method: 'GET',
    signal: globalThis.AbortSignal.timeout(60_000)
  })
  if (!response.ok) {
    const err = new Error(`Download failed (${response.status}) for "${url}"`)
    err.status = response.status
    err.retryAfterMs = parseRetryAfter(response.headers?.get?.('retry-after'))
    throw err
  }
  return await response.text()
}

async function resolveRollingReleasePin(binInfo) {
  const baseUrl = `https://github.com/${binInfo.repository}/releases/download/${binInfo.release}`
  const perTargetURL = `${baseUrl}/concord-manifest-${binInfo.target}.json`
  let remote = null
  let asset = null
  let checksumsText = null
  try {
    const text = await fetchText(perTargetURL)
    const parsed = JSON.parse(text)
    if (parsed.target === binInfo.target && parsed.asset) {
      remote = parsed
      asset = parsed.asset
      checksumsText = await fetchText(`${baseUrl}/${asset.name}.sha256`)
    }
  } catch (err) {
    if (err?.status !== 404) throw err
  }
  if (!remote) {
    const [manifestText, sumsText] = await Promise.all([
      fetchText(binInfo.manifestURL),
      fetchText(binInfo.checksumsURL)
    ])
    remote = JSON.parse(manifestText)
    asset = remote.targets?.[binInfo.target]
    checksumsText = sumsText
  }
  const hasLibrary = asset?.library != null || asset?.librarySha256 != null
  if (
    remote.schema !== 1 ||
    remote.repository !== binInfo.repository ||
    remote.tag !== binInfo.release ||
    !/^[a-f0-9]{40}$/.test(remote.commit || '') ||
    !remote.version ||
    !asset ||
    !/^concord-[\w.-]+\.(?:tar\.gz|zip)$/.test(asset.name || '') ||
    ![asset.sha256, asset.binarySha256].every((hash) => /^[a-f0-9]{64}$/.test(hash || '')) ||
    (hasLibrary &&
      (asset.library !== binInfo.expectedLibrary ||
        !/^[a-f0-9]{64}$/.test(asset.librarySha256 || '')))
  ) {
    throw new Error(
      `Invalid concord-manifest.json for "${binInfo.target}" from ${binInfo.repository}`
    )
  }
  const checksumLine = checksumsText
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.endsWith(`  ${asset.name}`))
  if (checksumLine !== `${asset.sha256}  ${asset.name}`) {
    throw new Error(
      `SHA256SUMS mismatch for ${asset.name} in ${binInfo.repository}@${binInfo.release}`
    )
  }
  const buildMeta = {
    schema: 1,
    repository: binInfo.repository,
    release: binInfo.release,
    revision: remote.commit,
    target: binInfo.target,
    version: remote.version,
    core: { file: binInfo.targetFile, sha256: asset.binarySha256 }
  }
  if (hasLibrary) {
    buildMeta.tsnet = { file: asset.library, sha256: asset.librarySha256, pinned: true }
  }
  return {
    targetFile: binInfo.targetFile,
    name: asset.name,
    downloadURL: `${baseUrl}/${asset.name}`,
    sha256: asset.sha256,
    binarySha256: asset.binarySha256,
    library: hasLibrary ? asset.library : null,
    librarySha256: hasLibrary ? asset.librarySha256 : null,
    buildMeta
  }
}

const manifest = loadPins()
const pin = concordPin(manifest)
const geo = geoPins(manifest)

async function resolveSidecar(binInfo) {
  const resolved = binInfo.mode === 'release' ? await resolveRollingReleasePin(binInfo) : binInfo
  const {
    name,
    targetFile,
    downloadURL,
    sha256,
    binarySha256,
    library,
    librarySha256,
    buildMeta = null
  } = resolved
  const sidecarDir = path.join(cwd, 'extra', 'sidecar')
  fs.mkdirSync(sidecarDir, { recursive: true })
  const tempDir = fs.mkdtempSync(path.join(sidecarDir, '.prepare-'))
  const file = path.join(tempDir, name)
  try {
    await downloadFile(downloadURL, file)
    await verifySha256(file, sha256)
    const files = ['LICENSE', 'THIRD_PARTY_NOTICES.md', ...(library ? [library] : []), targetFile]
    execFileSync('tar', ['-xf', file, '-C', tempDir, ...files])
    for (const entry of files) {
      if (!fs.lstatSync(path.join(tempDir, entry)).isFile())
        throw new Error('Invalid archive entry: ' + entry)
    }
    await verifySha256(path.join(tempDir, targetFile), binarySha256)
    if (library) {
      await verifySha256(path.join(tempDir, library), librarySha256)
    }
    if (buildMeta) {
      if (library) {
        const coreBytes = fs.readFileSync(path.join(tempDir, targetFile))
        if (!coreBytes.includes(Buffer.from(librarySha256, 'ascii'))) {
          throw new Error(
            `Downloaded ${targetFile} does not embed the Tailscale library SHA-256 pin`
          )
        }
      }
      fs.writeFileSync(
        path.join(tempDir, 'concord-build.json'),
        JSON.stringify(buildMeta, null, 2) + '\n'
      )
      files.push('concord-build.json')
    }
    if (platform !== 'win32') {
      fs.chmodSync(path.join(tempDir, targetFile), 0o755)
      if (library) {
        fs.chmodSync(path.join(tempDir, library), 0o644)
      }
    }
    // Verify the complete set before replacing a working installation.
    const replaced = []
    try {
      for (const entry of files) {
        const dest = path.join(sidecarDir, entry)
        const backup = path.join(tempDir, entry + '.old')
        if (fs.existsSync(dest)) fs.renameSync(dest, backup)
        replaced.push({ dest, backup })
        fs.renameSync(path.join(tempDir, entry), dest)
      }
      if (!library) {
        for (const legacy of LEGACY_TSNET_LIBRARIES) {
          const stale = path.join(sidecarDir, legacy)
          if (fs.existsSync(stale)) fs.rmSync(stale, { force: true })
        }
      }
      if (!buildMeta) {
        const sourceMeta = path.join(sidecarDir, 'concord-build.json')
        if (fs.existsSync(sourceMeta)) fs.rmSync(sourceMeta, { force: true })
      }
    } catch (error) {
      for (const { dest, backup } of replaced.reverse()) {
        fs.rmSync(dest, { force: true })
        if (fs.existsSync(backup)) fs.renameSync(backup, dest)
      }
      throw error
    }
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true })
  }
}

async function resolveResource(binInfo, attempt = 0) {
  const { file, downloadURLs, sha256 } = binInfo
  const downloadURL = downloadURLs[attempt % downloadURLs.length]

  const resDir = path.join(cwd, 'extra', 'files')
  const targetPath = path.join(resDir, file)

  fs.mkdirSync(resDir, { recursive: true })
  await downloadFile(downloadURL, targetPath, sha256)

  process.stdout.write(`[INFO]: ${file} finished\n`)
}

async function downloadFile(url, target, expectedSha256 = null) {
  const response = await fetch(url, {
    method: 'GET',
    headers: { 'Content-Type': 'application/octet-stream' },
    signal: globalThis.AbortSignal.timeout(120_000)
  })
  if (!response.ok || !response.body) {
    const err = new Error(`Download failed (${response.status}) for "${url}"`)
    err.status = response.status
    err.retryAfterMs = parseRetryAfter(response.headers?.get?.('retry-after'))
    throw err
  }
  const expected = Number(response.headers.get('content-length') || 0)
  const staging = fs.mkdtempSync(path.join(path.dirname(target), '.download-'))
  const file = path.join(staging, path.basename(target))
  try {
    await pipeline(response.body, fs.createWriteStream(file))
    const actual = fs.statSync(file).size
    if (!actual) throw new Error(`Empty download for "${url}"`)
    if (expected > 0 && actual !== expected) {
      throw new Error(`Truncated download for "${url}": expected ${expected} bytes, got ${actual}`)
    }
    if (expectedSha256) await verifySha256(file, expectedSha256)
    fs.renameSync(file, target)
  } finally {
    fs.rmSync(staging, { recursive: true, force: true })
  }

  process.stdout.write(`[INFO]: download finished "${url}"\n`)
}

const tasks = [
  { name: 'concord', func: () => resolveSidecar(pin), retry: 5 },
  ...geo.map((entry) => ({
    name: entry.file,
    func: (attempt) => resolveResource(entry, attempt),
    retry: 5
  }))
]

const concordOnly = process.argv.includes('--concord-only')
const geoOnly = process.argv.includes('--geo-only')
if (concordOnly && geoOnly) {
  throw new Error('Cannot combine --concord-only and --geo-only')
}
if (concordOnly) tasks.length = 1
if (geoOnly) tasks.shift()

let aborted = false

async function runTask() {
  if (aborted) return
  const task = tasks.shift()
  if (!task) return

  for (let i = 0; i < task.retry; i++) {
    if (aborted) return
    try {
      await task.func(i)
      break
    } catch (err) {
      console.error(`[ERROR]: task::${task.name} try ${i} ==`, err.message)
      if (i === task.retry - 1) {
        aborted = true
        tasks.length = 0
        throw err
      }
      const delay = retryDelayMs(i, err)
      if (delay > 0) await sleep(delay)
    }
  }
  return runTask()
}

const results = await Promise.allSettled([runTask(), runTask()])
const failure = results.find((result) => result.status === 'rejected')
if (failure) throw failure.reason
