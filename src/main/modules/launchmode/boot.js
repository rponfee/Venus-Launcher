'use strict';
// Arranque del modo Calidad según el cambio de modo (native/docs/protocolo-modos.md §3.6). main.js lo llama antes
// de cargar los módulos y de pedir el candado de instancia única. decide() resuelve qué hacer, sin Electron:
//   helper    vino --venus-auth: corre el ayudante de cuentas sin ventana (./authhelper.js) y nada más
//   blocked   el modo Performance está abierto sobre esta carpeta: se avisa con un cuadro del sistema y se sale
//   exit      el modo Performance está abierto y no hay nada que avisar (otra copia acaba de pasarle el control, o
//             se le pidió a su ventana que se muestre): se sale
//   handover  el modo preferido es Performance y el binario arrancó: se sale cuando nació el proceso
//   deferred  (macOS) el modo preferido es Performance, pero un enlace venus:// llega por el evento open-url y no
//             por argv: el traspaso (`launch`) queda para cuando la app esté lista y se sepa si vino un enlace
//   normal    arranque de siempre; `notice` dice si hay que avisar algo (perfFailed | handoverFailed | updateCheck)
// Todo es bloqueante a propósito: lo que registran los módulos en preReady tiene que pasar antes de que Electron
// esté listo, y acá todavía no hay ninguna ventana.
const fs = require('fs');
const path = require('path');
const state = require('./state');
const procs = require('./procs');
const binary = require('./binary');
const handover = require('./handover');
const { parseArgs } = require('./args');

const WAIT_PID_MS = 15000; // --wait-pid: lo que se espera al modo Performance que nos abrió
// Margen para que el modo Performance, recién lanzado por otra copia, llegue a anotarse: evita que dos aperturas
// seguidas del launcher (doble clic) den por fallado un traspaso que está en curso.
const HANDOVER_GRACE_MS = 10000;
// Lo que se espera a que termine de cerrarse la copia que hizo el traspaso: sus ganchos de salida tienen 4 s y
// los servidores hasta 40 s para guardar (main.js, before-quit).
const HANDOVER_EXIT_MS = 45000;
// Quien prefiere el modo Performance no abre nunca este launcher, que es el que busca e instala las
// actualizaciones (también las del binario de Performance). Pasado este tiempo sin abrirlo, se abre una vez acá.
const UPDATE_CHECK_MS = 7 * 24 * 60 * 60 * 1000;
// macOS: margen, con la app ya lista, para que llegue el open-url del enlace que la abrió.
const OPEN_URL_GRACE_MS = 150;

function readSettings(dataDir) {
  try {
    const data = JSON.parse(fs.readFileSync(path.join(dataDir, 'data', 'settings.json'), 'utf8'));
    return data && typeof data === 'object' && !Array.isArray(data) ? data : {};
  } catch {
    return {}; // sin ajustes todavía
  }
}

function readLanguage(dataDir) {
  const lang = readSettings(dataDir).language;
  return typeof lang === 'string' && lang ? lang : 'es';
}

// privacy.autoUpdates como lo ve el actualizador (core/settings.js): activado salvo que se haya guardado otra cosa.
function readAutoUpdates(dataDir) {
  const privacy = readSettings(dataDir).privacy;
  return !(privacy && typeof privacy === 'object' && 'autoUpdates' in privacy) || privacy.autoUpdates === true;
}

// Escritura que no corta el arranque: sin poder anotar, se sigue en modo Calidad.
function tryPatch(dataDir, change) {
  try {
    return state.patch(dataDir, change);
  } catch (err) {
    console.warn('[launchmode] no se pudo escribir launchmode.json:', err?.message || err);
    return false;
  }
}

function decide({
  argv,
  dataDir,
  disabled = false,
  smoke = false,
  defer = false,
  autoUpdates = false,
  pid = process.pid,
  now = Date.now,
  isProgram = procs.isProgram,
  waitSync = procs.waitSync,
  raise = procs.requestRaise,
  resolveBinary,
  quality,
  spawn,
  env = process.env,
}) {
  const args = parseArgs(argv);
  if (args.auth) return { mode: 'helper', authId: args.authId };
  // Capturas de desarrollo: varias copias a la vez sobre la carpeta real, sin tocar el estado compartido.
  if (disabled) return { mode: 'normal', notice: null };

  const perfAlive = () => {
    const perfPid = state.read(dataDir).performance.pid;
    return perfPid !== pid && isProgram(perfPid, procs.isPerformanceName);
  };
  const qualityAlive = (other) => other !== pid && isProgram(other, procs.isQualityName);
  // El modo Performance está abierto. Si su ventana atiende el pedido de mostrarse (capacidad "raise": estaba oculta
  // por una partida o la cerraron con el juego abierto) se la trae al frente y esta copia sale sin avisar. Si no, o
  // si esta copia traía un enlace o un acceso directo que así se pierde, queda el cuadro del sistema.
  const blocked = () => {
    const perf = state.read(dataDir).performance;
    const asked = !args.direct && Array.isArray(perf.capabilities) && perf.capabilities.includes('raise') && raise(perf.pid);
    return { mode: asked ? 'exit' : 'blocked' };
  };
  if (args.waitPid) waitSync(() => !isProgram(args.waitPid, procs.isPerformanceName), WAIT_PID_MS);
  if (perfAlive()) return blocked();

  let st = state.read(dataDir);
  let notice = args.perfFailed ? 'perfFailed' : null;
  const lastOpened = Number(st.quality.startedAt) || 0;
  let pending = false;

  // Para no quedar encerrado en el modo Performance (§4.3): si un traspaso quedó sin confirmar y el modo
  // Performance no está abierto, falló. Se vuelve a preferir el modo Calidad y se avisa.
  if (st.handover) {
    const from = st.handover.fromPid;
    // La copia que hizo el traspaso todavía se está cerrando: se la espera. Mientras viva tiene el candado de
    // instancia única (esta copia no podría abrir) y el modo Performance que lanzó todavía no arrancó.
    if (qualityAlive(from)) waitSync(() => !qualityAlive(from), HANDOVER_EXIT_MS);
    if (qualityAlive(from)) {
      pending = true; // sigue ahí: no se redirige ni se toca el traspaso
    } else {
      const at = Number(st.handover.at) || 0;
      const ranAndLeft = Number(st.performance.startedAt) >= at; // llegó a anotarse y ya no está
      const left = at + HANDOVER_GRACE_MS - now();
      if (!args.quality && !ranAndLeft && left > 0 && waitSync(perfAlive, left)) return args.direct ? { mode: 'blocked' } : { mode: 'exit' };
      tryPatch(dataDir, (raw) => {
        raw.preferred = 'quality';
        raw.handover = null;
      });
      notice = notice || 'handoverFailed';
      st = state.read(dataDir);
    }
  }

  if (args.quality && st.preferred !== 'quality') {
    tryPatch(dataDir, (raw) => {
      raw.preferred = 'quality';
    });
    st = state.read(dataDir);
  }

  // Otra copia del modo Calidad ya está abierta: esta le pasa sus argumentos (instancia única) y no redirige. Se
  // mira recién acá: la que hizo el traspaso pudo terminar de cerrarse durante la espera de arriba.
  const otherQuality = qualityAlive(st.quality.pid);
  const redirect = st.preferred === 'performance' && st.protocol <= state.PROTOCOL && !args.quality && !args.direct && !smoke && !otherQuality && !pending;
  if (redirect && autoUpdates && lastOpened > 0 && now() - lastOpened > UPDATE_CHECK_MS) {
    // Sin tocar `preferred`: la próxima apertura vuelve al modo Performance.
    notice = notice || 'updateCheck';
  } else if (redirect) {
    const bin = resolveBinary();
    if (bin.available) {
      // Anota el traspaso y lanza el binario. Devuelve la promesa de que nació el proceso, o null si no arrancó.
      const launch = () => {
        const marked = tryPatch(dataDir, (raw) => {
          raw.handover = { to: 'performance', at: now(), fromPid: pid };
          state.assignSection(raw, 'performance', { exec: bin.path, version: bin.version });
        });
        if (!marked) return null;
        const cmd = handover.performanceArgs({ dataDir, quality, waitPid: pid, lang: readLanguage(dataDir) });
        let launched = null;
        try {
          launched = handover.spawnPerformance(bin.path, cmd, { env, cwd: dataDir, spawn });
        } catch {
          launched = null;
        }
        if (launched?.child.pid) return launched.started;
        tryPatch(dataDir, (raw) => {
          raw.handover = null;
        });
        return null;
      };
      if (defer) return { mode: 'deferred', launch };
      const started = launch();
      if (started) return { mode: 'handover', started };
    }
  }

  // Exclusión entre modos (§3.4): publicar primero y volver a mirar. El modo Performance hace lo mismo del otro
  // lado, así que si los dos arrancan casi juntos al menos uno ve al otro y se retira. Con otra copia del modo
  // Calidad abierta (o todavía cerrándose) no se anota nada: esta le pasa sus argumentos y sale, y el PID anotado
  // tiene que seguir siendo el de la que queda.
  if (!otherQuality && !pending) {
    tryPatch(dataDir, (raw) => state.assignSection(raw, 'quality', { pid, startedAt: now() }));
    if (perfAlive()) {
      tryPatch(dataDir, (raw) => {
        if (raw.quality?.pid === pid) state.assignSection(raw, 'quality', { pid: null });
      });
      return blocked();
    }
  }
  return { mode: 'normal', notice };
}

let last = { mode: 'normal', notice: null };

// Lo que decidió este arranque (lo lee modules/launchmode.js para el aviso de la interfaz).
function result() {
  return last;
}

// macOS, modo `deferred`: con la app lista (y un margen para que llegue el open-url) se sabe si la abrió un enlace.
// Con enlace no se redirige (§4.3): se vuelve a lanzar este mismo ejecutable con el enlace como argumento, que es
// donde lo busca modules/deeplink.js. Sin enlace se hace el traspaso; si el binario no arranca, se vuelve a lanzar
// en modo Calidad con el aviso. `relaunch(args)` reinicia con esos argumentos de más y `exit()` termina el proceso.
function runDeferred({ whenReady, wait, getUrl, launch, relaunch, exit }) {
  return whenReady()
    .then(wait)
    .then(() => {
      const url = getUrl();
      if (url) return relaunch([url]);
      const started = launch();
      if (!started) return relaunch(['--quality', '--perf-failed']);
      return started.then(exit, exit);
    })
    .catch(exit);
}

// Punto de entrada de main.js. Devuelve el modo; si no es 'normal', el arranque de siempre no tiene que correr.
function start({ app, safeStorage, resolveDataDir, devshot = false, smoke = false }) {
  const args = parseArgs(process.argv);
  if (args.auth) {
    last = { mode: 'helper', authId: args.authId };
    require('./authhelper').run({ app, safeStorage, resolveDataDir, id: args.authId });
    return last.mode;
  }
  const dataDir = resolveDataDir();
  const appPath = app.getAppPath();
  // macOS no pasa un enlace venus:// por argv: avisa con open-url, a veces antes de que la app esté lista.
  const darwin = process.platform === 'darwin';
  let openedUrl = null;
  if (darwin) {
    app.on('open-url', (_event, url) => {
      if (!openedUrl && typeof url === 'string') openedUrl = url;
    });
  }
  try {
    last = decide({
      argv: process.argv,
      dataDir,
      disabled: devshot,
      smoke,
      defer: darwin,
      autoUpdates: readAutoUpdates(dataDir),
      quality: handover.qualityTarget({ appPath }),
      resolveBinary: () => binary.resolveSync({ isPackaged: app.isPackaged, resourcesPath: process.resourcesPath, appPath, dataDir }),
    });
  } catch (err) {
    console.warn('[launchmode] arranque:', err?.message || err);
    last = { mode: 'normal', notice: null };
  }
  if (last.mode === 'exit') app.exit(0);
  else if (last.mode === 'handover') last.started.then(() => app.exit(0), () => app.exit(0));
  else if (last.mode === 'deferred') {
    runDeferred({
      whenReady: () => app.whenReady(),
      wait: () => new Promise((resolve) => setTimeout(resolve, OPEN_URL_GRACE_MS)),
      getUrl: () => openedUrl,
      launch: last.launch,
      relaunch: (extra) => {
        app.relaunch({ args: [...process.argv.slice(1), ...extra] });
        app.exit(0);
      },
      exit: () => app.exit(0),
    });
  } else if (last.mode === 'blocked') {
    app.whenReady().then(() => {
      try {
        const { dialog } = require('electron');
        const i18n = require('../../core/i18n');
        i18n.setLanguage(readLanguage(dataDir));
        dialog.showMessageBoxSync({
          type: 'info',
          title: 'Venus Launcher',
          message: i18n.t('launchmode.perfOpenTitle'),
          detail: i18n.t('launchmode.perfOpenText'),
          buttons: [i18n.t('launchmode.perfOpenOk')],
        });
      } finally {
        app.exit(0);
      }
    });
  }
  return last.mode;
}

module.exports = { decide, start, runDeferred, result, readLanguage, readAutoUpdates, WAIT_PID_MS, HANDOVER_GRACE_MS, HANDOVER_EXIT_MS, UPDATE_CHECK_MS };
