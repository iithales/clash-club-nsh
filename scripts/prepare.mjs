import fs from 'fs'
import path from 'path'
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { pipeline } from 'node:stream/promises'

const cwd = process.cwd()
const platform = process.platform

// 目标架构解析优先级：命令行参数 > npm_config_arch 环境变量 > 当前进程架构
const SUPPORTED_ARCHS = ['x64', 'ia32', 'arm64']
function resolveTargetArch() {
  const args = process.argv.slice(2).filter((arg) => arg !== '--native' && arg !== '--concord-only')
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

function loadPins() {
  return JSON.parse(fs.readFileSync(new URL('./native-concord.json', import.meta.url), 'utf8'))
}

function concordPin(manifest) {
  const { sources, targets } = manifest
  const target = `${platform}-${arch}`
  const asset = targets[target]
  if (!asset) throw new Error(`Unsupported Concord target "${target}"`)
  const { name, sha256, binarySha256, library, librarySha256, source } = asset
  const { repository, version, tag = version } = sources[source]
  if (
    !version ||
    !/^concord-[\w.-]+\.(?:tar\.gz|zip)$/.test(name) ||
    !/^(?:libconcord_tsnet\.(?:so|dylib)|concord_tsnet\.dll)$/.test(library) ||
    ![sha256, binarySha256, librarySha256].every((hash) => /^[a-f0-9]{64}$/.test(hash))
  ) {
    throw new Error(`Invalid Concord pin for "${target}" in scripts/native-concord.json`)
  }
  return {
    targetFile: platform === 'win32' ? 'concord.exe' : 'concord',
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
      downloadURL: `https://raw.githubusercontent.com/${geo.repository}/${geo.commit}/${entry.source}`
    }
  })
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

const manifest = loadPins()
const pin = concordPin(manifest)
const geo = geoPins(manifest)

async function resolveSidecar(binInfo) {
  const { name, targetFile, downloadURL, sha256, binarySha256, library, librarySha256 } = binInfo
  const sidecarDir = path.join(cwd, 'extra', 'sidecar')
  fs.mkdirSync(sidecarDir, { recursive: true })
  const tempDir = fs.mkdtempSync(path.join(sidecarDir, '.prepare-'))
  const file = path.join(tempDir, name)
  try {
    await downloadFile(downloadURL, file)
    await verifySha256(file, sha256)
    const files = ['LICENSE', 'THIRD_PARTY_NOTICES.md', library, targetFile]
    execFileSync('tar', ['-xf', file, '-C', tempDir, ...files])
    for (const entry of files) {
      if (!fs.lstatSync(path.join(tempDir, entry)).isFile())
        throw new Error('Invalid archive entry: ' + entry)
    }
    await verifySha256(path.join(tempDir, targetFile), binarySha256)
    await verifySha256(path.join(tempDir, library), librarySha256)
    if (platform !== 'win32') {
      fs.chmodSync(path.join(tempDir, targetFile), 0o755)
      fs.chmodSync(path.join(tempDir, library), 0o644)
    }
    // Verify the complete pair before replacing a working installation.
    const replaced = []
    try {
      for (const entry of files) {
        const dest = path.join(sidecarDir, entry)
        const backup = path.join(tempDir, entry + '.old')
        if (fs.existsSync(dest)) fs.renameSync(dest, backup)
        replaced.push({ dest, backup })
        fs.renameSync(path.join(tempDir, entry), dest)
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

async function resolveResource(binInfo) {
  const { file, downloadURL, sha256 } = binInfo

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
    throw new Error(`Download failed (${response.status}) for "${url}"`)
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
    func: () => resolveResource(entry),
    retry: 5
  }))
]

if (process.argv.includes('--concord-only')) tasks.length = 1

async function runTask() {
  const task = tasks.shift()
  if (!task) return

  for (let i = 0; i < task.retry; i++) {
    try {
      await task.func()
      break
    } catch (err) {
      console.error(`[ERROR]: task::${task.name} try ${i} ==`, err.message)
      if (i === task.retry - 1) {
        tasks.length = 0
        throw err
      }
    }
  }
  return runTask()
}

const results = await Promise.allSettled([runTask(), runTask()])
const failure = results.find((result) => result.status === 'rejected')
if (failure) throw failure.reason
