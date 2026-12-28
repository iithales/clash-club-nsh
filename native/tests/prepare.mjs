import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import {
  copyFileSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { pathToFileURL } from 'node:url'

const lock = new URL('../../scripts/native-concord.json', import.meta.url)

test('Concord and Geo assets pin every target and file to SHA-256 values', () => {
  const { sources, targets, geo } = JSON.parse(readFileSync(lock, 'utf8'))
  assert.equal(sources.desktop.repository, 'concord-net/concord')
  for (const target of [
    'darwin-arm64',
    'darwin-x64',
    'win32-arm64',
    'win32-x64',
    'linux-x64',
    'linux-arm64'
  ]) {
    assert.equal(targets[target].source, 'desktop')
  }
  for (const asset of Object.values(targets)) {
    assert.ok(sources[asset.source].version)
    assert.match(asset.name, /^concord-/)
    assert.match(asset.name, /\.(tar\.gz|zip)$/)
    assert.notEqual(asset.sha256, asset.binarySha256)
    assert.match(asset.library, /^(libconcord_tsnet\.(dylib|so)|concord_tsnet\.dll)$/)
    assert.match(asset.librarySha256, /^[a-f0-9]{64}$/)
    assert.match(asset.sha256, /^[a-f0-9]{64}$/)
    assert.match(asset.binarySha256, /^[a-f0-9]{64}$/)
  }
  assert.equal(geo.repository, 'MetaCubeX/meta-rules-dat')
  assert.match(geo.commit, /^[a-f0-9]{40}$/)
  for (const file of ['country.mmdb', 'geoip.metadb', 'geosite.dat', 'ASN.mmdb']) {
    assert.ok(geo.files[file]?.source)
    assert.match(geo.files[file].sha256, /^[a-f0-9]{64}$/)
  }
})

test('native setup needs no JS packages and preserves existing assets on failure', async (t) => {
  const cwd = process.cwd()
  const dir = mkdtempSync(join(tmpdir(), 'party-prepare-'))
  const script = join(dir, 'prepare.mjs')
  const args = process.argv
  const prevRetryDelay = process.env.PREPARE_RETRY_DELAY_MS
  t.after(() => {
    if (prevRetryDelay === undefined) delete process.env.PREPARE_RETRY_DELAY_MS
    else process.env.PREPARE_RETRY_DELAY_MS = prevRetryDelay
    process.argv = args
    process.chdir(cwd)
    rmSync(dir, { recursive: true, force: true })
  })
  process.env.PREPARE_RETRY_DELAY_MS = '0'
  copyFileSync(new URL('../../scripts/prepare.mjs', import.meta.url), script)
  process.chdir(dir)
  process.argv = [process.execPath, script, '--native', '--x64']

  const win = process.platform === 'win32'
  const payload = 'fixture'
  const pins = JSON.parse(readFileSync(lock, 'utf8'))
  const asset = pins.targets[process.platform + '-x64']
  const { repository, version, tag = version } = pins.sources[asset.source]
  const downloadURL = `https://github.com/${repository}/releases/download/${tag}/${asset.name}`
  const targetFile = win ? 'concord.exe' : 'concord'
  const cores = [targetFile, asset.library, 'LICENSE', 'THIRD_PARTY_NOTICES.md']
  for (const file of cores) writeFileSync(file, payload)
  execFileSync('tar', [win ? '-acf' : '-czf', asset.name, ...cores])
  let binary = readFileSync(asset.name)
  const payloadHash = createHash('sha256').update(payload).digest('hex')
  asset.sha256 = createHash('sha256').update(binary).digest('hex')
  asset.binarySha256 = payloadHash
  asset.librarySha256 = payloadHash
  for (const entry of Object.values(pins.geo.files)) entry.sha256 = payloadHash
  writeFileSync('native-concord.json', JSON.stringify(pins))
  let fail = false
  let failPrimaryGeo = false
  const seenGeoUrls = []
  t.mock.method(console, 'log', () => {})
  t.mock.method(console, 'error', () => {})
  // Keep this isolated test process offline for all retries, including late callbacks.
  t.mock.method(globalThis, 'fetch', async (url) => {
    assert.doesNotMatch(url, /sub-store|nodejs\.org|mihomo-party-helper/i)
    assert.doesNotMatch(url, /github\.com\/metacubex\/mihomo\/releases\//i)
    assert.doesNotMatch(url, /version\.txt$/)
    if (url === downloadURL) return new Response(binary)
    assert.doesNotMatch(url, /\.(gz|zip)$/)
    if (url.endsWith('/country-lite.mmdb')) {
      seenGeoUrls.push(url)
      if (fail) return new Response(null, { status: 503 })
      if (failPrimaryGeo && url.startsWith('https://raw.githubusercontent.com/')) {
        return new Response(null, { status: 503 })
      }
    }
    return new Response(payload)
  })

  const entry = pathToFileURL(script).href
  await import(entry)
  const files = ['country.mmdb', 'geoip.metadb', 'geosite.dat', 'ASN.mmdb']
  for (const [folder, names] of [
    ['files', files],
    ['sidecar', cores]
  ]) {
    const path = join(dir, 'extra', folder)
    assert.deepEqual(readdirSync(path).sort(), [...names].sort())
    for (const name of names) assert.equal(readFileSync(join(path, name), 'utf8'), payload)
  }
  assert(!readdirSync(dir).includes('node_modules'))

  fail = true
  await assert.rejects(import(entry + '?retry'), /503/)
  assert.equal(readFileSync('extra/files/country.mmdb', 'utf8'), payload)

  fail = false
  failPrimaryGeo = true
  seenGeoUrls.length = 0
  process.env.PREPARE_RETRY_DELAY_MS = '50'
  const fallbackStart = Date.now()
  await import(entry + '?geo-fallback')
  const fallbackElapsed = Date.now() - fallbackStart
  assert.ok(fallbackElapsed >= 25, `expected retry backoff delay, got ${fallbackElapsed}ms`)
  assert.equal(seenGeoUrls.length, 2)
  assert.match(seenGeoUrls[0], /^https:\/\/raw\.githubusercontent\.com\//)
  assert.match(seenGeoUrls[1], /^https:\/\/cdn\.jsdelivr\.net\/gh\//)
  assert.equal(readFileSync('extra/files/country.mmdb', 'utf8'), payload)
  failPrimaryGeo = false
  process.env.PREPARE_RETRY_DELAY_MS = '0'
  asset.librarySha256 = '0'.repeat(64)
  writeFileSync('native-concord.json', JSON.stringify(pins))
  await assert.rejects(import(entry + '?wrong-library'), /SHA-256 mismatch for .*concord_tsnet/)
  assert.equal(readFileSync(join('extra/sidecar', asset.library), 'utf8'), payload)
  asset.librarySha256 = asset.binarySha256
  asset.binarySha256 = '0'.repeat(64)
  writeFileSync('native-concord.json', JSON.stringify(pins))
  await assert.rejects(import(entry + '?wrong-binary'), /SHA-256 mismatch for concord/)
  assert.equal(readFileSync(join('extra/sidecar', targetFile), 'utf8'), payload)

  binary = Buffer.from('corrupt binary')
  await assert.rejects(import(entry + '?corrupt'), /SHA-256 mismatch for concord-/)
  assert.deepEqual(readdirSync('extra/sidecar').sort(), [...cores].sort())
  assert.equal(readFileSync(join('extra/sidecar', targetFile), 'utf8'), payload)

  binary = readFileSync(asset.name)
  asset.binarySha256 = payloadHash
  pins.geo.files['country.mmdb'].sha256 = '0'.repeat(64)
  writeFileSync('native-concord.json', JSON.stringify(pins))
  await assert.rejects(import(entry + '?wrong-geo'), /SHA-256 mismatch for country\.mmdb/)
  assert.equal(readFileSync('extra/files/country.mmdb', 'utf8'), payload)
  pins.geo.files['country.mmdb'].sha256 = payloadHash

  delete asset.sha256
  writeFileSync('native-concord.json', JSON.stringify(pins))
  await assert.rejects(import(entry + '?missing'), /Invalid Concord pin/)
})
