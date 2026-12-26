'use strict';
// Antes y después de optimizar. node --test "src/main/modules/perfhistory/test/"
const test = require('node:test');
const assert = require('node:assert/strict');
const { usable, side, beforeAfter, MIN_SAMPLES } = require('../benchmark');

const MARK = 1_000_000;
// Partida de `n` muestras que termina (o empieza) a `offset` ms de la optimización.
function session(offset, { fps = 60, low1 = 40, ram = 3000, cpu = 30, n = 60, crashed = false } = {}) {
  const start = offset < 0 ? MARK + offset - 600_000 : MARK + offset;
  return {
    id: `s${offset}`,
    start,
    end: start + 600_000,
    samples: n,
    crashed,
    fps: fps === null ? null : { avg: fps, low1, min: low1, max: fps + 20, n },
    ram: { avg: ram, low1: ram - 100, min: ram - 200, max: ram + 400, n },
    cpu: { avg: cpu, low1: cpu - 5, min: cpu - 10, max: cpu + 30, n },
  };
}

test('una partida corta o que crasheó no entra en la comparación', () => {
  assert.equal(usable(session(-1000)), true);
  assert.equal(usable(session(-1000, { n: MIN_SAMPLES - 1 })), false);
  assert.equal(usable(session(-1000, { crashed: true })), false);
  assert.equal(usable(null), false);
});

test('el promedio pesa por muestras: la partida larga cuenta más', () => {
  const s = side([session(-1000, { fps: 100, n: 90 }), session(-2000, { fps: 40, n: 10 })]);
  assert.equal(s.sessions, 2);
  assert.equal(s.fps, 94);
});

test('sin FPS (no está el mod que los informa) ese dato queda vacío y el resto se compara', () => {
  const r = beforeAfter([session(-1000, { fps: null }), session(1000, { fps: null, ram: 2000 })], MARK);
  const byKey = Object.fromEntries(r.rows.map((x) => [x.key, x]));
  assert.equal(byKey.fps.before, null);
  assert.equal(byKey.fps.better, null);
  assert.equal(byKey.ram.diff, -1000);
  assert.equal(byKey.ram.better, true);
});

test('más FPS es mejor; más memoria o más procesador es peor', () => {
  const r = beforeAfter([session(-1000, { fps: 60, low1: 30, ram: 3000, cpu: 30 }), session(1000, { fps: 90, low1: 45, ram: 3600, cpu: 24 })], MARK);
  const byKey = Object.fromEntries(r.rows.map((x) => [x.key, x]));
  assert.deepEqual([byKey.fps.diff, byKey.fps.pct, byKey.fps.better], [30, 50, true]);
  assert.deepEqual([byKey.low1.diff, byKey.low1.better], [15, true]);
  assert.deepEqual([byKey.ram.diff, byKey.ram.pct, byKey.ram.better], [600, 20, false]);
  assert.deepEqual([byKey.cpu.diff, byKey.cpu.better], [-6, true]);
});

test('un cambio chico no se marca ni como mejora ni como empeora', () => {
  const r = beforeAfter([session(-1000, { fps: 100, ram: 3000 }), session(1000, { fps: 101, ram: 3050 })], MARK);
  for (const row of r.rows.filter((x) => x.key === 'fps' || x.key === 'ram')) assert.equal(row.better, null, row.key);
});

test('toma las partidas más cercanas antes y las más nuevas después', () => {
  const list = [];
  for (let i = 1; i <= 8; i++) list.push(session(-i * 1_000_000, { fps: i <= 5 ? 50 : 10 }));
  for (let i = 1; i <= 8; i++) list.push(session(i * 1_000_000, { fps: i > 3 ? 80 : 20 }));
  const r = beforeAfter(list, MARK);
  assert.equal(r.before.sessions, 5);
  assert.equal(r.after.sessions, 5);
  assert.equal(r.before.fps, 50); // las cinco más cercanas a la optimización
  assert.equal(r.after.fps, 80); // las cinco más nuevas
});

test('la partida que estaba abierta al optimizar no cuenta en ningún lado', () => {
  const straddle = { ...session(0), start: MARK - 1000, end: MARK + 1000 };
  const r = beforeAfter([straddle], MARK);
  assert.equal(r.before.sessions, 0);
  assert.equal(r.after.sessions, 0);
  assert.deepEqual(r.rows, []);
});

test('si falta un lado no hay filas, pero se informa cuántas partidas hay', () => {
  const r = beforeAfter([session(-1000), session(-2_000_000)], MARK);
  assert.equal(r.before.sessions, 2);
  assert.equal(r.after.sessions, 0);
  assert.deepEqual(r.rows, []);
});

test('sin marca de optimización no hay comparación', () => {
  assert.equal(beforeAfter([session(-1000)], undefined), null);
  assert.equal(beforeAfter([session(-1000)], NaN), null);
  assert.deepEqual(beforeAfter(null, MARK).rows, []);
});
