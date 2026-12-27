// Recorrido guiado: al terminar la bienvenida recorre lo esencial (jugar, instancias, mods, compartir, asistente,
// amigos y el modo Performance) acercando la ventana a cada cosa y dejándola iluminada, con una tarjeta que la explica.
// Se puede saltar, y repetir desde Ctrl+K o Ajustes > General. Las paradas y la geometría están en tour/steps.js.
//   startup()            -> comando de la paleta, tarjeta de Ajustes y arranque si quedó pendiente
//   startAfterWelcome()  -> lo llama app.js al cerrar la bienvenida: lo deja pendiente y lo abre cuando no hay nada encima
//   start()              -> lo abre ahora
import { h, icon, mount, ensureCss, reducedMotion } from '../ui.js';
import { store, api } from '../store.js';
import { t, loadNs } from '../i18n.js';
import { navigate } from '../app.js';
import { keyLabel } from '../platform.js';
import { registerSettingsCard } from '../settings-cards.js';
import { card } from '../pages/settings/shared.js';
import { buildSteps, holeRect, placeCard, zoomOrigin } from './tour/steps.js';

const NS = 'tour';
const ZOOM = 1.08; // cuánto se acerca la ventana a lo señalado
const ZOOM_MS = 420; // igual que la transición de styles/features/tour.css
const FIND_MS = 2500; // espera a que la página dibuje lo que hay que señalar

let active = null; // { el, hole, card, steps, index, token, target, zoomed, lastFocus }
let readyPromise = null;

function prepare() {
  ensureCss('features/tour');
  if (!readyPromise) readyPromise = loadNs(NS).catch((err) => console.warn('[tour] textos', err?.message || err));
  return readyPromise;
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const nextFrame = () => new Promise((r) => requestAnimationFrame(() => r()));
const viewport = () => ({ width: window.innerWidth, height: window.innerHeight });
const currentRoute = () => location.hash.replace(/^#\/?/, '') || 'home';
const appEl = () => document.querySelector('.app');

function shown(el) {
  if (!el?.isConnected) return false;
  const r = el.getBoundingClientRect();
  return r.width > 0 && r.height > 0;
}

// Espera a que exista y se vea el elemento (las páginas se dibujan de forma asincrónica al navegar).
async function waitFor(selector, ms, alive) {
  const until = Date.now() + ms;
  while (alive()) {
    const el = document.querySelector(selector);
    if (shown(el)) return el;
    if (Date.now() > until) return null;
    await sleep(80);
  }
  return null;
}

// ---------- Zoom ----------
// Se agranda .app desde el centro de lo señalado. Los diálogos, avisos y el propio recorrido cuelgan de <body>,
// así que no se agrandan. Con "reducir movimiento" no hay zoom: solo el foco.
async function unzoom(st) {
  const app = appEl();
  if (!app || !st.zoomed) return;
  st.zoomed = false;
  app.style.transform = '';
  await sleep(ZOOM_MS * 0.6); // que vuelva a su tamaño antes de medir la parada siguiente
}

function zoomTo(st, target) {
  const app = appEl();
  if (!app || !target || reducedMotion()) return;
  const o = zoomOrigin(target.getBoundingClientRect(), viewport());
  const box = app.getBoundingClientRect();
  app.style.transformOrigin = `${Math.round(o.x - box.left)}px ${Math.round(o.y - box.top)}px`;
  app.style.transform = `scale(${ZOOM})`;
  st.zoomed = true;
}

// ---------- Dibujo ----------
function paint(st) {
  const view = viewport();
  const hole = st.target?.isConnected ? holeRect(st.target.getBoundingClientRect(), view) : null;
  st.hole.classList.toggle('is-empty', !hole);
  const r = hole || { left: view.width / 2, top: view.height / 2, width: 0, height: 0 };
  Object.assign(st.hole.style, { left: `${r.left}px`, top: `${r.top}px`, width: `${r.width}px`, height: `${r.height}px` });
  const size = st.card.getBoundingClientRect();
  const pos = placeCard(hole, { width: size.width, height: size.height }, view);
  Object.assign(st.card.style, { left: `${Math.round(pos.x)}px`, top: `${Math.round(pos.y)}px` });
  st.card.dataset.side = pos.side;
}

// Mientras dura el zoom lo señalado se mueve: el foco lo sigue cuadro a cuadro.
async function follow(st, token) {
  const until = performance.now() + ZOOM_MS + 120;
  while (active === st && st.token === token && performance.now() < until) {
    paint(st);
    await nextFrame();
  }
  if (active === st && st.token === token) paint(st);
}

function renderCard(st) {
  const step = st.steps[st.index];
  const total = st.steps.length;
  const last = st.index === total - 1;
  const titleId = 'tour-title';
  const next = h('button', { type: 'button', class: 'btn primary', dataset: { tour: 'next' }, onclick: () => (last ? finish(true) : show(st.index + 1)) }, last ? [t('tour.finish'), icon('check')] : [t('tour.next'), icon('chevronRight')]);
  st.card.setAttribute('aria-labelledby', titleId);
  st.card.setAttribute('aria-label', t('tour.aria', { n: st.index + 1, total }));
  mount(
    st.card,
    h('div', { class: 'tour-kicker' }, icon('compass'), t('tour.counter', { n: st.index + 1, total })),
    h('h2', { class: 'tour-title', id: titleId }, t(`tour.${step.id}_title`)),
    h('p', { class: 'tour-text' }, t(`tour.${step.id}_text`, { total, key: keyLabel('Ctrl+K') })),
    h('div', { class: 'tour-dots', 'aria-hidden': 'true' }, st.steps.map((_, k) => h('i', { class: k === st.index ? 'on' : k < st.index ? 'seen' : '' }))),
    h(
      'div',
      { class: 'tour-actions' },
      last ? null : h('button', { type: 'button', class: 'btn ghost sm', onclick: () => finish(false) }, t('tour.skip')),
      h('span', { class: 'spacer' }),
      st.index > 0 ? h('button', { type: 'button', class: 'btn sm', onclick: () => show(st.index - 1) }, icon('chevronLeft'), t('tour.prev')) : null,
      next,
    ),
  );
  next.focus({ preventScroll: true });
}

async function show(index) {
  const st = active;
  if (!st || index < 0 || index >= st.steps.length) return;
  const token = ++st.token;
  const alive = () => active === st && st.token === token;
  const step = st.steps[index];
  st.index = index;
  st.card.classList.add('tour-moving');
  st.target = null;
  paint(st);
  await unzoom(st);
  if (!alive()) return;
  if (step.route && currentRoute() !== step.route) navigate(step.route);
  let target = null;
  if (step.target) {
    target = await waitFor(step.target, FIND_MS, alive);
    if (!alive()) return;
    target?.scrollIntoView({ block: 'center', inline: 'nearest' });
  }
  await nextFrame();
  if (!alive()) return;
  st.target = target; // si no apareció (función oculta o sin lugar), la parada se explica con la tarjeta centrada
  renderCard(st);
  zoomTo(st, target);
  st.card.classList.remove('tour-moving');
  follow(st, token);
}

function onKey(e) {
  const st = active;
  if (!st) return;
  if (e.key === 'Escape') {
    e.preventDefault();
    e.stopPropagation();
    finish(false);
  } else if (e.key === 'ArrowRight' || e.key === 'PageDown') {
    e.preventDefault();
    if (st.index < st.steps.length - 1) show(st.index + 1);
  } else if (e.key === 'ArrowLeft' || e.key === 'PageUp') {
    e.preventDefault();
    show(st.index - 1);
  } else if (e.key === 'Tab') {
    // El foco no sale de la tarjeta mientras dura el recorrido
    const items = [...st.card.querySelectorAll('button:not([disabled])')];
    if (!items.length) return;
    const at = items.indexOf(document.activeElement);
    e.preventDefault();
    items[(at + (e.shiftKey ? -1 : 1) + items.length) % items.length].focus({ preventScroll: true });
  }
}

function onResize() {
  if (active) paint(active);
}

// completed: llegó al final (true) o lo saltó (false). En los dos casos no vuelve a abrirse solo.
function finish(completed) {
  const st = active;
  if (!st) return;
  active = null;
  window.removeEventListener('keydown', onKey, true);
  window.removeEventListener('resize', onResize);
  const app = appEl();
  if (app) {
    app.style.transform = '';
    setTimeout(() => {
      if (!active) app.style.transformOrigin = '';
    }, ZOOM_MS);
  }
  document.body.classList.remove('tour-on');
  st.el.remove();
  store.setSettings({ tour: { pending: false, done: true, completed: Boolean(completed), at: Date.now() } }).catch((err) => console.warn('[tour] ajustes', err?.message || err));
  if (currentRoute() !== 'home') navigate('home');
  st.lastFocus?.focus?.({ preventScroll: true });
}

async function perfModeAvailable() {
  try {
    return Boolean((await api.invoke('launchmode:status'))?.available);
  } catch {
    return false; // launcher sin el modo Performance
  }
}

export async function start() {
  if (active) return;
  await prepare();
  if (active) return;
  const instances = store.instances || [];
  const instanceId = (instances.find((i) => i.id === store.settings?.selectedInstance) || instances[0])?.id || null;
  const steps = buildSteps({ instanceId, perfMode: await perfModeAvailable() });
  if (active) return;
  const hole = h('div', { class: 'tour-hole is-empty', 'aria-hidden': 'true' });
  const cardEl = h('div', { class: 'tour-card tour-moving', role: 'dialog', 'aria-modal': 'true' });
  const el = h('div', { class: 'tour' }, hole, cardEl);
  active = { el, hole, card: cardEl, steps, index: 0, token: 0, target: null, zoomed: false, lastFocus: document.activeElement };
  document.body.append(el);
  document.body.classList.add('tour-on');
  window.addEventListener('keydown', onKey, true);
  window.addEventListener('resize', onResize);
  show(0);
}

// ---------- Arranque ----------
let waiting = false;
// Lo abre cuando no hay bienvenida ni diálogos. El recorrido de novedades usa la misma espera: si todavía le toca
// aparecer, va primero y este espera a que se cierre.
async function openWhenFree() {
  if (waiting || active) return;
  waiting = true;
  try {
    const { whenFree, shouldShow } = await import('./whatsnew.js');
    for (let tries = 0; tries < 60; tries++) {
      await whenFree();
      if (!shouldShow(store.info?.version, store.settings?.whatsnew?.seen)) break;
      await sleep(1500);
    }
    if (store.settings?.tour?.pending) await start();
  } catch (err) {
    console.warn('[tour]', err?.message || err);
  } finally {
    waiting = false;
  }
}

export async function startAfterWelcome() {
  const info = store.info || {};
  if (info.skipOnboarding || info.devshot) return; // capturas automáticas: nunca se abre solo
  await store.setSettings({ tour: { pending: true } }).catch((err) => console.warn('[tour] ajustes', err?.message || err));
  openWhenFree();
}

let started = false;
export async function startup() {
  if (started) return;
  started = true;
  await prepare();
  try {
    const { registerCommands } = await import('../a11y.js');
    registerCommands(() => [{ id: 'tour.open', title: t('tour.cmdTitle'), sub: t('tour.cmdSub'), group: 'actions', icon: 'compass', keywords: t('tour.cmdKeywords'), run: () => start() }]);
  } catch (err) {
    console.warn('[tour] paleta', err?.message || err);
  }
  registerSettingsCard('general', () =>
    card(
      { title: t('tour.cardTitle'), iconName: 'compass', sub: t('tour.cardSub'), anchor: 'tour' },
      h('div', { class: 'row wrap' }, h('button', { type: 'button', class: 'btn', onclick: () => start() }, icon('play'), t('tour.cardBtn'))),
    ),
  );
  const info = store.info || {};
  // Quedó pendiente de una sesión anterior (el launcher se cerró antes de que apareciera)
  if (store.settings?.onboarded && store.settings?.tour?.pending && !info.skipOnboarding && !info.devshot) openWhenFree();
}
