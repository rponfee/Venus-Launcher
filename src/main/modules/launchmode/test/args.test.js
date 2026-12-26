'use strict';
// Argumentos del cambio de modo: --venus-auth, --quality, --wait-pid, --perf-failed y los que abren siempre Calidad.
const test = require('node:test');
const assert = require('node:assert/strict');
const { parseArgs, relaunchArgs } = require('../args');

test('parseArgs: sin argumentos del cambio de modo todo queda apagado', () => {
  const none = { auth: false, authId: null, quality: false, perfFailed: false, waitPid: null, direct: false };
  assert.deepEqual(parseArgs(['/opt/venus/venus-launcher']), none);
  assert.deepEqual(parseArgs(['electron', '.', '--dev']), none);
  assert.deepEqual(parseArgs([]), none);
  assert.deepEqual(parseArgs(null), none);
  assert.deepEqual(parseArgs([42, null, undefined]), none);
});

test('parseArgs: --venus-auth con y sin id de cuenta', () => {
  assert.deepEqual(pick(parseArgs(['venus', '--venus-auth']), 'auth', 'authId'), { auth: true, authId: null });
  assert.deepEqual(pick(parseArgs(['venus', '--venus-auth=msa-0123abcd']), 'auth', 'authId'), { auth: true, authId: 'msa-0123abcd' });
  assert.deepEqual(pick(parseArgs(['venus', '--venus-auth=']), 'auth', 'authId'), { auth: true, authId: null });
  assert.equal(parseArgs(['electron', '/app', '--venus-auth=offline-ff']).authId, 'offline-ff', 'también detrás de la carpeta del proyecto');
  assert.equal(parseArgs(['venus', '--venus-authx']).auth, false, 'otro argumento parecido no cuenta');
});

test('parseArgs: --quality, --perf-failed y --wait-pid=<pid>', () => {
  const a = parseArgs(['venus', '--quality', '--perf-failed', '--wait-pid=4321']);
  assert.equal(a.quality, true);
  assert.equal(a.perfFailed, true);
  assert.equal(a.waitPid, 4321);
  for (const bad of ['--wait-pid=', '--wait-pid=abc', '--wait-pid=-3', '--wait-pid=0', '--wait-pid=1.5', '--wait-pid']) {
    assert.equal(parseArgs(['venus', bad]).waitPid, null, bad);
  }
});

test('parseArgs: un link venus:// o un acceso --play-instance abren siempre el modo Calidad', () => {
  assert.equal(parseArgs(['venus', 'venus://modpack/abc']).direct, true);
  assert.equal(parseArgs(['venus', 'VENUS://server/play.example.org']).direct, true);
  assert.equal(parseArgs(['venus', '--play-instance=fabric-1.21']).direct, true);
  assert.equal(parseArgs(['venus', '--play-instance', 'fabric-1.21']).direct, true);
  assert.equal(parseArgs(['venus', 'https://venuslauncher.fun/']).direct, false);
});

function pick(obj, ...keys) {
  return Object.fromEntries(keys.map((k) => [k, obj[k]]));
}

test('relaunchArgs: al reiniciar el launcher no viajan los argumentos del traspaso entre modos', () => {
  assert.deepEqual(relaunchArgs(['/opt/venus/venus-launcher', '--quality', '--wait-pid=4321', '--perf-failed']), ['--quality']);
  assert.deepEqual(relaunchArgs(['electron', '.', '--dev']), ['.', '--dev'], 'lo demás queda igual, como hace app.relaunch() por defecto');
  assert.deepEqual(relaunchArgs(['/opt/venus/venus-launcher']), []);
  assert.deepEqual(relaunchArgs(undefined), []);
});
