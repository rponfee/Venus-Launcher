import test from 'node:test';
import assert from 'node:assert/strict';
import { buildSteps, holeRect, placeCard, zoomOrigin } from '../steps.js';

const VIEW = { width: 1300, height: 820 };

test('el recorrido empieza con la presentación y termina con el cierre', () => {
  const steps = buildSteps();
  assert.equal(steps[0].id, 'intro');
  assert.equal(steps.at(-1).id, 'done');
  assert.equal(steps[0].target, undefined);
});

test('sin instancia, Compartir se explica sin abrir una página que no existe', () => {
  const ids = buildSteps().map((s) => s.id);
  assert.ok(ids.includes('shareLater'));
  assert.ok(!ids.includes('share'));
  assert.ok(buildSteps().every((s) => !String(s.route || '').startsWith('instance/')));
});

test('con instancia, Compartir señala la herramienta dentro de esa instancia', () => {
  const share = buildSteps({ instanceId: 'fabric-26.2' }).find((s) => s.id === 'share');
  assert.equal(share.route, 'instance/fabric-26.2');
  assert.match(share.target, /data-tool="share"/);
});

test('el modo Performance solo aparece si viene con la instalación', () => {
  assert.ok(buildSteps({ perfMode: true }).some((s) => s.id === 'mode'));
  const without = buildSteps({ perfMode: false }).map((s) => s.id);
  assert.ok(!without.includes('mode'));
  assert.ok(without.includes('settings'));
});

test('no hay paradas repetidas', () => {
  for (const opts of [{}, { instanceId: 'a', perfMode: true }]) {
    const ids = buildSteps(opts).map((s) => s.id);
    assert.equal(new Set(ids).size, ids.length);
  }
});

test('el foco rodea al elemento con margen y no se sale de la ventana', () => {
  assert.deepEqual(holeRect({ left: 100, top: 200, width: 50, height: 40 }, VIEW, 8), { left: 92, top: 192, width: 66, height: 56 });
  assert.deepEqual(holeRect({ left: 2, top: 3, width: 50, height: 40 }, VIEW, 8), { left: 0, top: 0, width: 60, height: 51 });
  const edge = holeRect({ left: 1280, top: 800, width: 50, height: 40 }, VIEW, 8);
  assert.equal(edge.left + edge.width, VIEW.width);
  assert.equal(edge.top + edge.height, VIEW.height);
});

test('sin elemento, invisible o fuera de la ventana no hay foco', () => {
  assert.equal(holeRect(null, VIEW), null);
  assert.equal(holeRect({ left: 10, top: 10, width: 0, height: 0 }, VIEW), null);
  assert.equal(holeRect({ left: 5000, top: 10, width: 50, height: 40 }, VIEW), null);
});

test('la tarjeta va a la derecha del foco cuando hay lugar', () => {
  const hole = { left: 20, top: 300, width: 240, height: 44 };
  const pos = placeCard(hole, { width: 340, height: 220 }, VIEW);
  assert.equal(pos.side, 'right');
  assert.equal(pos.x, 276);
  assert.ok(pos.y >= 12 && pos.y + 220 <= VIEW.height - 12);
});

test('la tarjeta pasa a la izquierda si a la derecha no entra', () => {
  const hole = { left: 1000, top: 300, width: 280, height: 60 };
  const pos = placeCard(hole, { width: 340, height: 220 }, VIEW);
  assert.equal(pos.side, 'left');
  assert.equal(pos.x + 340 + 16, hole.left);
});

test('la tarjeta nunca tapa el foco si entra en algún lado', () => {
  const card = { width: 340, height: 220 };
  const holes = [
    { left: 20, top: 40, width: 240, height: 44 },
    { left: 1000, top: 700, width: 280, height: 60 },
    { left: 300, top: 20, width: 900, height: 120 },
    { left: 300, top: 680, width: 900, height: 120 },
  ];
  for (const hole of holes) {
    const pos = placeCard(hole, card, VIEW);
    assert.notEqual(pos.side, 'center');
    const overlapX = pos.x < hole.left + hole.width && pos.x + card.width > hole.left;
    const overlapY = pos.y < hole.top + hole.height && pos.y + card.height > hole.top;
    assert.ok(!(overlapX && overlapY), `tapa el foco: ${JSON.stringify({ hole, pos })}`);
    assert.ok(pos.x >= 0 && pos.y >= 0 && pos.x + card.width <= VIEW.width && pos.y + card.height <= VIEW.height);
  }
});

test('sin foco la tarjeta queda centrada', () => {
  const pos = placeCard(null, { width: 340, height: 220 }, VIEW);
  assert.deepEqual(pos, { x: 480, y: 300, side: 'center' });
});

test('si no entra en ningún lado, la tarjeta igual queda dentro de la ventana', () => {
  const pos = placeCard({ left: 0, top: 0, width: 1300, height: 820 }, { width: 340, height: 220 }, VIEW);
  assert.ok(pos.x >= 0 && pos.x + 340 <= VIEW.width);
  assert.ok(pos.y >= 0 && pos.y + 220 <= VIEW.height);
});

test('el zoom parte del centro del elemento, o del centro de la ventana si no hay', () => {
  assert.deepEqual(zoomOrigin({ left: 100, top: 200, width: 50, height: 40 }, VIEW), { x: 125, y: 220 });
  assert.deepEqual(zoomOrigin(null, VIEW), { x: 650, y: 410 });
  assert.deepEqual(zoomOrigin({ left: 2000, top: -50, width: 10, height: 10 }, VIEW), { x: 1300, y: 0 });
});
