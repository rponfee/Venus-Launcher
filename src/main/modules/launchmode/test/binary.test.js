'use strict';
// Binario del modo Performance: dónde se busca, copia estable (AppImage y portable) y lectura de --selfcheck.
// Los binarios son archivos de texto y --selfcheck se simula: acá nunca se ejecuta el programa de verdad.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const binary = require('../binary');
const { tempDir, fakePerfDir } = require('./helpers');

const OK = { errno: null, status: 0, stdout: 'VENUS-PERF OK 0.1.0 protocol=1\n' };

test('parseSelfcheck: una sola línea exacta y código 0', () => {
  assert.deepEqual(binary.parseSelfcheck(OK), { ok: true, version: '0.1.0' });
  assert.deepEqual(binary.parseSelfcheck({ ...OK, stdout: 'VENUS-PERF OK 1.2.3-beta protocol=1\r\n' }), { ok: true, version: '1.2.3-beta' });
  const bad = [
    { ...OK, stdout: '' },
    { ...OK, stdout: 'hola\n' },
    { ...OK, stdout: 'VENUS-PERF OK 0.1.0\n' },
    { ...OK, stdout: 'ruido\nVENUS-PERF OK 0.1.0 protocol=1\n' },
    { ...OK, stdout: 'VENUS-PERF OK 0.1.0 protocol=1 extra\n' },
    { ...OK, status: 3 },
    { ...OK, status: null },
    { errno: 'ETIMEDOUT', status: null, stdout: OK.stdout },
    { errno: 'ENOENT', status: null, stdout: '' },
  ];
  for (const r of bad) assert.deepEqual(binary.parseSelfcheck(r), { ok: false, reason: 'selfcheck' }, JSON.stringify(r));
  assert.deepEqual(binary.parseSelfcheck({ errno: 'EACCES', status: null, stdout: '' }), { ok: false, reason: 'noexec' }, 'carpeta montada sin permiso de ejecución');
  assert.deepEqual(binary.parseSelfcheck({ ...OK, stdout: 'VENUS-PERF OK 9.0.0 protocol=2\n' }), { ok: false, reason: 'protocol' });
});

test('sourceDir y needsStableCopy: instalado, desarrollo, AppImage y portable', () => {
  assert.equal(binary.sourceDir({ isPackaged: true, resourcesPath: '/opt/venus/resources', appPath: '/x' }), path.join('/opt/venus/resources', 'perf'));
  assert.equal(binary.sourceDir({ isPackaged: false, resourcesPath: '/e/resources', appPath: '/proj' }), path.join('/proj', 'native', 'target', 'release'));
  assert.equal(binary.needsStableCopy({ isPackaged: true, env: {}, platform: 'linux' }), false);
  assert.equal(binary.needsStableCopy({ isPackaged: true, env: {}, platform: 'darwin' }), false);
  assert.equal(binary.needsStableCopy({ isPackaged: true, env: { APPIMAGE: '/a.AppImage' }, platform: 'linux' }), true);
  assert.equal(binary.needsStableCopy({ isPackaged: true, env: { PORTABLE_EXECUTABLE_DIR: 'D:\\Venus' }, platform: 'win32' }), true);
  // Windows instalado: el instalador (una actualización al cerrar el launcher) termina todo proceso que corra desde
  // la carpeta de instalación, así que el modo Performance tampoco se ejecuta desde ahí.
  assert.equal(binary.needsStableCopy({ isPackaged: true, env: {}, platform: 'win32' }), true);
  assert.equal(binary.needsStableCopy({ isPackaged: false, env: { APPIMAGE: '/heredada.AppImage' }, platform: 'linux' }), false, 'en desarrollo se ejecuta en el lugar');
  assert.equal(binary.needsStableCopy({ isPackaged: false, env: {}, platform: 'win32' }), false);
});

test('resolveSync en Windows instalado: el binario corre desde <raíz>\\bin, fuera de la carpeta de instalación', (t) => {
  const root = tempDir(t);
  const src = fakePerfDir(path.join(root, 'Programs', 'Venus Launcher', 'resources', 'perf'), { version: '0.2.0', ext: '.exe' });
  const dataDir = path.join(root, 'datos');
  const opts = { isPackaged: true, resourcesPath: path.dirname(src), appPath: root, dataDir, env: {}, platform: 'win32' };
  const checked = [];
  const out = binary.resolveSync(opts, (bin) => {
    checked.push(bin);
    return OK;
  });
  const copy = path.join(dataDir, 'bin', 'venus-performance-0.2.0.exe');
  assert.deepEqual(out, { available: true, path: copy, version: '0.2.0', reason: null });
  assert.deepEqual(checked, [copy], 'lo que se comprueba y se lanza es la copia');
  assert.equal(fs.readFileSync(copy, 'utf8'), 'gui-v1');
  assert.equal(copy.startsWith(path.join(root, 'Programs')), false);
});

test('stableDirs: <raíz>/bin y, solo en Linux, la carpeta de datos del usuario', () => {
  assert.deepEqual(binary.stableDirs({ dataDir: '/d', platform: 'linux', env: {}, home: '/home/u' }), [path.join('/d', 'bin'), path.join('/home/u', '.local', 'share', 'venus-launcher', 'bin')]);
  assert.deepEqual(binary.stableDirs({ dataDir: '/d', platform: 'linux', env: { XDG_DATA_HOME: '/xdg' }, home: '/home/u' })[1], path.join('/xdg', 'venus-launcher', 'bin'));
  assert.deepEqual(binary.stableDirs({ dataDir: 'D:\\VenusData', platform: 'win32', env: {}, home: 'C:\\u' }), [path.join('D:\\VenusData', 'bin')]);
});

test('resolveSync: instalado, se usa en el lugar y la versión sale del manifiesto', (t) => {
  const root = tempDir(t);
  const resources = path.join(root, 'resources');
  fakePerfDir(path.join(resources, 'perf'), { version: '0.3.0' });
  const seen = [];
  const out = binary.resolveSync({ isPackaged: true, resourcesPath: resources, appPath: root, dataDir: path.join(root, 'datos'), env: {}, platform: 'linux' }, (bin) => (seen.push(bin), OK));
  assert.deepEqual(out, { available: true, path: path.join(resources, 'perf', 'venus-performance'), version: '0.3.0', reason: null });
  assert.deepEqual(seen, [path.join(resources, 'perf', 'venus-performance')]);
  assert.equal(fs.existsSync(path.join(root, 'datos')), false, 'sin copia');
});

test('resolveSync: en desarrollo usa native/target/release y, sin manifiesto, la versión de --selfcheck', (t) => {
  const root = tempDir(t);
  fakePerfDir(path.join(root, 'native', 'target', 'release'), { manifest: false, cli: null });
  const out = binary.resolveSync({ isPackaged: false, resourcesPath: '/no', appPath: root, dataDir: path.join(root, 'datos'), env: { APPIMAGE: '/heredada' }, platform: 'linux' }, () => OK);
  assert.deepEqual(out, { available: true, path: path.join(root, 'native', 'target', 'release', 'venus-performance'), version: '0.1.0', reason: null });
});

test('resolveSync: sin binario, o desde un AppImage sin manifiesto, no está disponible (missing)', (t) => {
  const root = tempDir(t);
  const never = () => assert.fail('no hay nada que comprobar');
  const base = { isPackaged: true, resourcesPath: path.join(root, 'resources'), appPath: root, dataDir: path.join(root, 'datos'), platform: 'linux' };
  assert.deepEqual(binary.resolveSync({ ...base, env: {} }, never), { available: false, path: null, version: null, reason: 'missing' });
  fakePerfDir(path.join(root, 'resources', 'perf'), { manifest: false });
  assert.equal(binary.resolveSync({ ...base, env: { APPIMAGE: '/a.AppImage' } }, never).reason, 'missing');
  fs.writeFileSync(path.join(root, 'resources', 'perf', binary.MANIFEST), JSON.stringify({ version: '../../mala', files: {} }));
  assert.equal(binary.resolveSync({ ...base, env: { APPIMAGE: '/a.AppImage' } }, never).reason, 'missing', 'una versión que no sirve de nombre de archivo no se acepta');
});

test('resolveSync: el binario no arranca (selfcheck) o es de otro protocolo', (t) => {
  const root = tempDir(t);
  fakePerfDir(path.join(root, 'resources', 'perf'));
  const opts = { isPackaged: true, resourcesPath: path.join(root, 'resources'), appPath: root, dataDir: path.join(root, 'datos'), env: {}, platform: 'linux' };
  assert.deepEqual(binary.resolveSync(opts, () => ({ errno: null, status: 1, stdout: '' })), { available: false, path: null, version: null, reason: 'selfcheck' });
  assert.equal(binary.resolveSync(opts, () => ({ ...OK, stdout: 'VENUS-PERF OK 2.0.0 protocol=2\n' })).reason, 'protocol');
});

test('resolveSync desde un AppImage: copia a <raíz>/bin con la versión en el nombre, modo 0755 y sin temporales', (t) => {
  const root = tempDir(t);
  const src = fakePerfDir(path.join(root, 'mount', 'resources', 'perf'), { version: '0.2.0' });
  const dataDir = path.join(root, 'datos');
  const opts = { isPackaged: true, resourcesPath: path.dirname(src), appPath: root, dataDir, env: { APPIMAGE: '/a.AppImage' }, platform: 'linux', home: path.join(root, 'home') };
  const seen = [];
  const out = binary.resolveSync(opts, (bin) => (seen.push(bin), OK));
  const gui = path.join(dataDir, 'bin', 'venus-performance-0.2.0');
  assert.deepEqual(out, { available: true, path: gui, version: '0.2.0', reason: null });
  assert.deepEqual(seen, [gui], 'se comprueba la copia, no el binario del montaje');
  assert.deepEqual(fs.readdirSync(path.join(dataDir, 'bin')).sort(), ['venus-0.2.0', 'venus-performance-0.2.0']);
  assert.equal(fs.readFileSync(gui, 'utf8'), 'gui-v1');
  assert.equal(fs.readFileSync(path.join(dataDir, 'bin', 'venus-0.2.0'), 'utf8'), 'cli-v1');
  if (process.platform !== 'win32') assert.equal(fs.statSync(gui).mode & 0o777, 0o755);
  assert.equal(fs.existsSync(path.join(root, 'home')), false, 'la carpeta alternativa no se toca si la primera sirve');
});

test('copia estable: una copia igual al manifiesto no se reescribe; una distinta sí; las versiones viejas se borran', (t) => {
  const root = tempDir(t);
  const src = fakePerfDir(path.join(root, 'perf'), { version: '0.2.0' });
  const destDir = path.join(root, 'bin');
  const manifest = binary.readManifest(src);
  const gui = binary.copyStable({ srcDir: src, destDir, manifest, platform: 'linux' });
  const before = fs.statSync(gui);
  fs.writeFileSync(path.join(destDir, 'venus-performance-0.1.0'), 'viejo');
  fs.writeFileSync(path.join(destDir, 'venus-0.1.0'), 'viejo');
  fs.writeFileSync(path.join(destDir, 'venus-performance-0.2.0.999.tmp'), 'copia a medias');
  fs.writeFileSync(path.join(destDir, 'otro-archivo.txt'), 'ajeno');

  assert.equal(binary.copyStable({ srcDir: src, destDir, manifest, platform: 'linux' }), gui);
  const after = fs.statSync(gui);
  assert.equal(after.ino, before.ino, 'la copia buena queda como estaba');
  assert.deepEqual(fs.readdirSync(destDir).sort(), ['otro-archivo.txt', 'venus-0.2.0', 'venus-performance-0.2.0']);

  fs.writeFileSync(gui, 'dañado');
  binary.copyStable({ srcDir: src, destDir, manifest, platform: 'linux' });
  assert.equal(fs.readFileSync(gui, 'utf8'), 'gui-v1', 'una copia que no coincide con el manifiesto se rehace');
});

test('copia estable en Windows: nombres con .exe y sin la línea de comandos si no viene', (t) => {
  const root = tempDir(t);
  const src = fakePerfDir(path.join(root, 'perf'), { version: '0.2.0', ext: '.exe', cli: null });
  const gui = binary.copyStable({ srcDir: src, destDir: path.join(root, 'bin'), manifest: binary.readManifest(src), platform: 'win32' });
  assert.equal(path.basename(gui), 'venus-performance-0.2.0.exe');
  assert.deepEqual(fs.readdirSync(path.join(root, 'bin')), ['venus-performance-0.2.0.exe']);
});

test('resolveSync en Linux: si la copia de <raíz>/bin no se puede ejecutar, prueba en la carpeta de datos del usuario', (t) => {
  const root = tempDir(t);
  const src = fakePerfDir(path.join(root, 'mount', 'resources', 'perf'), { version: '0.2.0' });
  const dataDir = path.join(root, 'datos');
  const home = path.join(root, 'home');
  const opts = { isPackaged: true, resourcesPath: path.dirname(src), appPath: root, dataDir, env: { APPIMAGE: '/a.AppImage' }, platform: 'linux', home };
  const noexec = { errno: 'EACCES', status: null, stdout: '' };
  const alt = path.join(home, '.local', 'share', 'venus-launcher', 'bin', 'venus-performance-0.2.0');
  const out = binary.resolveSync(opts, (bin) => (bin.startsWith(dataDir) ? noexec : OK));
  assert.deepEqual(out, { available: true, path: alt, version: '0.2.0', reason: null });
  assert.equal(fs.readFileSync(alt, 'utf8'), 'gui-v1');

  assert.deepEqual(binary.resolveSync(opts, () => noexec), { available: false, path: null, version: null, reason: 'noexec' }, 'si tampoco ahí: no disponible');
});

test('resolveSync: si no se puede copiar, no está disponible (copyFailed)', (t) => {
  const root = tempDir(t);
  const src = fakePerfDir(path.join(root, 'mount', 'resources', 'perf'));
  const dataDir = path.join(root, 'datos');
  fs.mkdirSync(dataDir);
  fs.writeFileSync(path.join(dataDir, 'bin'), 'un archivo donde tendría que ir la carpeta');
  const opts = { isPackaged: true, resourcesPath: path.dirname(src), appPath: root, dataDir, env: { PORTABLE_EXECUTABLE_DIR: root }, platform: 'win32' };
  assert.equal(binary.resolveSync({ ...opts, platform: 'win32' }, () => OK).reason, 'missing', 'en Windows el binario se llama .exe: acá no está');
  fakePerfDir(src, { ext: '.exe' });
  assert.deepEqual(binary.resolveSync(opts, () => OK), { available: false, path: null, version: null, reason: 'copyFailed' });
});

test('resolve (sin bloquear): mismo resultado que resolveSync', async (t) => {
  const root = tempDir(t);
  const src = fakePerfDir(path.join(root, 'mount', 'resources', 'perf'), { version: '0.2.0' });
  const dataDir = path.join(root, 'datos');
  const opts = { isPackaged: true, resourcesPath: path.dirname(src), appPath: root, dataDir, env: { APPIMAGE: '/a.AppImage' }, platform: 'linux', home: path.join(root, 'home') };
  const out = await binary.resolve(opts, async () => OK);
  assert.deepEqual(out, { available: true, path: path.join(dataDir, 'bin', 'venus-performance-0.2.0'), version: '0.2.0', reason: null });
  assert.deepEqual(out, binary.resolveSync(opts, () => OK));
});

// Un guion de consola hace de binario: prueba la ejecución real de --selfcheck sin tocar el programa de verdad.
test('selfcheck y selfcheckSync: ejecutan <binario> --selfcheck y devuelven salida, código y error', { skip: process.platform === 'win32' }, async (t) => {
  const root = tempDir(t);
  const script = (name, body) => {
    const file = path.join(root, name);
    fs.writeFileSync(file, `#!/bin/sh\n${body}\n`, { mode: 0o755 });
    return file;
  };
  const good = script('bueno', '[ "$1" = "--selfcheck" ] && echo "VENUS-PERF OK 0.1.0 protocol=1"');
  const failing = script('falla', 'echo "no puedo"; exit 3');
  const plain = path.join(root, 'sin-permiso');
  fs.writeFileSync(plain, '#!/bin/sh\necho hola\n', { mode: 0o644 });

  for (const run of [binary.selfcheckSync, binary.selfcheck]) {
    assert.deepEqual(binary.parseSelfcheck(await run(good, {})), { ok: true, version: '0.1.0' }, run.name);
    const bad = await run(failing, {});
    assert.equal(bad.status, 3, run.name);
    assert.equal(binary.parseSelfcheck(bad).reason, 'selfcheck', run.name);
    assert.equal(binary.parseSelfcheck(await run(plain, {})).reason, 'noexec', run.name);
    assert.equal(binary.parseSelfcheck(await run(path.join(root, 'no-existe'), {})).reason, 'selfcheck', run.name);
  }
});
