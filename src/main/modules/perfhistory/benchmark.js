'use strict';
// Antes y después de optimizar: compara las partidas de una instancia a cada lado de la última vez que se le aplicó
// "Optimizar" (modules/perf.js). Sin Electron ni disco (pruebas en test/benchmark.test.js).
//   usable(partida)                        -> sirve para comparar: no crasheó y midió al menos un minuto
//   side(partidas)                         -> { sessions, fps, low1, ram, cpu }
//   beforeAfter(partidas, markAt, opts?)   -> { before, after, rows } (rows vacío si falta un lado) o null sin marca
// Cada dato promedia las partidas pesando por sus muestras: una partida larga cuenta más que una corta.
const MAX_SIDE = 5; // partidas de cada lado: las más cercanas a la optimización (antes) y las más nuevas (después)
const MIN_SAMPLES = 6; // una muestra cada 10 s
const NOISE_PCT = 3; // por debajo de esto no se dice ni "mejor" ni "peor"

const round1 = (n) => Math.round(n * 10) / 10;

function usable(session) {
  return Boolean(session) && !session.crashed && Number(session.samples) >= MIN_SAMPLES;
}

function weighted(sessions, metric, field) {
  let sum = 0;
  let n = 0;
  for (const s of sessions) {
    const st = s[metric];
    if (!st || !Number.isFinite(st[field]) || !(st.n > 0)) continue;
    sum += st[field] * st.n;
    n += st.n;
  }
  return n ? round1(sum / n) : null;
}

function side(sessions) {
  return {
    sessions: sessions.length,
    fps: weighted(sessions, 'fps', 'avg'),
    low1: weighted(sessions, 'fps', 'low1'),
    ram: weighted(sessions, 'ram', 'avg'),
    cpu: weighted(sessions, 'cpu', 'avg'),
  };
}

// En FPS más es mejor; en memoria y procesador, menos.
const ROWS = [
  { key: 'fps', higherIsBetter: true },
  { key: 'low1', higherIsBetter: true },
  { key: 'ram', higherIsBetter: false },
  { key: 'cpu', higherIsBetter: false },
];

function rows(before, after) {
  return ROWS.map(({ key, higherIsBetter }) => {
    const a = before[key];
    const b = after[key];
    const diff = a !== null && b !== null ? round1(b - a) : null;
    const pct = diff !== null && a ? Math.round((diff / a) * 100) : null;
    const better = diff === null || diff === 0 || (pct !== null && Math.abs(pct) < NOISE_PCT) ? null : diff > 0 === higherIsBetter;
    return { key, before: a, after: b, diff, pct, better };
  });
}

function beforeAfter(sessions, markAt, { maxSide = MAX_SIDE } = {}) {
  if (!Number.isFinite(markAt)) return null;
  const ok = (Array.isArray(sessions) ? sessions : []).filter(usable);
  const before = ok
    .filter((s) => s.end <= markAt)
    .sort((x, y) => y.end - x.end)
    .slice(0, maxSide);
  const after = ok
    .filter((s) => s.start >= markAt)
    .sort((x, y) => y.start - x.start)
    .slice(0, maxSide);
  const b = side(before);
  const a = side(after);
  return { before: b, after: a, rows: before.length && after.length ? rows(b, a) : [] };
}

module.exports = { MAX_SIDE, MIN_SAMPLES, NOISE_PCT, usable, side, rows, beforeAfter };
