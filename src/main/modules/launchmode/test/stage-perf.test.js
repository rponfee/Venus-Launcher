'use strict';
// scripts/stage-perf.js: qué binario del modo Performance entra al paquete de cada plataforma y su manifiesto.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const beforePack = require('../../../../../scripts/stage-perf');
const { stage, workspaceVersion, afterPack, refreshManifest } = beforePack;
const { tempDir, fakePerfDir, sha1 } = require('./helpers');

function project(t, version = '0.4.0') {
  const root = tempDir(t, 'venus-stage-');
  fs.mkdirSync(path.join(root, 'native'), { recursive: true });
  fs.writeFileSync(path.join(root, 'native', 'Cargo.toml'), `[workspace]\nmembers = ["venus-core"]\n\n[workspace.package]\nversion = "${version}"\nedition = "2021"\n\n[profile.release]\nstrip = true\n`);
  return root;
}

const quiet = { log: () => {} };
const linuxHost = { hostOs: 'linux', hostArch: 'x64' };

test('workspaceVersion: lee [workspace.package] de native/Cargo.toml', (t) => {
  assert.equal(workspaceVersion(project(t, '1.2.3')), '1.2.3');
  assert.equal(workspaceVersion(tempDir(t)), null);
});

test('stage: desde native/target/release (misma plataforma) arma la carpeta con manifiesto y modo 0755', (t) => {
  const root = project(t);
  fakePerfDir(path.join(root, 'native', 'target', 'release'), { manifest: false });
  const out = stage({ root, os: 'linux', arch: 'x64', ...linuxHost, ...quiet });
  const dest = path.join(root, 'dist', 'perf-stage', 'linux-x64');
  assert.deepEqual(out, { staged: true, dest, version: '0.4.0', files: ['venus-performance', 'venus'] });
  assert.deepEqual(fs.readdirSync(dest).sort(), ['perf-manifest.json', 'venus', 'venus-performance']);
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(dest, 'perf-manifest.json'), 'utf8')), {
    version: '0.4.0',
    protocol: 1,
    files: { 'venus-performance': { size: 6, sha1: sha1('gui-v1') }, venus: { size: 6, sha1: sha1('cli-v1') } },
  });
  if (process.platform !== 'win32') assert.equal(fs.statSync(path.join(dest, 'venus-performance')).mode & 0o777, 0o755);
});

test('stage: native/dist/<os>-<arch> gana y su manifiesto se respeta si coincide con los archivos', (t) => {
  const root = project(t);
  fakePerfDir(path.join(root, 'native', 'dist', 'linux-x64'), { version: '0.9.0', gui: 'release-gui', cli: null });
  fakePerfDir(path.join(root, 'native', 'target', 'release'), { manifest: false });
  const out = stage({ root, os: 'linux', arch: 'x64', ...linuxHost, ...quiet });
  assert.equal(out.version, '0.9.0');
  assert.deepEqual(out.files, ['venus-performance']);
  assert.equal(fs.readFileSync(path.join(out.dest, 'venus-performance'), 'utf8'), 'release-gui');
});

test('stage: un manifiesto que no describe los archivos se reemplaza por uno generado', (t) => {
  const root = project(t);
  const src = fakePerfDir(path.join(root, 'native', 'dist', 'win-x64'), { version: '0.9.0', ext: '.exe' });
  fs.writeFileSync(path.join(src, 'venus-performance.exe'), 'recompilado');
  const out = stage({ root, os: 'win', arch: 'x64', ...linuxHost, ...quiet });
  assert.deepEqual(out.files, ['venus-performance.exe', 'venus.exe']);
  const manifest = JSON.parse(fs.readFileSync(path.join(out.dest, 'perf-manifest.json'), 'utf8'));
  assert.equal(manifest.version, '0.4.0');
  assert.deepEqual(manifest.files['venus-performance'], { size: 11, sha1: sha1('recompilado') });
});

test('stage: sin binario para esa plataforma no falla, avisa y no deja la carpeta', (t) => {
  const root = project(t);
  fakePerfDir(path.join(root, 'native', 'target', 'release'), { manifest: false });
  const lines = [];
  const out = stage({ root, os: 'win', arch: 'x64', ...linuxHost, log: (line) => lines.push(line) });
  assert.equal(out.staged, false, 'la compilación de esta máquina no sirve para otra plataforma');
  assert.equal(fs.existsSync(out.dest), false);
  assert.equal(lines.length, 1);
  assert.match(lines[0], /win-x64/);
  assert.equal(stage({ root, os: 'linux', arch: 'arm64', ...linuxHost, ...quiet }).staged, false, 'ni para otra arquitectura');
});

test('stage: borra lo que quedó de una compilación anterior', (t) => {
  const root = project(t);
  const dest = path.join(root, 'dist', 'perf-stage', 'linux-x64');
  fakePerfDir(dest, { gui: 'viejo' });
  assert.equal(stage({ root, os: 'linux', arch: 'x64', ...linuxHost, ...quiet }).staged, false);
  assert.equal(fs.existsSync(dest), false);
});

test('stage en macOS: solo el binario universal, el mismo para las dos mitades del paquete', (t) => {
  const root = project(t);
  fakePerfDir(path.join(root, 'native', 'target', 'release'), { manifest: false });
  const mac = { hostOs: 'mac', hostArch: 'arm64' };
  assert.equal(stage({ root, os: 'mac', arch: 'arm64', ...mac, ...quiet }).staged, false, 'un binario de una sola arquitectura no entra');
  fakePerfDir(path.join(root, 'native', 'dist', 'mac-universal'), { version: '0.5.0', gui: 'universal' });
  const x64 = stage({ root, os: 'mac', arch: 'x64', ...mac, ...quiet });
  const arm64 = stage({ root, os: 'mac', arch: 'arm64', ...mac, ...quiet });
  assert.equal(x64.staged && arm64.staged, true);
  for (const name of ['venus-performance', 'venus', 'perf-manifest.json']) {
    assert.equal(fs.readFileSync(path.join(x64.dest, name), 'utf8'), fs.readFileSync(path.join(arm64.dest, name), 'utf8'), name);
  }
});

test('stage: sin versión en Cargo.toml y sin manifiesto, el paquete sale sin el binario', (t) => {
  const root = tempDir(t, 'venus-stage-');
  fakePerfDir(path.join(root, 'native', 'target', 'release'), { manifest: false });
  const out = stage({ root, os: 'linux', arch: 'x64', ...linuxHost, ...quiet });
  assert.equal(out.staged, false);
  assert.equal(fs.existsSync(out.dest), false);
});

test('gancho beforePack: es la exportación del módulo y traduce plataforma y arquitectura de electron-builder', async () => {
  assert.equal(typeof beforePack, 'function');
  await beforePack({ electronPlatformName: 'plataforma-desconocida', arch: 1 }); // no hace nada ni falla
  await beforePack({ electronPlatformName: 'linux', arch: 99 });
});

test('gancho afterPack: si la firma cambió los .exe, el manifiesto pasa a describir lo que quedó en el paquete', async (t) => {
  const out = tempDir(t, 'venus-afterpack-');
  const perf = fakePerfDir(path.join(out, 'resources', 'perf'), { ext: '.exe' });
  fs.writeFileSync(path.join(perf, 'venus-performance.exe'), 'gui-v1 + firma');
  await afterPack({ electronPlatformName: 'win32', appOutDir: out });
  const manifest = JSON.parse(fs.readFileSync(path.join(perf, 'perf-manifest.json'), 'utf8'));
  assert.deepEqual(manifest.files['venus-performance'], { size: 14, sha1: sha1('gui-v1 + firma') });
  assert.deepEqual(manifest.files.venus, { size: 6, sha1: sha1('cli-v1') });
  assert.equal(manifest.version, '0.1.0');
  assert.equal(refreshManifest(perf, 'win'), false); // ya coincide: no se reescribe
});

test('gancho afterPack: no toca macOS (la firma viene después) ni un paquete sin modo Performance', async (t) => {
  const out = tempDir(t, 'venus-afterpack-');
  const perf = fakePerfDir(path.join(out, 'resources', 'perf'));
  const before = fs.readFileSync(path.join(perf, 'perf-manifest.json'), 'utf8');
  fs.writeFileSync(path.join(perf, 'venus'), 'cli-v1 + firma');
  await afterPack({ electronPlatformName: 'darwin', appOutDir: out });
  assert.equal(fs.readFileSync(path.join(perf, 'perf-manifest.json'), 'utf8'), before);
  await afterPack({ electronPlatformName: 'linux', appOutDir: tempDir(t, 'venus-afterpack-') }); // sin carpeta perf: no falla
});
