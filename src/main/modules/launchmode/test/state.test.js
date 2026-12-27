'use strict';
// data/launchmode.json: valores por defecto, escritura atómica que conserva lo ajeno y archivos dañados.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const state = require('../state');
const { tempDir, writeState, readState } = require('./helpers');

test('read: archivo ausente = protocol 0, preferred quality y secciones vacías', (t) => {
  const dir = tempDir(t);
  assert.deepEqual(state.read(dir), { protocol: 0, preferred: 'quality', quality: {}, performance: {}, handover: null });
  assert.equal(fs.existsSync(path.join(dir, 'data')), false, 'leer no crea nada');
});

test('read: valores raros se normalizan', (t) => {
  const dir = tempDir(t);
  writeState(dir, { protocol: '1', preferred: 'turbo', quality: [], performance: null, handover: 'x' });
  assert.deepEqual(state.read(dir), { protocol: 0, preferred: 'quality', quality: {}, performance: {}, handover: null });
  writeState(dir, { protocol: 1, preferred: 'performance', performance: { pid: 9 }, handover: { to: 'performance', at: 5, fromPid: 3 } });
  const st = state.read(dir);
  assert.equal(st.preferred, 'performance');
  assert.equal(st.performance.pid, 9);
  assert.deepEqual(st.handover, { to: 'performance', at: 5, fromPid: 3 });
});

test('patch: crea el archivo con sangría de 2, anota el protocolo y no deja temporales', (t) => {
  const dir = tempDir(t);
  assert.equal(state.patch(dir, (raw) => (raw.preferred = 'performance')), true);
  const text = fs.readFileSync(state.filePath(dir), 'utf8');
  assert.equal(text, JSON.stringify({ preferred: 'performance', protocol: 1 }, null, 2));
  assert.deepEqual(fs.readdirSync(path.join(dir, 'data')), ['launchmode.json']);
});

test('patch: relee antes de escribir y conserva la sección del otro programa y las claves desconocidas', (t) => {
  const dir = tempDir(t);
  writeState(dir, {
    protocol: 1,
    preferred: 'performance',
    performance: { exec: '/x/venus-performance', pid: 77, capabilities: ['play', 'handover'], futuro: true },
    handover: null,
    claveNueva: { a: 1 },
  });
  state.patch(dir, (raw, view) => {
    assert.equal(view.performance.pid, 77, 'la vista sale de lo que hay en disco');
    state.assignSection(raw, 'quality', { exec: '/opt/venus', pid: 5 });
  });
  state.patch(dir, (raw) => state.assignSection(raw, 'quality', { pid: null }));
  assert.deepEqual(readState(dir), {
    protocol: 1,
    preferred: 'performance',
    performance: { exec: '/x/venus-performance', pid: 77, capabilities: ['play', 'handover'], futuro: true },
    handover: null,
    claveNueva: { a: 1 },
    quality: { exec: '/opt/venus', pid: null },
  });
});

test('patch: un archivo que no se puede interpretar se aparta como .corrupt-<ms> y se reemplaza', (t) => {
  const dir = tempDir(t);
  writeState(dir, '{ "protocol": 1, "preferred": ');
  assert.equal(state.read(dir).preferred, 'quality', 'ilegible = ausente');
  assert.equal(state.patch(dir, (raw) => (raw.preferred = 'quality')), true);
  const names = fs.readdirSync(path.join(dir, 'data')).sort();
  assert.equal(names.length, 2);
  assert.match(names[1], /^launchmode\.json\.corrupt-\d+$/);
  assert.equal(fs.readFileSync(path.join(dir, 'data', names[1]), 'utf8'), '{ "protocol": 1, "preferred": ');
  assert.deepEqual(readState(dir), { preferred: 'quality', protocol: 1 });
});

test('patch: un archivo vacío se reemplaza sin dejar copia', (t) => {
  const dir = tempDir(t);
  writeState(dir, '');
  state.patch(dir, () => {});
  assert.deepEqual(fs.readdirSync(path.join(dir, 'data')), ['launchmode.json']);
});

test('patch: con un protocolo más nuevo no se escribe nada', (t) => {
  const dir = tempDir(t);
  const future = { protocol: 2, preferred: 'performance', modos: { otro: 'formato' } };
  writeState(dir, future);
  let called = false;
  assert.equal(state.patch(dir, () => (called = true)), false);
  assert.equal(called, false);
  assert.deepEqual(readState(dir), future);
  assert.equal(state.read(dir).protocol, 2);
});
