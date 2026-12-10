// After `tauri build`: copies the NSIS setup to dist/Boostora-Setup-<v>.exe and writes
// dist/latest.json in the CodeNext feed format read by src-tauri/src/updater.rs
// ({ version, downloadUrl, sha256, size, notes }).
const fs = require('node:fs')
const path = require('node:path')
const crypto = require('node:crypto')

function readVersions(appDir) {
  const pkg = JSON.parse(fs.readFileSync(path.join(appDir, 'package.json'), 'utf8')).version
  const cargo = /^version\s*=\s*"([^"]+)"/m.exec(fs.readFileSync(path.join(appDir, 'Cargo.toml'), 'utf8'))[1]
  const conf = JSON.parse(fs.readFileSync(path.join(appDir, 'src-tauri', 'tauri.conf.json'), 'utf8')).version
  return { pkg, cargo, conf }
}

function assertSameVersion(v) {
  if (new Set(Object.values(v)).size !== 1) throw new Error(`version mismatch: ${JSON.stringify(v)}`)
  return v.pkg
}

function makeArtifacts({ nsisDir, outDir, version, notes = [] }) {
  const src = fs.readdirSync(nsisDir).find((f) => f.endsWith('-setup.exe') && f.includes(`_${version}_`))
  if (!src) throw new Error(`no NSIS setup for ${version} in ${nsisDir}`)
  const name = `Boostora-Setup-${version}.exe`
  fs.mkdirSync(outDir, { recursive: true })
  const dest = path.join(outDir, name)
  fs.copyFileSync(path.join(nsisDir, src), dest)
  const bytes = fs.readFileSync(dest)
  const sha256 = crypto.createHash('sha256').update(bytes).digest('hex')
  const feed = { version, downloadUrl: name, sha256, size: bytes.length, notes }
  fs.writeFileSync(path.join(outDir, 'latest.json'), JSON.stringify(feed, null, 2))
  return { name, sha256, size: bytes.length }
}

module.exports = { makeArtifacts, readVersions, assertSameVersion }

if (require.main === module) {
  const appDir = path.join(__dirname, '..')
  const version = assertSameVersion(readVersions(appDir))
  const all = JSON.parse(fs.readFileSync(path.join(appDir, 'release-notes.json'), 'utf8'))
  const entry = all[version]
  const notes = Array.isArray(entry) ? entry : (entry && entry.en) || []
  console.log(makeArtifacts({ nsisDir: path.join(appDir, 'target', 'release', 'bundle', 'nsis'), outDir: path.join(appDir, 'dist'), version, notes }))
}
