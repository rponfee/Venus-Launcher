'use strict';
// Traspaso al modo Performance: ejecutable de Calidad que se anota, línea de comandos, entorno y lanzamiento.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { EventEmitter } = require('events');
const { qualityTarget, qualityCapabilities, performanceArgs, cleanEnv, spawnPerformance } = require('../handover');

test('qualityTarget: AppImage, portable de Windows, instalado y desarrollo', () => {
  const execPath = '/tmp/.mount_Venus123/venus-launcher';
  assert.deepEqual(qualityTarget({ env: { APPIMAGE: '/home/u/Apps/Venus.AppImage' }, execPath, defaultApp: false }), { exec: '/home/u/Apps/Venus.AppImage', args: [] });
  assert.deepEqual(
    qualityTarget({ env: { PORTABLE_EXECUTABLE_FILE: 'D:\\Venus\\VenusLauncher-Portable.exe' }, execPath: 'C:\\Temp\\x\\Venus Launcher.exe', defaultApp: false }),
    { exec: 'D:\\Venus\\VenusLauncher-Portable.exe', args: [] },
  );
  assert.deepEqual(qualityTarget({ env: {}, execPath: '/opt/Venus Launcher/venus-launcher', defaultApp: false }), { exec: '/opt/Venus Launcher/venus-launcher', args: [] });
  assert.deepEqual(
    qualityTarget({ env: { APPIMAGE: '/heredada.AppImage' }, execPath: '/proj/node_modules/electron/dist/electron', defaultApp: true, appPath: '/proj' }),
    { exec: '/proj/node_modules/electron/dist/electron', args: [path.resolve('/proj')] },
    'en desarrollo manda el binario de Electron más la carpeta del proyecto',
  );
});

test('qualityCapabilities: el portable de Windows no declara el ayudante de cuentas', () => {
  assert.deepEqual(qualityCapabilities({ env: {} }), ['authHelper', 'handover']);
  assert.deepEqual(qualityCapabilities({ env: { APPIMAGE: '/x.AppImage' } }), ['authHelper', 'handover']);
  assert.deepEqual(qualityCapabilities({ env: { PORTABLE_EXECUTABLE_FILE: 'D:\\p.exe' } }), ['handover']);
});

test('performanceArgs: forma --clave=valor, un argumento por elemento y en el orden del protocolo', () => {
  assert.deepEqual(performanceArgs({ dataDir: '/datos/venus', quality: { exec: '/opt/Venus Launcher/venus-launcher', args: [] }, waitPid: 812, lang: 'es' }), [
    `--data-dir=${path.resolve('/datos/venus')}`,
    '--quality-exec=/opt/Venus Launcher/venus-launcher',
    '--wait-pid=812',
    '--lang=es',
  ]);
  assert.deepEqual(performanceArgs({ dataDir: '/d', quality: { exec: '/e/electron', args: ['/mi proyecto', '--x'] }, waitPid: 1, lang: 'en' }).slice(1, 4), [
    '--quality-exec=/e/electron',
    '--quality-arg=/mi proyecto',
    '--quality-arg=--x',
  ]);
});

test('cleanEnv: desde un AppImage saca los restos del montaje y conserva APPIMAGE', () => {
  const env = {
    APPIMAGE: '/home/u/Apps/Venus.AppImage',
    APPDIR: '/tmp/.mount_VenusAb12/',
    OWD: '/home/u',
    ARGV0: './Venus.AppImage',
    PATH: '/tmp/.mount_VenusAb12/usr/bin:/usr/local/bin:/usr/bin',
    LD_LIBRARY_PATH: '/tmp/.mount_VenusAb12/usr/lib:/tmp/.mount_VenusAb12',
    XDG_DATA_DIRS: '/tmp/.mount_VenusAb12/usr/share:/usr/share',
    GSETTINGS_SCHEMA_DIR: '/tmp/.mount_VenusAb12/usr/share/glib-2.0/schemas',
    HOME: '/home/u',
    NOTA: 'ver /tmp/.mount_VenusAb12x/otro',
  };
  assert.deepEqual(cleanEnv(env), {
    APPIMAGE: '/home/u/Apps/Venus.AppImage',
    PATH: '/usr/local/bin:/usr/bin',
    XDG_DATA_DIRS: '/usr/share',
    HOME: '/home/u',
    NOTA: 'ver /tmp/.mount_VenusAb12x/otro',
  });
  assert.equal(env.APPDIR, '/tmp/.mount_VenusAb12/', 'no toca el entorno original');
});

test('cleanEnv: fuera de un AppImage devuelve una copia sin cambios', () => {
  const env = { PATH: '/usr/bin', APPDIR: '/algo', OWD: '/x' };
  const out = cleanEnv(env);
  assert.deepEqual(out, env);
  assert.notEqual(out, env);
});

function fakeSpawn(pid) {
  const calls = [];
  const spawn = (bin, args, options) => {
    const child = new EventEmitter();
    child.pid = pid;
    child.unref = () => (child.unrefed = true);
    calls.push({ bin, args, options, child });
    return child;
  };
  return { spawn, calls };
}

test('spawnPerformance: desacoplado, sin entrada ni salida, y se resuelve con el evento spawn', async () => {
  const { spawn, calls } = fakeSpawn(555);
  const { child, started } = spawnPerformance('/datos/bin/venus-performance-0.1.0', ['--lang=es'], { env: { A: '1' }, cwd: '/datos', spawn });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].bin, '/datos/bin/venus-performance-0.1.0');
  assert.deepEqual(calls[0].args, ['--lang=es']);
  assert.deepEqual(calls[0].options, { detached: true, stdio: 'ignore', env: { A: '1' }, cwd: '/datos' });
  assert.equal(child.unrefed, true);
  child.emit('spawn');
  await started;
});

test('spawnPerformance: el evento error rechaza (no arrancó)', async () => {
  const { spawn } = fakeSpawn(undefined);
  const { child, started } = spawnPerformance('/no/existe', [], { env: {}, spawn });
  child.emit('error', Object.assign(new Error('spawn ENOENT'), { code: 'ENOENT' }));
  await assert.rejects(started, { code: 'ENOENT' });
});
