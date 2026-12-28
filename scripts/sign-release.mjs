// Sign and verify Clash Club release manifests with Ed25519.
//
// Usage:
//   Sign:
//     RELEASE_SIGNING_KEY=<b64-seed> node scripts/sign-release.mjs --sign \
//       --tag v4.1.0 --commit <40-hex> --dir dist/native [--pubkey native/release-signing.pub] \
//       <asset1> [asset2 ...]
//
//   Verify:
//     node scripts/sign-release.mjs --verify --pubkey native/release-signing.pub \
//       --dir dist/native [--tag v4.1.0] [--commit <40-hex>]
import { createHash, createPrivateKey, createPublicKey, sign, verify } from 'node:crypto'
import { createReadStream, readFileSync, statSync, writeFileSync } from 'node:fs'
import { basename, join } from 'node:path'
import process from 'node:process'

const ED25519_PKCS8_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex')
const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex')
const DOMAIN_PREFIX = Buffer.from('CLASH-CLUB-RELEASE-V1\u0000', 'utf8')
const MANIFEST_NAME = 'release-manifest.json'
const SIG_NAME = 'release-manifest.json.sig'

function die(message) {
  console.error(message)
  process.exit(1)
}

async function fileSha256(file) {
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(file)) hash.update(chunk)
  return hash.digest('hex')
}

function parseSeed(raw) {
  const text = raw.trim()
  const seed = Buffer.from(text, 'base64')
  if (seed.length !== 32 || seed.toString('base64') !== text) {
    throw new Error('RELEASE_SIGNING_KEY must be 32 raw bytes in standard base64')
  }
  return createPrivateKey({
    key: Buffer.concat([ED25519_PKCS8_PREFIX, seed]),
    format: 'der',
    type: 'pkcs8'
  })
}

function parsePublicKey(raw) {
  const text = raw.trim()
  const bytes = Buffer.from(text, 'base64')
  if (bytes.length !== 32 || bytes.toString('base64') !== text) {
    throw new Error('Public key must be 32 raw bytes in standard base64')
  }
  return {
    b64: text,
    key: createPublicKey({
      key: Buffer.concat([ED25519_SPKI_PREFIX, bytes]),
      format: 'der',
      type: 'spki'
    })
  }
}

function parseArgs(argv) {
  const opts = { mode: null, dir: '.', assets: [] }
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    if (arg === '--sign') opts.mode = 'sign'
    else if (arg === '--verify') opts.mode = 'verify'
    else if (arg === '--tag') opts.tag = argv[++i]
    else if (arg === '--commit') opts.commit = argv[++i]
    else if (arg === '--dir') opts.dir = argv[++i]
    else if (arg === '--pubkey') opts.pubkey = argv[++i]
    else if (arg === '--seed-file') opts.seedFile = argv[++i]
    else if (arg.startsWith('--')) die(`Unknown option: ${arg}`)
    else opts.assets.push(arg)
  }
  return opts
}

async function runSign(opts) {
  if (!opts.tag || !/^v\d+\.\d+\.\d+$/.test(opts.tag)) {
    throw new Error('Expected release tag in vX.Y.Z format')
  }
  if (!opts.commit || !/^[a-f0-9]{40}$/i.test(opts.commit)) {
    throw new Error('Expected 40-character hexadecimal git commit SHA')
  }
  if (!opts.assets.length) throw new Error('Specify at least one release asset to sign')
  const seedRaw = opts.seedFile
    ? readFileSync(opts.seedFile, 'utf8')
    : process.env.RELEASE_SIGNING_KEY
  if (!seedRaw) throw new Error('Missing RELEASE_SIGNING_KEY (or --seed-file)')
  const priv = parseSeed(seedRaw)
  const derivedPub = Buffer.from(
    createPublicKey(priv).export({ format: 'jwk' }).x,
    'base64url'
  ).toString('base64')
  if (opts.pubkey) {
    const expected = parsePublicKey(readFileSync(opts.pubkey, 'utf8')).b64
    if (derivedPub !== expected) {
      throw new Error('RELEASE_SIGNING_KEY does not match pinned public key in ' + opts.pubkey)
    }
  }
  const assets = {}
  for (const name of [...new Set(opts.assets)].sort()) {
    if (basename(name) !== name) throw new Error('Asset must be a filename in --dir: ' + name)
    const full = join(opts.dir, name)
    const size = statSync(full).size
    if (!size) throw new Error('Empty release asset: ' + name)
    const sha256 = await fileSha256(full)
    const sumPath = full + '.sha256'
    const sumText = readFileSync(sumPath, 'utf8').trimEnd()
    if (sumText !== `${sha256}  ${name}`) {
      throw new Error(`Checksum mismatch in ${name}.sha256`)
    }
    assets[name] = { sha256, size }
  }
  const manifest = {
    version: 1,
    tag: opts.tag,
    commit: opts.commit.toLowerCase(),
    assets
  }
  const manifestBytes = Buffer.from(JSON.stringify(manifest, null, 2) + '\n', 'utf8')
  const signature = sign(null, Buffer.concat([DOMAIN_PREFIX, manifestBytes]), priv)
  writeFileSync(join(opts.dir, MANIFEST_NAME), manifestBytes)
  writeFileSync(join(opts.dir, SIG_NAME), signature.toString('base64') + '\n')
  process.stdout.write(`Signed ${MANIFEST_NAME} (${Object.keys(assets).length} assets)\n`)
}

async function runVerify(opts) {
  if (!opts.pubkey) throw new Error('--verify requires --pubkey <path>')
  const { key } = parsePublicKey(readFileSync(opts.pubkey, 'utf8'))
  const manifestBytes = readFileSync(join(opts.dir, MANIFEST_NAME))
  const sigText = readFileSync(join(opts.dir, SIG_NAME), 'utf8').trim()
  const sigBytes = Buffer.from(sigText, 'base64')
  if (sigBytes.length !== 64 || sigBytes.toString('base64') !== sigText) {
    throw new Error('Invalid Ed25519 signature encoding')
  }
  const ok = verify(null, Buffer.concat([DOMAIN_PREFIX, manifestBytes]), key, sigBytes)
  if (!ok) throw new Error('Ed25519 signature verification failed for ' + MANIFEST_NAME)
  const manifest = JSON.parse(manifestBytes.toString('utf8'))
  if (manifest.version !== 1) throw new Error('Unsupported manifest version: ' + manifest.version)
  if (opts.tag && manifest.tag !== opts.tag) {
    throw new Error(`Manifest tag mismatch: expected ${opts.tag}, got ${manifest.tag}`)
  }
  if (opts.commit && manifest.commit !== opts.commit.toLowerCase()) {
    throw new Error(`Manifest commit mismatch: expected ${opts.commit}, got ${manifest.commit}`)
  }
  const entries = Object.entries(manifest.assets || {})
  if (!entries.length) throw new Error('Manifest lists no assets')
  for (const [name, info] of entries) {
    if (basename(name) !== name) throw new Error('Invalid asset name in manifest: ' + name)
    const full = join(opts.dir, name)
    const actualSize = statSync(full).size
    if (actualSize !== info.size) {
      throw new Error(`Size mismatch for ${name}: expected ${info.size}, got ${actualSize}`)
    }
    const actualHash = await fileSha256(full)
    if (actualHash !== info.sha256) {
      throw new Error(`SHA-256 mismatch for ${name}: expected ${info.sha256}, got ${actualHash}`)
    }
  }
  process.stdout.write(
    `Verified ${MANIFEST_NAME} (${entries.length} assets, tag ${manifest.tag})\n`
  )
}

const opts = parseArgs(process.argv.slice(2))
try {
  if (opts.mode === 'sign') await runSign(opts)
  else if (opts.mode === 'verify') await runVerify(opts)
  else die('Specify --sign or --verify')
} catch (error) {
  die(error.message)
}
