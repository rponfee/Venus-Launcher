// Recorrido guiado: la parte que no toca el DOM (qué paradas hay y dónde va cada cosa). La usa features/tour.js.
//   buildSteps({ instanceId, perfMode })   -> paradas en orden: { id, route?, target? }
//   holeRect(rect, viewport, pad?)          -> rectángulo del foco, con margen y dentro de la ventana
//   placeCard(hole, card, viewport, gap?)   -> { x, y, side } de la tarjeta junto al foco (o centrada si no hay foco)
//   zoomOrigin(rect, viewport)              -> punto desde el que se agranda la ventana (dentro de la ventana)

// Sin instancia no existe la página de una instancia: Compartir se explica señalando "Versiones e instancias".
// El modo Performance solo se muestra si viene con esta instalación; si no, la parada es el botón de Ajustes.
export function buildSteps({ instanceId = null, perfMode = false } = {}) {
  const nav = (id) => `#nav .nav-item[data-route="${id}"]`;
  return [
    { id: 'intro' },
    { id: 'play', route: 'home', target: '.hm-play' },
    { id: 'instances', route: 'home', target: nav('versions') },
    { id: 'mods', route: 'home', target: nav('modrinth') },
    instanceId
      ? { id: 'share', route: `instance/${instanceId}`, target: '.ih-tool[data-tool="share"]' }
      : { id: 'shareLater', route: 'home', target: nav('versions') },
    { id: 'assistant', route: 'home', target: nav('assistant') },
    { id: 'friends', route: 'home', target: nav('messages') },
    perfMode ? { id: 'mode', route: 'settings/general', target: '.cfg-card[data-anchor="mode"]' } : { id: 'settings', route: 'home', target: '#settings-btn' },
    { id: 'done', route: 'home' },
  ];
}

const clamp = (n, min, max) => Math.min(Math.max(n, min), Math.max(min, max));

// El foco rodea al elemento con un margen, sin salirse de la ventana. Sin elemento (o invisible) no hay foco.
export function holeRect(rect, viewport, pad = 8) {
  if (!rect || !(rect.width > 0) || !(rect.height > 0)) return null;
  const left = clamp(rect.left - pad, 0, viewport.width);
  const top = clamp(rect.top - pad, 0, viewport.height);
  const right = clamp(rect.left + rect.width + pad, 0, viewport.width);
  const bottom = clamp(rect.top + rect.height + pad, 0, viewport.height);
  if (right - left < 4 || bottom - top < 4) return null; // quedó fuera de la ventana
  return { left, top, width: right - left, height: bottom - top };
}

// La tarjeta va del lado con más lugar (derecha, izquierda, abajo, arriba) y nunca tapa el foco si entra.
export function placeCard(hole, card, viewport, gap = 16) {
  const margin = 12;
  const maxX = viewport.width - card.width - margin;
  const maxY = viewport.height - card.height - margin;
  if (!hole) return { x: clamp((viewport.width - card.width) / 2, margin, maxX), y: clamp((viewport.height - card.height) / 2, margin, maxY), side: 'center' };
  const room = {
    right: viewport.width - (hole.left + hole.width) - gap - margin,
    left: hole.left - gap - margin,
    bottom: viewport.height - (hole.top + hole.height) - gap - margin,
    top: hole.top - gap - margin,
  };
  const fits = { right: room.right >= card.width, left: room.left >= card.width, bottom: room.bottom >= card.height, top: room.top >= card.height };
  const side = ['right', 'left', 'bottom', 'top'].find((s) => fits[s]) || 'center';
  const midX = hole.left + hole.width / 2 - card.width / 2;
  const midY = hole.top + hole.height / 2 - card.height / 2;
  if (side === 'right') return { x: hole.left + hole.width + gap, y: clamp(midY, margin, maxY), side };
  if (side === 'left') return { x: hole.left - gap - card.width, y: clamp(midY, margin, maxY), side };
  if (side === 'bottom') return { x: clamp(midX, margin, maxX), y: hole.top + hole.height + gap, side };
  if (side === 'top') return { x: clamp(midX, margin, maxX), y: hole.top - gap - card.height, side };
  // No entra en ningún lado: abajo a la derecha, lo más lejos posible del foco.
  return { x: maxX, y: maxY, side };
}

// El zoom agranda la ventana desde el centro del elemento señalado, para que quede a la vista.
export function zoomOrigin(rect, viewport) {
  if (!rect) return { x: viewport.width / 2, y: viewport.height / 2 };
  return { x: clamp(rect.left + rect.width / 2, 0, viewport.width), y: clamp(rect.top + rect.height / 2, 0, viewport.height) };
}
