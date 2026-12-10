const test = require('node:test')
const assert = require('node:assert')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const crypto = require('node:crypto')
const { makeArtifacts, assertSameVersion, readVersions } = require('./make-update-artifacts')

test('versions of package, Cargo and tauri.conf agree', () => {
  assert.ok(assertSameVersion(readVersions(path.join(__dirname, '..'))))
})

test('copies the setup and writes a feed with the real SHA-256', () => {
  const d = fs.mkdtempSync(path.join(os.tmpdir(), 'cp-art-'))
  const nsis = path.join(d, 'nsis'); fs.mkdirSync(nsis)
  fs.writeFileSync(path.join(nsis, 'Boostora_9.9.9_x64-setup.exe'), 'MZ-fake')
  const out = makeArtifacts({ nsisDir: nsis, outDir: path.join(d, 'dist'), version: '9.9.9', notes: ['x'] })
  const feed = JSON.parse(fs.readFileSync(path.join(d, 'dist', 'latest.json'), 'utf8'))
  assert.strictEqual(feed.sha256, crypto.createHash('sha256').update('MZ-fake').digest('hex'))
  assert.strictEqual(feed.downloadUrl, 'Boostora-Setup-9.9.9.exe')
  assert.strictEqual(out.size, 7)
  assert.throws(() => makeArtifacts({ nsisDir: nsis, outDir: d, version: '1.0.0' }), /no NSIS setup/)
})
