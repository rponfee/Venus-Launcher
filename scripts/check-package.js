'use strict';
// Revisa lo que realmente entró en el paquete (app.asar de la versión compilada): ningún archivo pesado sin aprobar y
// nada de lo que tiene que quedar afuera. Lo corre el workflow Build después de compilar.
//   node scripts/check-package.js [ruta a app.asar]
// Sin ruta: el de Windows (dist/win-unpacked) o, si no está, el de macOS (dist/mac-universal/Venus Launcher.app).
// Para aprobar un archivo grande, agregalo a APPROVED con el motivo.
// También mira el binario del modo Performance (resources/perf/, al lado de app.asar; lo prepara scripts/stage-perf.js):
// si está, tiene que coincidir con su perf-manifest.json; si falta, avisa, y con VENUS_REQUIRE_PERF=1 falla.
// En macOS no se compara byte a byte: la firma del .app (también la ad hoc) reescribe cada binario después de
// prepararlo. Ahí se pide que sea universal como la app, y la integridad la revisa codesign en el workflow.
const asar = require('@electron/asar');
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

const DIST = path.join(__dirname, '..', 'dist');
const DEFAULTS = [
  path.join(DIST, 'win-unpacked', 'resources', 'app.asar'),
  path.join(DIST, 'mac-universal', 'Venus Launcher.app', 'Contents', 'Resources', 'app.asar'),
];
const ARCHIVE = path.resolve(process.argv[2] || DEFAULTS.find((p) => fs.existsSync(p)) || DEFAULTS[0]);
const MAX_FILE = 2 * 1024 * 1024;
const MAX_TOTAL = 150 * 1024 * 1024;
const APPROVED = new Map([
  ['src/renderer/assets/venus/points-ticket.png', 'Ticket de Venus generado con transparencia; original de 2,05 MiB, sin descarga externa.'],
]);
const FORBIDDEN = [
  [/\.mp4$/i, 'los fondos animados se bajan a demanda (modules/wallpapers.js)'],
  [/^node_modules[\\/]@anthropic-ai[\\/]/, 'el SDK de Anthropic solo lo usan las pruebas de las Edge Functions'],
  [/^node_modules[\\/]@supabase[\\/]/, 'la interfaz usa src/renderer/vendor/supabase.js'],
  [/^supabase[\\/]/, 'el código del servidor no va en el launcher'],
];

const mib = (n) => `${(n / 1024 / 1024).toFixed(1)} MiB`;
const files = [];
for (const entry of asar.listPackage(ARCHIVE, { isPack: false })) {
  const name = entry.replace(/^[\\/]+/, '');
  const stat = asar.statFile(ARCHIVE, name, false);
  if (stat.files || stat.link) continue; // carpetas y enlaces
  files.push({ name, size: Number(stat.size) || 0 });
}
files.sort((a, b) => b.size - a.size);
const total = files.reduce((sum, f) => sum + f.size, 0);

console.log(`${path.basename(ARCHIVE)}: ${files.length} archivos, ${mib(total)}`);
for (const f of files.slice(0, 8)) console.log(`  ${mib(f.size).padStart(9)}  ${f.name}`);

const problems = [];
if (total > MAX_TOTAL) problems.push(`El paquete pesa ${mib(total)} (tope ${mib(MAX_TOTAL)}).`);
for (const f of files) {
  const unixName = f.name.replace(/\\/g, '/');
  if (f.size > MAX_FILE && !APPROVED.has(unixName)) problems.push(`${unixName} pesa ${mib(f.size)} (tope ${mib(MAX_FILE)}): reducilo o aprobalo en scripts/check-package.js.`);
  for (const [re, why] of FORBIDDEN) if (re.test(f.name)) problems.push(`${unixName} no tiene que estar en el paquete: ${why}.`);
}
// Arquitecturas de un binario Mach-O universal (cabecera "fat", en big-endian), o null si no lo es.
function machoArchs(data) {
  if (data.length < 8 || data.readUInt32BE(0) !== 0xcafebabe) return null;
  const names = { 0x01000007: 'x64', 0x0100000c: 'arm64' };
  const archs = [];
  for (let i = 0, n = Math.min(data.readUInt32BE(4), 8); i < n && 12 + i * 20 <= data.length; i++) archs.push(names[data.readUInt32BE(8 + i * 20)] || 'otra');
  return archs;
}

const perfDir = path.join(path.dirname(ARCHIVE), 'perf');
const signedMac = /\.app[\\/]Contents[\\/]Resources$/.test(path.dirname(ARCHIVE));
const perfBin = ['venus-performance.exe', 'venus-performance'].find((name) => fs.existsSync(path.join(perfDir, name)));
if (perfBin) {
  let manifest = null;
  try {
    manifest = JSON.parse(fs.readFileSync(path.join(perfDir, 'perf-manifest.json'), 'utf8'));
  } catch {
    problems.push('perf/perf-manifest.json falta o no se puede leer: sin él no se puede usar el modo Performance desde un AppImage ni desde el portable.');
  }
  const ext = path.extname(perfBin);
  for (const [name, entry] of Object.entries(manifest?.files || {})) {
    const file = path.join(perfDir, name.endsWith(ext) ? name : `${name}${ext}`);
    const data = fs.existsSync(file) ? fs.readFileSync(file) : null;
    if (!data) problems.push(`perf/${path.basename(file)} figura en perf-manifest.json y no está en el paquete.`);
    else if (signedMac) {
      const archs = machoArchs(data);
      if (!archs || !archs.includes('x64') || !archs.includes('arm64')) problems.push(`perf/${path.basename(file)} no es un binario universal (x64 y arm64): ${archs ? archs.join(', ') : 'no es Mach-O universal'}.`);
    } else if (data.length !== entry.size || crypto.createHash('sha1').update(data).digest('hex') !== entry.sha1) problems.push(`perf/${path.basename(file)} no coincide con perf-manifest.json.`);
  }
  if (manifest) console.log(`Modo Performance: ${perfBin} ${manifest.version}`);
} else {
  const text = 'Falta perf/venus-performance: este paquete sale sin el modo Performance.';
  if (process.env.VENUS_REQUIRE_PERF === '1') problems.push(text);
  else console.log(process.env.GITHUB_ACTIONS ? `::warning title=Modo Performance::${text}` : `AVISO: ${text}`);
}

if (problems.length) {
  for (const p of problems.slice(0, 40)) console.error(process.env.GITHUB_ACTIONS ? `::error title=Paquete::${p}` : `MAL: ${p}`);
  process.exit(1);
}
console.log('Paquete en orden.');
