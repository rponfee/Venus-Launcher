'use strict';
// PIDs del otro modo: vivo o no, nombre del proceso en Linux y espera con plazo.
const test = require('node:test');
const assert = require('node:assert/strict');
const { isAlive, isProgram, readName, requestRaise, waitSync, isQualityName, isPerformanceName, isPerformanceWindowName, RAISE_SIGNAL } = require('../procs');

const killWith = (code) => () => {
  if (code) throw Object.assign(new Error(code), { code });
};

test('isAlive: éxito o EPERM = vivo; ESRCH o un PID inválido = no', () => {
  assert.equal(isAlive(100, killWith(null)), true);
  assert.equal(isAlive(100, killWith('EPERM')), true, 'existe pero es de otro usuario');
  assert.equal(isAlive(100, killWith('ESRCH')), false);
  for (const bad of [null, undefined, 0, -1, 1.5, '100', NaN]) assert.equal(isAlive(bad, killWith(null)), false, String(bad));
  assert.equal(isAlive(process.pid), true, 'este proceso');
});

test('nombres de proceso de cada modo, en los tres sistemas', () => {
  for (const name of ['venus-launcher', 'Venus Launcher', 'Venus Launcher.exe', 'Venus Launcher Helper (GPU)', 'electron', 'Electron', 'electron.exe']) {
    assert.equal(isQualityName(name), true, name);
    assert.equal(isPerformanceName(name), false, name);
  }
  for (const name of ['venus', 'venus.exe', 'venus-performan', 'venus-performance', 'venus-performance.exe', 'venus-performance-0.1.0', 'venus-0.1.0', 'venus-0.1.0.exe']) {
    assert.equal(isPerformanceName(name), true, name);
    assert.equal(isQualityName(name), false, name);
  }
  for (const name of ['firefox', 'java', 'sleep', '']) {
    assert.equal(isQualityName(name), false, name);
    assert.equal(isPerformanceName(name), false, name);
  }
  assert.equal(isPerformanceWindowName('venus-performan'), true);
  assert.equal(isPerformanceWindowName('venus-performance-0.1.0.exe'), true);
  assert.equal(isPerformanceWindowName('venus'), false, 'la línea de comandos no tiene ventana');
});

test('isProgram: un PID reutilizado por otro programa no cuenta, en ningún sistema', () => {
  const alive = () => true;
  for (const platform of ['linux', 'win32', 'darwin']) {
    const named = (name) => ({ alive, platform, name: () => name });
    assert.equal(isProgram(7, isPerformanceName, named('venus-performan')), true, platform);
    assert.equal(isProgram(7, isPerformanceName, named('venus')), true, platform);
    assert.equal(isProgram(7, isPerformanceName, named('firefox')), false, `${platform}: el sistema le dio ese PID a otro programa`);
    assert.equal(isProgram(7, isPerformanceName, named('electron')), false, platform);
    assert.equal(isProgram(7, isPerformanceName, named('venus-launcher')), false, `${platform}: un proceso de Electron no es el modo Performance`);
    assert.equal(isProgram(7, isQualityName, named('electron')), true, 'desarrollo');
    assert.equal(isProgram(7, isQualityName, named('Venus Launcher.exe')), true, platform);
    assert.equal(isProgram(7, isQualityName, named('venus-performan')), false, platform);
    assert.equal(isProgram(7, isQualityName, named(null)), true, 'sin poder saber el nombre, alcanza con que viva');
    assert.equal(isProgram(7, isQualityName, { alive: () => false, platform, name: () => 'venus-launcher' }), false);
  }
});

test('readName: /proc en Linux, tasklist en Windows y ps en macOS', () => {
  assert.equal(readName(7, { platform: 'linux', readFile: () => 'venus-performan\n' }), 'venus-performan');
  const boom = () => {
    throw new Error('ENOENT');
  };
  assert.equal(readName(7, { platform: 'linux', readFile: boom }), null);

  const calls = [];
  const tasklist = (out) => (file, args, options) => {
    calls.push([file, ...args]);
    assert.equal(options.windowsHide, true, 'sin ventana de consola');
    return out;
  };
  assert.equal(readName(4321, { platform: 'win32', run: tasklist('"venus-performance.exe","4321","Console","1","12,345 K"\r\n') }), 'venus-performance.exe');
  assert.deepEqual(calls[0], ['tasklist', '/FI', 'PID eq 4321', '/FO', 'CSV', '/NH']);
  assert.equal(readName(4321, { platform: 'win32', run: tasklist('INFO: No tasks are running which match the specified criteria.\r\n') }), null);
  assert.equal(readName(4321, { platform: 'win32', run: tasklist('"otro.exe","99","Console","1","1 K"\r\n') }), null, 'una fila de otro PID no sirve');
  assert.equal(readName(4321, { platform: 'win32', run: boom }), null);

  assert.equal(readName(55, { platform: 'darwin', run: () => '/Applications/Venus Launcher.app/Contents/MacOS/Venus Launcher\n' }), 'Venus Launcher');
  assert.equal(readName(55, { platform: 'darwin', run: () => 'venus-performance\n' }), 'venus-performance');
  assert.equal(readName(55, { platform: 'darwin', run: () => '\n' }), null);
  assert.equal(readName(55, { platform: 'sunos' }), null);
});

test('requestRaise: la señal va solo a la ventana del modo Performance y nunca en Windows', () => {
  const sent = [];
  const kill = (pid, signal) => sent.push([pid, signal]);
  const named = (name, platform = 'linux') => ({ platform, name: () => name, kill });
  assert.equal(requestRaise(77, named('venus-performan')), true);
  assert.deepEqual(sent, [[77, RAISE_SIGNAL]]);
  assert.equal(RAISE_SIGNAL, 'SIGUSR1');
  assert.equal(requestRaise(77, named('venus-performance', 'darwin')), true);
  // A cualquier otro proceso esa señal lo terminaría: no se manda.
  for (const name of ['venus', 'venus-launcher', 'firefox', null]) assert.equal(requestRaise(77, named(name)), false, String(name));
  assert.equal(requestRaise(77, named('venus-performance.exe', 'win32')), false);
  assert.equal(requestRaise(0, named('venus-performan')), false);
  assert.equal(sent.length, 2);
  const gone = () => {
    throw Object.assign(new Error('ESRCH'), { code: 'ESRCH' });
  };
  assert.equal(requestRaise(77, { platform: 'linux', name: () => 'venus-performan', kill: gone }), false);
});

test('waitSync: corta cuando se cumple la condición o cuando pasa el plazo', () => {
  let clock = 0;
  const opts = { now: () => clock, sleep: (ms) => (clock += ms), step: 100 };
  let calls = 0;
  assert.equal(waitSync(() => ++calls >= 4, 15000, opts), true);
  assert.equal(clock, 300, 'tres esperas de 100 ms');

  clock = 0;
  assert.equal(waitSync(() => false, 1000, opts), false);
  assert.equal(clock, 1000);

  clock = 0;
  assert.equal(waitSync(() => true, 0, opts), true, 'ya cumplida: no espera');
  assert.equal(clock, 0);
});
