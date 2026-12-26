// Claude y ChatGPT (MCP): tarjeta de Ajustes > Inteligencia artificial para usar las instancias de Venus desde el
// Claude o el ChatGPT de la persona (modules/mcplink.js). Detecta qué programas hay en la PC y con qué plan, los
// conecta con un botón y muestra el comando para hacerlo a mano en Linux, macOS y Windows. Contrato: startup().
import { h, icon, mount, copyText, fail, ok, setBusy, ensureCss } from '../ui.js';
import { api } from '../store.js';
import { t, loadNs } from '../i18n.js';
import { registerSettingsCard } from '../settings-cards.js';
import { card, iconList, note } from '../pages/settings/shared.js';

const T = (key, vars) => t(`mcplink.${key}`, vars);
const CLIENTS = ['claude', 'desktop', 'codex'];
const SYSTEMS = [
  ['linux', 'Linux'],
  ['darwin', 'macOS'],
  ['win32', 'Windows'],
];

let started = false;
export async function startup() {
  if (started) return;
  started = true;
  await loadNs('mcplink').catch(() => {});
  registerSettingsCard('ai', (ctx) => linkCard(ctx));
}

// "max" -> "Max"; un nombre de plan desconocido se muestra tal cual, sin inventar.
const planLabel = (plan) => String(plan).replace(/^[a-z]/, (c) => c.toUpperCase());

function stateText(id, c) {
  if (!c.installed) return T('notInstalled');
  if (id === 'desktop') return T('detected');
  if (c.loggedIn === false) return T('noSession');
  if (c.plan) return T('detectedPlan', { plan: planLabel(c.plan) });
  return T(c.method === 'apiKey' ? 'detectedApiKey' : 'detected');
}

function linkCard(ctx) {
  ensureCss('features/mcplink');
  const body = h('div', { class: 'mcl-body' }, h('div', { class: 'small muted' }, t('common.loading')));
  let system = null;
  let status = null;

  async function load(refresh = false) {
    try {
      status = await api.invoke('mcplink:status', { refresh });
    } catch {
      status = null; // launcher sin el módulo
    }
    if (!ctx.alive()) return;
    if (!status) {
      el.hidden = true;
      return;
    }
    if (!system) system = status.platform;
    draw();
  }

  async function toggle(id, btn) {
    const c = status.clients[id];
    setBusy(btn);
    let r;
    try {
      r = await api.invoke(c.connected ? 'mcplink:disconnect' : 'mcplink:connect', id);
    } catch (err) {
      r = { ok: false, error: 'failed', detail: err?.message };
    }
    if (!ctx.alive()) return;
    setBusy(btn, false);
    if (!r?.ok) {
      const key = ['notInstalled', 'invalid'].includes(r?.error) ? `err_${r.error}` : r?.error === 'unavailable' ? 'unavailable' : 'err_failed';
      fail(T('errTitle'), T(key));
      return;
    }
    const name = T(`name_${id}`);
    if (c.connected) ok(T('disconnectedOk', { name }));
    else ok(T('connectedOk', { name }), id === 'claude' ? '' : T('restartHint', { name }));
    status = r.status || status;
    draw();
  }

  function clientRow(id) {
    const c = status.clients[id];
    const can = status.available && c.installed;
    const btn = h('button', { type: 'button', class: c.connected ? 'btn sm ghost' : 'btn sm primary', disabled: !can && !c.connected, onclick: () => toggle(id, btn) }, c.connected ? T('disconnect') : T('connect'));
    return h(
      'div',
      { class: 'toggle-row mcl-client' },
      h('div', { class: 'tr-text' }, h('div', { class: 'tr-title' }, T(`name_${id}`)), h('div', { class: 'tr-sub' }, stateText(id, c))),
      c.connected ? h('span', { class: 'badge good' }, icon('check'), T('connected')) : null,
      btn,
    );
  }

  function commandRow(label, text, { block = false } = {}) {
    return h(
      'div',
      { class: 'mcl-cmd' },
      h('div', { class: 'mcl-cmd-head' }, h('span', { class: 'mcl-cmd-label' }, label), h('button', { type: 'button', class: 'btn sm ghost', onclick: () => copyText(text, T('copied')) }, icon('copy'), T('copy'))),
      h(block ? 'pre' : 'code', { class: 'mcl-code selectable' }, text),
    );
  }

  function draw() {
    const cmd = status.commands[system] || status.commands[status.platform];
    mount(
      body,
      status.available ? null : note('warn', 'alert', T('unavailable')),
      h('div', { class: 'mcl-title' }, T('clientsTitle')),
      h('div', { class: 'mcl-clients' }, CLIENTS.map(clientRow)),
      h('div', { class: 'row wrap' }, h('button', { type: 'button', class: 'btn sm', onclick: (e) => refresh(e.currentTarget) }, icon('refresh'), T('refresh'))),
      h('div', { class: 'mcl-title' }, T('commandsTitle')),
      h('p', { class: 'cfg-text small muted' }, T('commandsSub')),
      h(
        'div',
        { class: 'segmented', role: 'group', 'aria-label': T('commandsTitle') },
        SYSTEMS.map(([id, label]) =>
          h(
            'button',
            {
              type: 'button',
              class: system === id ? 'active' : '',
              'aria-pressed': String(system === id),
              onclick: () => {
                system = id;
                draw();
              },
            },
            label,
          ),
        ),
      ),
      commandRow(T('name_claude'), cmd.claude),
      commandRow(T('name_codex'), cmd.codex),
      commandRow(T('desktopFileLabel', { file: cmd.desktopFile }), cmd.desktopJson, { block: true }),
      h('p', { class: 'cfg-text small muted' }, T('webNote')),
    );
  }

  async function refresh(btn) {
    setBusy(btn);
    await load(true);
    if (btn.isConnected) setBusy(btn, false);
  }

  const el = card(
    { title: T('cardTitle'), iconName: 'link', sub: T('cardSub'), anchor: 'mcp' },
    iconList([
      ['home', T('pointLocal')],
      ['check', T('pointSafe')],
      ['info', T('pointAsk')],
    ]),
    body,
  );
  load();
  return el;
}
