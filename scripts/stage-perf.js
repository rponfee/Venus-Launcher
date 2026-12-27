'use strict';
// Prepara el binario del modo Performance (Rust) para el paquete. electron-builder lo llama antes de empaquetar
// cada plataforma (build.beforePack en package.json) y deja lo que encuentre en dist/perf-stage/<os>-<arch>/, que
// build.extraResources copia a resources/perf/ (native/docs/protocolo-modos.md §5.1):
//   venus-performance[.exe], venus[.exe] (si está) y perf-manifest.json { version, protocol, files: { nombre: { size, sha1 } } }
// De dónde sale, en este orden:
//   1. native/dist/<os>-<arch>/   lo que deja la compilación de release del lado Rust, tal cual
//   2. native/target/release/     solo si se empaqueta para la misma plataforma y arquitectura de esta máquina
// macOS: solo native/dist/mac-universal/ (el mismo binario universal en las dos mitades del paquete universal;
// binarios de una sola arquitectura harían fallar la fusión).
// Después de copiar (build.afterPack) el manifiesto se vuelve a calcular sobre lo que quedó en el paquete: en Windows
// electron-builder firma los .exe de extraResources al copiarlos y, con certificado, cambian de tamaño y de hash.
// En macOS no se toca: la firma del .app viene después, reescribe los binarios y sella también el manifiesto.
// Si no hay binario para esa plataforma no falla: avisa, deja la carpeta sin crear y el paquete sale sin el modo
// Performance (en Ajustes no aparece). A mano: node scripts/stage-perf.js [--os=linux|win|mac] [--arch=x64|arm64]
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const ROOT = path.join(__dirname, '..');
const GUI = 'venus-performance';
const CLI = 'venus';
const MANIFEST = 'perf-manifest.json';
const PROTOCOL = 1;
const OS_NAMES = { linux: 'linux', win32: 'win', darwin: 'mac', mas: 'mac' };
const ARCH_NAMES = ['ia32', 'x64', 'armv7l', 'arm64', 'universal']; // enum Arch de electron-builder

const exeName = (base, os) => (os === 'win' ? `${base}.exe` : base);

function isFile(p) {
  try {
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
}

function describe(file) {
  const data = fs.readFileSync(file);
  return { size: data.length, sha1: crypto.createHash('sha1').update(data).digest('hex') };
}

// Versión del espacio de trabajo de Rust ([workspace.package] de native/Cargo.toml).
function workspaceVersion(root) {
  try {
    const toml = fs.readFileSync(path.join(root, 'native', 'Cargo.toml'), 'utf8');
    const section = /\[workspace\.package\]([^[]*)/.exec(toml)?.[1] || '';
    return /^\s*version\s*=\s*"([^"]+)"/m.exec(section)?.[1] || null;
  } catch {
    return null;
  }
}

function sourceDirs({ root, os, arch, hostOs, hostArch }) {
  const dist = path.join(root, 'native', 'dist');
  if (os === 'mac') return [path.join(dist, 'mac-universal')];
  const dirs = [path.join(dist, `${os}-${arch}`)];
  if (os === hostOs && arch === hostArch) dirs.push(path.join(root, 'native', 'target', 'release'));
  return dirs;
}

// El manifiesto que vino con los binarios vale si describe exactamente lo que se copió; si no, se arma uno.
function manifestFor({ srcDir, files, root }) {
  try {
    const m = JSON.parse(fs.readFileSync(path.join(srcDir, MANIFEST), 'utf8'));
    const same = Object.entries(files).every(([name, f]) => m.files?.[name]?.size === f.size && m.files?.[name]?.sha1 === f.sha1);
    if (typeof m.version === 'string' && same && Object.keys(m.files).length === Object.keys(files).length) return m;
  } catch {
    /* sin manifiesto: se genera */
  }
  const version = workspaceVersion(root);
  return version ? { version, protocol: PROTOCOL, files } : null;
}

function stage({ root = ROOT, os, arch, hostOs = OS_NAMES[process.platform], hostArch = process.arch, log = console.log } = {}) {
  const dest = path.join(root, 'dist', 'perf-stage', `${os}-${arch}`);
  fs.rmSync(dest, { recursive: true, force: true }); // nunca queda un binario viejo de otra compilación
  const srcDir = sourceDirs({ root, os, arch, hostOs, hostArch }).find((dir) => isFile(path.join(dir, exeName(GUI, os))));
  if (!srcDir) {
    const text = `Modo Performance: no hay binario para ${os}-${arch}. Este paquete sale sin el modo Performance.`;
    log(process.env.GITHUB_ACTIONS ? `::warning title=Modo Performance::${text}` : text);
    return { staged: false, dest };
  }
  const present = [GUI, CLI].filter((base) => isFile(path.join(srcDir, exeName(base, os))));
  const files = Object.fromEntries(present.map((base) => [base, describe(path.join(srcDir, exeName(base, os)))]));
  const manifest = manifestFor({ srcDir, files, root });
  if (!manifest) {
    log(`Modo Performance: no se pudo leer la versión de native/Cargo.toml. Este paquete sale sin el modo Performance.`);
    return { staged: false, dest };
  }
  fs.mkdirSync(dest, { recursive: true });
  for (const base of present) {
    const out = path.join(dest, exeName(base, os));
    fs.copyFileSync(path.join(srcDir, exeName(base, os)), out);
    fs.chmodSync(out, 0o755);
  }
  fs.writeFileSync(path.join(dest, MANIFEST), `${JSON.stringify(manifest, null, 2)}\n`);
  log(`Modo Performance ${manifest.version} (${os}-${arch}): ${present.map((b) => exeName(b, os)).join(', ')} desde ${path.relative(root, srcDir)}`);
  return { staged: true, dest, version: manifest.version, files: present.map((b) => exeName(b, os)) };
}

// Gancho beforePack de electron-builder: { electronPlatformName, arch (enum numérico), ... }.
async function beforePack(context) {
  const os = OS_NAMES[context.electronPlatformName];
  const arch = ARCH_NAMES[context.arch];
  if (os && arch) stage({ os, arch });
}

// Vuelve a escribir size y sha1 de perf-manifest.json con los archivos que hay en `dir`. true si cambió algo.
function refreshManifest(dir, os) {
  let manifest;
  try {
    manifest = JSON.parse(fs.readFileSync(path.join(dir, MANIFEST), 'utf8'));
  } catch {
    return false; // paquete sin modo Performance
  }
  const files = {};
  for (const name of Object.keys(manifest.files || {})) {
    const file = path.join(dir, name.endsWith('.exe') ? name : exeName(name, os));
    files[name] = isFile(file) ? describe(file) : manifest.files[name];
  }
  if (JSON.stringify(files) === JSON.stringify(manifest.files)) return false;
  fs.writeFileSync(path.join(dir, MANIFEST), `${JSON.stringify({ ...manifest, files }, null, 2)}\n`);
  return true;
}

// Gancho afterPack de electron-builder: { electronPlatformName, appOutDir, ... }.
async function afterPack(context) {
  const os = OS_NAMES[context.electronPlatformName];
  if (!os || os === 'mac' || !context.appOutDir) return;
  if (refreshManifest(path.join(context.appOutDir, 'resources', 'perf'), os)) console.log('Modo Performance: manifiesto actualizado con los binarios firmados.');
}

module.exports = beforePack;
module.exports.afterPack = afterPack;
module.exports.refreshManifest = refreshManifest;
module.exports.stage = stage;
module.exports.workspaceVersion = workspaceVersion;

if (require.main === module) {
  const arg = (name) => process.argv.find((a) => a.startsWith(`--${name}=`))?.split('=')[1];
  stage({ os: arg('os') || OS_NAMES[process.platform], arch: arg('arch') || process.arch });
}
