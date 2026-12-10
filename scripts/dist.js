// Builds the installers: daemon -> CodeNext uninstaller -> patched NSIS template -> tauri build
// -> update artifacts -> CodeNext installer wrapper.
//
// The CodeNext Setup tooling (package-app.js) lives in the CodeNext monorepo
// (apps/codenext-setup, internal). Point BOOSTORA_SETUP_DIR at it, or keep the checkouts
// side by side (../CodeNext/apps/codenext-setup). Without it you can still build and run
// the app (`cargo build --release`, `npx tauri build`); only the CodeNext-branded installer
// needs that tool.
const { execSync } = require('node:child_process')
const fs = require('node:fs')
const path = require('node:path')

const root = path.join(__dirname, '..')
const candidates = [
  process.env.BOOSTORA_SETUP_DIR,
  path.join(root, '..', 'CodeNext', 'apps', 'codenext-setup'),
  path.join(root, '..', 'codenext-setup'),
].filter(Boolean)
const setup = candidates.find((d) => fs.existsSync(path.join(d, 'package-app.js')))
if (!setup) {
  console.error('CodeNext Setup tooling not found. Set BOOSTORA_SETUP_DIR to apps/codenext-setup.')
  process.exit(1)
}

const run = (cmd) => execSync(cmd, { cwd: root, stdio: 'inherit' })
run('cargo build --release -p boostora-daemon')
run(`node "${path.join(setup, 'package-app.js')}" uninstaller`)
run(`node "${path.join(setup, 'scripts', 'patch-tauri-nsis.js')}"`)
run('npx tauri build')
run('node scripts/make-update-artifacts.js')
run(`node "${path.join(setup, 'package-app.js')}" installer`)
