'use strict';
// boot.start() de punta a punta en otro proceso de Node, con un `app` de mentira y un guion de consola que hace de
// binario del modo Performance (responde --selfcheck y anota sus argumentos): nunca se ejecuta el programa real.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { spawnSync } = require('child_process');
const { tempDir, writeState, readState } = require('./helpers');

const BOOT = path.join(__dirname, '..', 'boot.js');

function project(t) {
  const root = tempDir(t);
  const appPath = path.join(root, 'app');
  const dataDir = path.join(root, 'datos');
  const argsFile = path.join(root, 'argumentos.txt');
  const release = path.join(appPath, 'native', 'target', 'release');
  fs.mkdirSync(release, { recursive: true });
  fs.mkdirSync(path.join(dataDir, 'data'), { recursive: true });
  fs.writeFileSync(
    path.join(release, 'venus-performance'),
    `#!/bin/sh\nif [ "$1" = "--selfcheck" ]; then echo "VENUS-PERF OK 0.1.0 protocol=1"; exit 0; fi\nprintf '%s\\n' "$@" > "${argsFile}"\n`,
    { mode: 0o755 },
  );
  return { appPath, dataDir, argsFile, bin: path.join(release, 'venus-performance') };
}

function start({ appPath, dataDir }, argv = []) {
  const script = `
    const boot = require(${JSON.stringify(BOOT)});
    const app = { getAppPath: () => ${JSON.stringify(appPath)}, isPackaged: false, whenReady: () => new Promise(() => {}), exit: (code) => { console.log('exit ' + code); process.exit(code); } };
    const mode = boot.start({ app, safeStorage: {}, resolveDataDir: () => ${JSON.stringify(dataDir)} });
    console.log('mode ' + mode);
    if (mode === 'normal') console.log('notice ' + boot.result().notice);
  `;
  const env = { ...process.env };
  for (const key of ['APPIMAGE', 'APPDIR', 'PORTABLE_EXECUTABLE_FILE', 'PORTABLE_EXECUTABLE_DIR']) delete env[key];
  return spawnSync(process.execPath, ['-e', script, '--', ...argv], { encoding: 'utf8', timeout: 20000, env });
}

async function waitForFile(file) {
  for (let i = 0; i < 100 && !fs.existsSync(file); i++) await new Promise((resolve) => setTimeout(resolve, 50));
  return fs.readFileSync(file, 'utf8');
}

test('modo preferido Performance: comprueba el binario, lo lanza con los argumentos del protocolo y sale con 0', { skip: process.platform === 'win32' }, async (t) => {
  const p = project(t);
  writeState(p.dataDir, { protocol: 1, preferred: 'performance', performance: { pid: null }, handover: null });
  fs.writeFileSync(path.join(p.dataDir, 'data', 'settings.json'), JSON.stringify({ language: 'en' }));
  const r = start(p);
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(r.stdout.trim().split('\n'), ['mode handover', 'exit 0']);
  const args = (await waitForFile(p.argsFile)).trim().split('\n');
  assert.equal(args.length, 4);
  assert.equal(args[0], `--data-dir=${p.dataDir}`);
  assert.equal(args[1], `--quality-exec=${process.execPath}`);
  assert.match(args[2], /^--wait-pid=\d+$/);
  assert.equal(args[3], '--lang=en');
  const st = readState(p.dataDir);
  assert.equal(st.preferred, 'performance');
  assert.equal(st.handover.to, 'performance');
  assert.equal(`--wait-pid=${st.handover.fromPid}`, args[2], 'espera al proceso que hizo el traspaso');
  assert.deepEqual(st.performance, { pid: null, exec: p.bin, version: '0.1.0' });
});

test('--quality: arranque normal, queda Calidad como preferido y no se lanza nada', { skip: process.platform === 'win32' }, async (t) => {
  const p = project(t);
  writeState(p.dataDir, { protocol: 1, preferred: 'performance' });
  const r = start(p, ['--quality']);
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(r.stdout.trim().split('\n'), ['mode normal', 'notice null']);
  const st = readState(p.dataDir);
  assert.equal(st.preferred, 'quality');
  assert.ok(Number.isInteger(st.quality.pid) && st.quality.pid > 0 && st.quality.startedAt > 0, 'queda anotado como abierto antes de cargar nada más');
  assert.deepEqual(Object.keys(st).sort(), ['preferred', 'protocol', 'quality']);
  await new Promise((resolve) => setTimeout(resolve, 200));
  assert.equal(fs.existsSync(p.argsFile), false);
});

test('binario que no responde --selfcheck: se sigue en Calidad', { skip: process.platform === 'win32' }, (t) => {
  const p = project(t);
  fs.writeFileSync(p.bin, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  writeState(p.dataDir, { protocol: 1, preferred: 'performance' });
  const r = start(p);
  assert.deepEqual(r.stdout.trim().split('\n'), ['mode normal', 'notice null']);
  const st = readState(p.dataDir);
  assert.equal(st.preferred, 'performance');
  assert.equal(st.handover, undefined, 'sin anotar ningún traspaso');
});

test('traspaso sin confirmar de un arranque anterior: avisa y vuelve a Calidad', { skip: process.platform === 'win32' }, (t) => {
  const p = project(t);
  writeState(p.dataDir, { protocol: 1, preferred: 'performance', performance: { pid: null, startedAt: 2000 }, handover: { to: 'performance', at: 1000, fromPid: 2147483646 } });
  const r = start(p);
  assert.deepEqual(r.stdout.trim().split('\n'), ['mode normal', 'notice handoverFailed']);
  const st = readState(p.dataDir);
  assert.equal(st.preferred, 'quality');
  assert.equal(st.handover, null);
});
