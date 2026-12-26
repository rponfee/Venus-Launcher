'use strict';
// Modo Performance: el launcher nativo (Rust) que comparte la carpeta de datos, las cuentas y las instancias con
// este (modo Calidad). Nunca están los dos abiertos a la vez: cambiar de modo es arrancar al otro y salir.
// Especificación: native/docs/protocolo-modos.md. Lo que pasa antes de abrir la ventana (ayudante de cuentas
// --venus-auth, espera de --wait-pid, redirección al modo preferido) está en ./launchmode/boot.js, que llama main.js.
//
// Acá, con el launcher ya abierto: se anota en data/launchmode.json cómo volver a abrirlo (sección `quality`,
// con pid: null recién cuando el launcher termina de cerrarse) y se atienden los canales:
//  launchmode:status() -> { available, mode: 'quality', reason }   reason: null | missing | copyFailed | noexec |
//      selfcheck | protocol | disabled. La primera vez comprueba que el binario arranca (y lo copia a <datos>/bin
//      cuando la app corre desde un AppImage o desde el portable de Windows).
//  launchmode:switch() -> true y el launcher se cierra. Errores (err.code): busy (hay un juego, un servidor o una
//      tarea en curso), unavailable (no hay binario), spawnFailed (no arrancó: se sigue en modo Calidad).
//  launchmode:playLight(instanceId) -> true y el launcher se cierra: el modo Performance abre esa instancia y, al
//      terminar la partida, vuelve a abrir este ("Al iniciar el juego: pasar al modo Performance"). false: no se
//      pudo (otra partida o descarga en curso, sin binario, o instancia que ese modo no abre) y no se tocó nada.
//  launchmode:notice() -> 'perfFailed' | 'handoverFailed' | 'updateCheck' | null   aviso que dejó el arranque (una
//      sola vez). updateCheck: se abrió este modo, aunque el preferido es Performance, para buscar actualizaciones.
// En las capturas de desarrollo (VENUS_DEVSHOT) no se escribe nada y el modo figura como no disponible.
const fs = require('fs');
const path = require('path');
const { execFile } = require('child_process');
const paths = require('../core/paths');
const i18n = require('../core/i18n');
const boot = require('./launchmode/boot');
const binary = require('./launchmode/binary');
const handover = require('./launchmode/handover');
const { createController } = require('./launchmode/controller');

function isBusy() {
  const games = Object.values(require('../core/game').status()).some((g) => !g?.quiet);
  return games || require('../core/servers').hasRunning() || require('../core/tasks').list().length > 0;
}

// La línea de comandos `venus` viaja al lado del binario de la ventana (con el mismo sufijo de versión en la copia
// estable). Se le pregunta, sin abrir nada, si puede lanzar esa instancia: así un "Jugar" nunca termina en una
// ventana del modo Performance con un error.
function cliFor(guiPath) {
  const file = path.basename(guiPath).replace(/^venus-performance/, 'venus');
  return path.join(path.dirname(guiPath), file);
}

function canPlay(found, instanceId, dataDir) {
  const cli = cliFor(found.path);
  if (!fs.existsSync(cli)) return Promise.resolve(false);
  return new Promise((resolve) => {
    execFile(cli, ['play', instanceId, '--dry-run', '--json', `--data-dir=${dataDir}`], { timeout: 8000, windowsHide: true, env: handover.cleanEnv(process.env) }, (err) => resolve(!err));
  });
}

function register({ app, handle }) {
  const dataDir = paths.root();
  const appPath = app.getAppPath();
  const controller = createController({
    dataDir,
    version: app.getVersion(),
    quality: handover.qualityTarget({ appPath }),
    capabilities: handover.qualityCapabilities(),
    disabled: Boolean(process.env.VENUS_DEVSHOT),
    notice: boot.result().notice || null,
    resolveBinary: () => binary.resolve({ isPackaged: app.isPackaged, resourcesPath: process.resourcesPath, appPath, dataDir }),
    isBusy,
    canPlay: (found, instanceId) => canPlay(found, instanceId, dataDir),
    getLanguage: i18n.getLanguage,
    quit: () => app.quit(),
    t: i18n.t,
  });

  try {
    controller.announce();
  } catch (err) {
    console.warn('[launchmode] no se pudo escribir launchmode.json:', err?.message || err);
  }
  // quality.pid vuelve a null al final del cierre ('will-quit'), no al empezarlo: los ganchos de salida corren al
  // principio y el launcher puede seguir vivo hasta 44 s guardando los servidores. Mientras viva, el modo
  // Performance tiene que seguir viéndolo abierto.
  app.once('will-quit', () => {
    try {
      controller.retire();
    } catch (err) {
      console.warn('[launchmode] no se pudo escribir launchmode.json:', err?.message || err);
    }
  });

  handle('launchmode:status', () => controller.status());
  handle('launchmode:switch', () => controller.switchMode());
  handle('launchmode:playLight', (instanceId) => controller.playLight(instanceId));
  handle('launchmode:notice', () => controller.takeNotice());
}

module.exports = { register };
