// Modo Performance: el launcher nativo y liviano que comparte cuentas, instancias y carpeta de datos con este
// (modules/launchmode.js). Suma una tarjeta a Ajustes > General, que solo se ve si el binario viene con esta
// instalación y arranca, y muestra el aviso que deja el arranque: el modo Performance no pudo abrirse, o se abrió
// este modo para buscar actualizaciones.
// Cambiar de modo cierra este launcher y abre el otro. Contrato: startup().
import { h, icon, confirmDialog, fail, toast, setBusy } from '../ui.js';
import { api } from '../store.js';
import { t, loadNs } from '../i18n.js';
import { registerSettingsCard } from '../settings-cards.js';
import { card, iconList } from '../pages/settings/shared.js';

// Aviso que dejó el arranque -> [clave de los textos, tipo de aviso]. updateCheck no es un error: el launcher abrió
// en este modo, aunque el preferido es Performance, para que el actualizador pueda correr.
const NOTICES = { perfFailed: ['noticePerfFailed', 'bad'], handoverFailed: ['noticeHandoverFailed', 'bad'], updateCheck: ['noticeUpdateCheck', 'info'] };

let started = false;

export async function startup() {
  if (started) return;
  started = true;
  await loadNs('launchmode').catch(() => {});
  registerSettingsCard('general', (ctx) => modeCard(ctx));
  try {
    const [key, type] = NOTICES[await api.invoke('launchmode:notice')] || [];
    if (key) toast(type, t(`launchmode.${key}Title`), t(`launchmode.${key}Text`), 9000);
  } catch {
    /* launcher sin el módulo: sin aviso */
  }
}

async function switchMode(btn) {
  const go = await confirmDialog(t('launchmode.confirmTitle'), t('launchmode.confirmText'), { okText: t('launchmode.confirmOk') });
  if (!go) return;
  setBusy(btn);
  try {
    await api.invoke('launchmode:switch'); // si sale bien, el launcher se cierra
  } catch (err) {
    setBusy(btn, false);
    fail(t('launchmode.switchFailed'), err);
  }
}

// La tarjeta nace oculta y aparece cuando el proceso principal confirma que el binario está disponible.
function modeCard(ctx) {
  const btn = h('button', { type: 'button', class: 'btn primary', onclick: () => switchMode(btn) }, icon('zap'), t('launchmode.switchBtn'));
  const el = card(
    { title: t('launchmode.cardTitle'), iconName: 'zap', sub: t('launchmode.cardSub'), anchor: 'mode' },
    iconList([
      ['rocket', t('launchmode.pointPlay')],
      ['layers', t('launchmode.pointShared')],
      ['arrowLeft', t('launchmode.pointBack')],
    ]),
    h('p', { class: 'cfg-text small muted' }, t('launchmode.cardNote')),
    h('div', { class: 'row wrap' }, btn),
  );
  el.hidden = true;
  api
    .invoke('launchmode:status')
    .then((st) => {
      if (ctx.alive() && st?.available) el.hidden = false;
    })
    .catch(() => {});
  return el;
}
