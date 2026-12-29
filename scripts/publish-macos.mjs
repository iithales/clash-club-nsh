import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createReadStream, existsSync, readFileSync, realpathSync } from 'node:fs'
import { join, resolve } from 'node:path'
import process from 'node:process'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const DEFAULT_WORKFLOW = 'resign-release.yml'

function run(program, args, capture = false) {
  return execFileSync(program, args, {
    cwd: root,
    encoding: 'utf8',
    stdio: capture ? ['ignore', 'pipe', 'inherit'] : 'inherit'
  })
}

async function fileSha256(file) {
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(file)) hash.update(chunk)
  return hash.digest('hex')
}

export function resolveArch(input) {
  if (!input) {
    return process.arch === 'arm64' ? 'aarch64' : process.arch === 'x64' ? 'x86_64' : null
  }
  if (input === 'arm64' || input === 'aarch64') return 'aarch64'
  if (input === 'x64' || input === 'x86_64') return 'x86_64'
  return null
}

export function parseArgs(argv) {
  const opts = {
    tag: null,
    arch: null,
    dir: resolve(root, process.env.NSH_DIST_DIR || 'dist/native'),
    ref: 'mod',
    repo: null,
    wait: true
  }
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    if (arg === '--arch') opts.arch = argv[++i]
    else if (arg === '--dir') opts.dir = resolve(argv[++i])
    else if (arg === '--ref') opts.ref = argv[++i]
    else if (arg === '--repo') opts.repo = argv[++i]
    else if (arg === '--no-wait') opts.wait = false
    else if (arg.startsWith('--')) throw new Error(`Unknown option: ${arg}`)
    else if (!opts.tag) opts.tag = arg
    else throw new Error(`Unexpected argument: ${arg}`)
  }
  return opts
}

function detectTag() {
  const tag = run('git', ['describe', '--tags', '--exact-match'], true).trim()
  if (!/^v\d+\.\d+\.\d+$/.test(tag)) {
    throw new Error(`HEAD tag "${tag}" is not a vX.Y.Z release tag`)
  }
  return tag
}

function detectRepo() {
  const remote = run('git', ['remote', 'get-url', 'origin'], true).trim()
  const match = remote.match(/github\.com[:/]([^/]+\/[^/]+?)(?:\.git)?$/)
  if (!match) throw new Error(`Cannot derive GitHub repository from origin: ${remote}`)
  return match[1]
}

export async function verifyLocalPkg(dir, tag, arch) {
  if (!/^v\d+\.\d+\.\d+$/.test(tag)) {
    throw new Error(`Invalid release tag "${tag}" (expected vX.Y.Z)`)
  }
  const version = tag.slice(1)
  const name = `clash-club-${version}-macos-${arch}.pkg`
  const pkgPath = join(dir, name)
  const sumPath = pkgPath + '.sha256'
  if (!existsSync(pkgPath)) throw new Error(`Missing macOS package: ${pkgPath}`)
  if (!existsSync(sumPath)) throw new Error(`Missing checksum file: ${sumPath}`)
  const expected = readFileSync(sumPath, 'utf8').trimEnd()
  const actual = await fileSha256(pkgPath)
  if (expected !== `${actual}  ${name}`) {
    throw new Error(`SHA-256 mismatch for ${name}: ${sumPath} does not match ${pkgPath}`)
  }
  return { name, pkgPath, sumPath, sha256: actual }
}

function sleep(ms) {
  return new Promise((resolvePromise) => setTimeout(resolvePromise, ms))
}

async function waitForResignRun(repo, sinceIso) {
  const sinceMs = Date.parse(sinceIso)
  let runId = null
  for (let i = 0; i < 15; i++) {
    const raw = run(
      'gh',
      [
        'run',
        'list',
        '--repo',
        repo,
        '--workflow',
        DEFAULT_WORKFLOW,
        '--event',
        'workflow_dispatch',
        '--limit',
        '5',
        '--json',
        'databaseId,createdAt,status'
      ],
      true
    )
    const runs = JSON.parse(raw)
    const matched = runs.find((item) => Date.parse(item.createdAt) >= sinceMs - 5000)
    if (matched) {
      runId = String(matched.databaseId)
      break
    }
    await sleep(2000)
  }
  if (!runId) {
    throw new Error(`Triggered ${DEFAULT_WORKFLOW}, but could not locate the workflow run`)
  }
  process.stdout.write(`Watching ${DEFAULT_WORKFLOW} run #${runId}...\n`)
  run('gh', ['run', 'watch', runId, '--repo', repo, '--exit-status'])
}

async function main() {
  const opts = parseArgs(process.argv.slice(2))
  const tag = opts.tag || detectTag()
  const arch = resolveArch(opts.arch)
  if (!arch) throw new Error(`Unsupported macOS architecture: ${opts.arch || process.arch}`)
  const repo = opts.repo || detectRepo()

  const { name, pkgPath, sumPath } = await verifyLocalPkg(opts.dir, tag, arch)
  process.stdout.write(`Verified ${name} in ${opts.dir}\n`)

  run('gh', ['release', 'view', tag, '--repo', repo], true)
  process.stdout.write(`Uploading ${name} and ${name}.sha256 to ${repo} ${tag}...\n`)
  run('gh', ['release', 'upload', tag, pkgPath, sumPath, '--repo', repo, '--clobber'])

  const startedAt = new Date().toISOString()
  process.stdout.write(`Triggering ${DEFAULT_WORKFLOW} for ${tag} on ${repo}...\n`)
  run('gh', [
    'workflow',
    'run',
    DEFAULT_WORKFLOW,
    '--repo',
    repo,
    '--ref',
    opts.ref,
    '-f',
    `tag=${tag}`
  ])

  if (opts.wait) {
    await waitForResignRun(repo, startedAt)
    process.stdout.write(`Published and signed ${name} in ${repo} ${tag}\n`)
  }
}

if (
  process.argv[1] &&
  realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))
) {
  await main()
}
