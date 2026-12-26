'use strict';
// Módulo launchmode con el modo Calidad abierto: sección quality, estado para Ajustes, cambio de modo y aviso.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { EventEmitter } = require('events');
const { createController } = require('../controller');
const { tempDir, writeState, readState } = require('./helpers');

const PID = 1000;
const NOW = 1_766_800_000_000;
const QUALITY = { exec: '/home/u/Apps/Venus.AppImage', args: [] };
const BIN = { available: true, path: '/datos/bin/venus-performance-0.1.0', version: '0.1.0', reason: null };

function setup(t, { stateFile, bin = BIN, spawnResult = 'spawn', ...rest } = {}) {
  const dataDir = tempDir(t);
  if (stateFile !== undefined) writeState(dataDir, stateFile);
  const log = { resolved: 0, spawned: [], quits: 0 };
  const controller = createController({
    dataDir,
    version: '6.2.0',
    quality: QUALITY,
    capabilities: ['authHelper', 'handover'],
    pid: PID,
    now: () => NOW,
    env: { HOME: '/home/u' },
    resolveBinary: async () => {
      log.resolved++;
      return typeof bin === 'function' ? bin() : bin;
    },
    getLanguage: () => 'en',
    spawn: (file, args, options) => {
      const child = new EventEmitter();
      child.pid = spawnResult === 'spawn' ? 4242 : undefined;
      child.unref = () => {};
      log.spawned.push({ file, args, options });
      setImmediate(() => (spawnResult === 'spawn' ? child.emit('spawn') : child.emit('error', new Error('spawn ENOENT'))));
      return child;
    },
    quit: () => log.quits++,
    t: (key) => `texto de ${key}`,
    ...rest,
  });
  return { controller, dataDir, log };
}

const tick = () => new Promise((resolve) => setImmediate(resolve));

test('announce: escribe la sección quality conservando lo del modo Performance; retire deja pid: null', (t) => {
  const { controller, dataDir } = setup(t, { stateFile: { protocol: 1, preferred: 'performance', quality: { pid: 3, deOtraVersion: true }, performance: { pid: null, version: '0.1.0' }, handover: null } });
  assert.equal(controller.announce(), true);
  assert.deepEqual(readState(dataDir), {
    protocol: 1,
    preferred: 'performance',
    quality: { pid: PID, deOtraVersion: true, exec: QUALITY.exec, args: [], version: '6.2.0', startedAt: NOW, capabilities: ['authHelper', 'handover'] },
    performance: { pid: null, version: '0.1.0' },
    handover: null,
  });
  assert.equal(controller.retire(), true);
  assert.equal(readState(dataDir).quality.pid, null);
  assert.equal(readState(dataDir).quality.exec, QUALITY.exec, 'al salir queda anotado cómo volver a abrirlo');
});

test('retire: no pisa el pid de otra copia del modo Calidad', (t) => {
  const { controller, dataDir } = setup(t, { stateFile: { protocol: 1, quality: { pid: 2222 } } });
  assert.equal(controller.retire(), false);
  assert.equal(readState(dataDir).quality.pid, 2222);
});

test('capturas de desarrollo: no escribe nada y el modo figura como no disponible', async (t) => {
  const { controller, dataDir, log } = setup(t, { disabled: true, stateFile: { protocol: 1, quality: { pid: PID } } });
  assert.equal(controller.announce(), false);
  assert.equal(controller.retire(), false);
  assert.deepEqual(await controller.status(), { available: false, mode: 'quality', reason: 'disabled' });
  assert.deepEqual(readState(dataDir), { protocol: 1, quality: { pid: PID } });
  assert.equal(log.resolved, 0);
  await assert.rejects(controller.switchMode(), { code: 'unavailable' });
});

test('status: comprueba el binario una sola vez y anota performance.exec y version', async (t) => {
  const { controller, dataDir, log } = setup(t);
  const [a, b] = await Promise.all([controller.status(), controller.status()]);
  assert.deepEqual(a, { available: true, mode: 'quality', reason: null });
  assert.deepEqual(b, a);
  await controller.status();
  assert.equal(log.resolved, 1);
  assert.deepEqual(readState(dataDir), { performance: { exec: BIN.path, version: '0.1.0' }, protocol: 1 });
});

test('status: sin binario devuelve el motivo y vuelve a probar la próxima vez', async (t) => {
  let found = { available: false, path: null, version: null, reason: 'missing' };
  const { controller, log } = setup(t, { bin: () => found });
  assert.deepEqual(await controller.status(), { available: false, mode: 'quality', reason: 'missing' });
  found = BIN;
  assert.deepEqual(await controller.status(), { available: true, mode: 'quality', reason: null });
  assert.equal(log.resolved, 2);
});

test('status: con un archivo de un protocolo más nuevo el modo no está disponible', async (t) => {
  const { controller, log } = setup(t, { stateFile: { protocol: 2, preferred: 'performance' } });
  assert.deepEqual(await controller.status(), { available: false, mode: 'quality', reason: 'protocol' });
  assert.equal(log.resolved, 0);
});

test('status: si la comprobación lanza un error, no está disponible', async (t) => {
  const { controller } = setup(t, { bin: () => Promise.reject(new Error('disco lleno')) });
  assert.equal((await controller.status()).available, false);
});

test('switchMode: anota preferencia y traspaso, lanza el binario con --wait-pid propio y cierra el launcher', async (t) => {
  const { controller, dataDir, log } = setup(t, { stateFile: { protocol: 1, preferred: 'quality', performance: { pid: null }, handover: null } });
  controller.announce();
  assert.equal(await controller.switchMode(), true);
  assert.deepEqual(log.spawned, [
    {
      file: BIN.path,
      args: [`--data-dir=${path.resolve(dataDir)}`, `--quality-exec=${QUALITY.exec}`, `--wait-pid=${PID}`, '--lang=en'],
      options: { detached: true, stdio: 'ignore', env: { HOME: '/home/u' }, cwd: dataDir },
    },
  ]);
  const st = readState(dataDir);
  assert.equal(st.preferred, 'performance');
  assert.deepEqual(st.handover, { to: 'performance', at: NOW, fromPid: PID });
  assert.equal(st.quality.pid, PID, 'el pid se borra recién al salir');
  assert.equal(log.quits, 0, 'el cierre va después de responderle a la interfaz');
  await tick();
  assert.equal(log.quits, 1);
});

test('switchMode: con un juego, un servidor o una tarea en curso da busy y no toca nada', async (t) => {
  const { controller, dataDir, log } = setup(t, { isBusy: () => true, stateFile: { protocol: 1, preferred: 'quality' } });
  await assert.rejects(controller.switchMode(), { code: 'busy', message: 'texto de launchmode.errBusy' });
  assert.deepEqual(readState(dataDir), { protocol: 1, preferred: 'quality' });
  assert.equal(log.resolved, 0);
  assert.equal(log.spawned.length, 0);
});

test('switchMode: sin binario da unavailable', async (t) => {
  const { controller, log } = setup(t, { bin: { available: false, path: null, version: null, reason: 'selfcheck' } });
  await assert.rejects(controller.switchMode(), { code: 'unavailable', message: 'texto de launchmode.errUnavailable' });
  assert.equal(log.spawned.length, 0);
  await tick();
  assert.equal(log.quits, 0);
});

test('switchMode: si el binario no arranca revierte preferencia y traspaso, da spawnFailed y no cierra', async (t) => {
  const { controller, dataDir, log } = setup(t, { spawnResult: 'error', stateFile: { protocol: 1, preferred: 'quality', handover: null } });
  await assert.rejects(controller.switchMode(), { code: 'spawnFailed', message: 'texto de launchmode.errSpawnFailed' });
  const st = readState(dataDir);
  assert.equal(st.preferred, 'quality');
  assert.equal(st.handover, null);
  await tick();
  assert.equal(log.quits, 0);
  await assert.rejects(controller.switchMode(), { code: 'spawnFailed' });
  assert.equal(log.resolved, 2, 'después de un fallo el binario se comprueba de nuevo');
});

test('playLight: pide la instancia y la vuelta, no cambia el modo preferido y cierra el launcher', async (t) => {
  const asked = [];
  const { controller, dataDir, log } = setup(t, {
    stateFile: { protocol: 1, preferred: 'quality', performance: { pid: null }, handover: null },
    canPlay: async (found, id) => {
      asked.push([found.path, id]);
      return true;
    },
  });
  controller.announce();
  assert.equal(await controller.playLight('fabric-26.2'), true);
  assert.deepEqual(asked, [[BIN.path, 'fabric-26.2']]);
  assert.deepEqual(log.spawned[0].args, [`--data-dir=${path.resolve(dataDir)}`, `--quality-exec=${QUALITY.exec}`, `--wait-pid=${PID}`, '--lang=en', '--play=fabric-26.2', '--return-quality']);
  const st = readState(dataDir);
  assert.equal(st.preferred, 'quality', 'la próxima vez se sigue abriendo el modo Calidad');
  assert.deepEqual(st.handover, { to: 'performance', at: NOW, fromPid: PID, play: 'fabric-26.2' });
  await tick();
  assert.equal(log.quits, 1);
});

test('playLight: si no se puede, devuelve false sin tocar nada para que el juego se lance acá', async (t) => {
  const stateFile = { protocol: 1, preferred: 'quality', handover: null };
  // Otra partida o una descarga en curso
  let c = setup(t, { stateFile, isBusy: () => true });
  assert.equal(await c.controller.playLight('a'), false);
  assert.equal(c.log.resolved, 0);
  // Sin binario del modo Performance
  c = setup(t, { stateFile, bin: { available: false, path: null, version: null, reason: 'missing' } });
  assert.equal(await c.controller.playLight('a'), false);
  // El modo Performance no puede abrir esa instancia (o la comprobación falla)
  c = setup(t, { stateFile, canPlay: async () => false });
  assert.equal(await c.controller.playLight('a'), false);
  c = setup(t, { stateFile, canPlay: async () => { throw new Error('se colgó'); } });
  assert.equal(await c.controller.playLight('a'), false);
  // Un id vacío o con forma de opción nunca llega a la línea de comandos
  c = setup(t, { stateFile });
  for (const bad of ['', '--data-dir=/otra', null, 7]) assert.equal(await c.controller.playLight(bad), false, String(bad));
  for (const each of [c]) {
    assert.equal(each.log.spawned.length, 0);
    assert.deepEqual(readState(each.dataDir), stateFile);
    await tick();
    assert.equal(each.log.quits, 0);
  }
});

test('playLight: si el binario no arranca, deshace el traspaso y devuelve false', async (t) => {
  const { controller, dataDir, log } = setup(t, { spawnResult: 'error', stateFile: { protocol: 1, preferred: 'quality', handover: null } });
  assert.equal(await controller.playLight('a'), false);
  const st = readState(dataDir);
  assert.equal(st.preferred, 'quality');
  assert.equal(st.handover, null);
  await tick();
  assert.equal(log.quits, 0);
});

test('takeNotice: el aviso del arranque se entrega una sola vez', (t) => {
  const { controller } = setup(t, { notice: 'perfFailed' });
  assert.equal(controller.takeNotice(), 'perfFailed');
  assert.equal(controller.takeNotice(), null);
  assert.equal(setup(t).controller.takeNotice(), null);
});
