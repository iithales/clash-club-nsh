import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  appendFileSync,
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync
} from 'node:fs'
import { join, resolve } from 'node:path'
import process from 'node:process'
import { fileURLToPath } from 'node:url'

const DEFAULT_MANIFEST = fileURLToPath(new URL('./native-concord.json', import.meta.url))
const BUILD_MANIFEST = 'concord-build.json'
const NOTICES = ['LICENSE', 'THIRD_PARTY_NOTICES.md']

function sha256Buffer(bytes) {
  return createHash('sha256').update(bytes).digest('hex')
}

function sha256File(file) {
  return sha256Buffer(readFileSync(file))
}

export function loadSourcePin(platform, manifestPath = DEFAULT_MANIFEST) {
  const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'))
  const source = manifest.source
  const asset = manifest.targets?.[platform]
  if (!asset) throw new Error(`Unsupported Concord target "${platform}"`)
  if (
    !source ||
    !/^[\w.-]+\/[\w.-]+$/.test(source.repository || '') ||
    !/^[a-f0-9]{40}$/.test(source.revision || '') ||
    !source.caBundle ||
    !/^[\w.-]+$/.test(source.caBundle.name || '') ||
    !/^https:\/\/\S+$/.test(source.caBundle.url || '') ||
    !/^[a-f0-9]{64}$/.test(source.caBundle.sha256 || '')
  ) {
    throw new Error('Invalid Concord source pin in scripts/native-concord.json')
  }
  const core = platform.startsWith('win32-') ? 'concord.exe' : 'concord'
  return {
    repository: source.repository,
    revision: source.revision,
    caBundle: source.caBundle,
    platform,
    core,
    library: asset.library
  }
}

export function stageConcordBuild({
  platform,
  sourceDir,
  distDir,
  outDir,
  manifestPath = DEFAULT_MANIFEST
}) {
  const pin = loadSourcePin(platform, manifestPath)
  const actualRevision = execFileSync('git', ['-C', sourceDir, 'rev-parse', 'HEAD'], {
    encoding: 'utf8'
  }).trim()
  if (actualRevision !== pin.revision) {
    throw new Error(
      `Concord source revision mismatch: expected ${pin.revision}, got ${actualRevision}`
    )
  }
  const distManifestPath = join(distDir, 'dist.json')
  const dist = JSON.parse(readFileSync(distManifestPath, 'utf8'))
  if (
    dist.schema !== 1 ||
    dist.core?.file !== pin.core ||
    dist.tsnet?.file !== pin.library ||
    dist.tsnet?.pinned !== true ||
    !/^[a-f0-9]{64}$/.test(dist.core?.sha256 || '') ||
    !/^[a-f0-9]{64}$/.test(dist.tsnet?.sha256 || '')
  ) {
    throw new Error(`Invalid Concord dist manifest at ${distManifestPath}`)
  }

  const coreSrc = join(distDir, pin.core)
  const librarySrc = join(distDir, pin.library)
  const coreBytes = readFileSync(coreSrc)
  const libraryBytes = readFileSync(librarySrc)
  const coreSha256 = sha256Buffer(coreBytes)
  const librarySha256 = sha256Buffer(libraryBytes)
  if (coreSha256 !== dist.core.sha256) {
    throw new Error(`SHA-256 mismatch for built ${pin.core}`)
  }
  if (librarySha256 !== dist.tsnet.sha256) {
    throw new Error(`SHA-256 mismatch for built ${pin.library}`)
  }
  if (!coreBytes.includes(Buffer.from(librarySha256, 'ascii'))) {
    throw new Error(`Built ${pin.core} does not embed Tailscale library pin ${librarySha256}`)
  }

  const caPath = join(sourceDir, 'assets', 'ca-certificates.crt')
  if (!existsSync(caPath) || sha256File(caPath) !== pin.caBundle.sha256) {
    throw new Error(`CA bundle mismatch at ${caPath}: expected SHA-256 ${pin.caBundle.sha256}`)
  }

  rmSync(outDir, { recursive: true, force: true })
  mkdirSync(outDir, { recursive: true })
  copyFileSync(coreSrc, join(outDir, pin.core))
  copyFileSync(librarySrc, join(outDir, pin.library))
  for (const notice of NOTICES) {
    copyFileSync(join(sourceDir, notice), join(outDir, notice))
  }
  if (!platform.startsWith('win32-')) {
    chmodSync(join(outDir, pin.core), 0o755)
    chmodSync(join(outDir, pin.library), 0o644)
  }

  const metadata = {
    schema: 1,
    repository: pin.repository,
    revision: pin.revision,
    target: platform,
    version: dist.version,
    caBundleSha256: pin.caBundle.sha256,
    core: { file: pin.core, sha256: coreSha256 },
    tsnet: { file: pin.library, sha256: librarySha256, pinned: true }
  }
  writeFileSync(join(outDir, BUILD_MANIFEST), JSON.stringify(metadata, null, 2) + '\n')
  return verifyConcordBuild({ platform, dir: outDir, manifestPath })
}

export function verifyConcordBuild({ platform, dir, manifestPath = DEFAULT_MANIFEST }) {
  const pin = loadSourcePin(platform, manifestPath)
  const metadataPath = join(dir, BUILD_MANIFEST)
  if (!existsSync(metadataPath)) {
    throw new Error(`Missing source-built Concord metadata at ${metadataPath}`)
  }
  const built = JSON.parse(readFileSync(metadataPath, 'utf8'))
  if (
    built.schema !== 1 ||
    built.repository !== pin.repository ||
    built.revision !== pin.revision ||
    built.target !== platform ||
    built.caBundleSha256 !== pin.caBundle.sha256 ||
    built.core?.file !== pin.core ||
    built.tsnet?.file !== pin.library ||
    built.tsnet?.pinned !== true ||
    !/^[a-f0-9]{64}$/.test(built.core?.sha256 || '') ||
    !/^[a-f0-9]{64}$/.test(built.tsnet?.sha256 || '')
  ) {
    throw new Error(`Invalid or stale Concord build metadata in ${metadataPath}`)
  }

  const corePath = join(dir, pin.core)
  const libraryPath = join(dir, pin.library)
  for (const required of [corePath, libraryPath, ...NOTICES.map((name) => join(dir, name))]) {
    if (!existsSync(required)) throw new Error(`Missing staged Concord file: ${required}`)
  }
  const coreBytes = readFileSync(corePath)
  const libraryBytes = readFileSync(libraryPath)
  if (sha256Buffer(coreBytes) !== built.core.sha256) {
    throw new Error(`SHA-256 mismatch for ${pin.core}`)
  }
  if (sha256Buffer(libraryBytes) !== built.tsnet.sha256) {
    throw new Error(`SHA-256 mismatch for ${pin.library}`)
  }
  if (!coreBytes.includes(Buffer.from(built.tsnet.sha256, 'ascii'))) {
    throw new Error(`Staged ${pin.core} does not embed the Tailscale library SHA-256 pin`)
  }
  return built
}

function parseArgs(argv) {
  const options = {}
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    if (!arg.startsWith('--')) throw new Error(`Unexpected argument: ${arg}`)
    const key = arg.slice(2)
    if (key === 'github-output') {
      options.githubOutput = true
      continue
    }
    const value = argv[++i]
    if (value == null || value.startsWith('--')) throw new Error(`Missing value for --${key}`)
    options[key] = value
  }
  return options
}

function main() {
  const [command, ...rest] = process.argv.slice(2)
  const options = parseArgs(rest)
  const manifestPath = options.manifest ? resolve(options.manifest) : DEFAULT_MANIFEST
  const platform = options.platform || `${process.platform}-${process.arch}`

  if (command === 'info') {
    const pin = loadSourcePin(platform, manifestPath)
    const lines = [
      `repository=${pin.repository}`,
      `repo_slug=${pin.repository.replaceAll('/', '-')}`,
      `revision=${pin.revision}`,
      `ca_name=${pin.caBundle.name}`,
      `ca_url=${pin.caBundle.url}`,
      `ca_sha256=${pin.caBundle.sha256}`,
      `core=${pin.core}`,
      `library=${pin.library}`
    ]
    const output = lines.join('\n') + '\n'
    if (options.githubOutput) {
      if (!process.env.GITHUB_OUTPUT) throw new Error('GITHUB_OUTPUT is not set')
      appendFileSync(process.env.GITHUB_OUTPUT, output)
    } else {
      process.stdout.write(output)
    }
    return
  }

  if (command === 'stage') {
    if (!options.source || !options.dist || !options.out) {
      throw new Error(
        'Usage: concord-source.mjs stage --platform <p> --source <d> --dist <d> --out <d>'
      )
    }
    const built = stageConcordBuild({
      platform,
      sourceDir: resolve(options.source),
      distDir: resolve(options.dist),
      outDir: resolve(options.out),
      manifestPath
    })
    process.stdout.write(
      `Staged ${built.repository}@${built.revision.slice(0, 8)} (${built.target})\n`
    )
    return
  }

  if (command === 'verify') {
    if (!options.dir) {
      throw new Error('Usage: concord-source.mjs verify --platform <p> --dir <d>')
    }
    const built = verifyConcordBuild({
      platform,
      dir: resolve(options.dir),
      manifestPath
    })
    process.stdout.write(
      `Verified ${built.repository}@${built.revision.slice(0, 8)} (${built.target})\n`
    )
    return
  }

  throw new Error('Usage: concord-source.mjs info|stage|verify [options]')
}

if (
  process.argv[1] &&
  realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))
) {
  main()
}
