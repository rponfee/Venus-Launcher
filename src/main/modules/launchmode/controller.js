'use strict';
// Lógica del módulo launchmode con el modo Calidad ya abierto (native/docs/protocolo-modos.md §3.6 y §4.2).
// No requiere Electron: se prueba con una carpeta temporal y dependencias simuladas.
const state = require('./state');
const handover = require('./handover');

function createController({
  dataDir,
  version,
  quality,
  capabilities,
  disabled = false,
  notice = null,
  pid = process.pid,
  now = Date.now,
  env = process.env,
  resolveBinary,
  isBusy = () => false,
  canPlay = async () => true,
  getLanguage = () => 'es',
  spawn,
  quit = () => {},
  t = (key) => key,
}) {
  let pendingNotice = notice;
  let binary = null; // resultado bueno ya comprobado
  let resolving = null;

  const fail = (code, key) => Object.assign(new Error(t(`launchmode.${key}`)), { code });

  // Una sola comprobación a la vez; lo que salió bien se recuerda, lo que falló se vuelve a probar.
  function findBinary() {
    if (binary) return Promise.resolve(binary);
    if (!resolving) {
      resolving = Promise.resolve()
        .then(resolveBinary)
        .then((found) => {
          if (found.available) {
            binary = found;
            try {
              state.patch(dataDir, (raw) => state.assignSection(raw, 'performance', { exec: found.path, version: found.version }));
            } catch (err) {
              console.warn('[launchmode] no se pudo escribir launchmode.json:', err?.message || err);
            }
          }
          return found;
        })
        .finally(() => {
          resolving = null;
        });
    }
    return resolving;
  }

  // En cada arranque normal: sección `quality` (cómo volver a abrir este launcher y qué entiende).
  function announce() {
    if (disabled) return false;
    return state.patch(dataDir, (raw) => {
      state.assignSection(raw, 'quality', { exec: quality.exec, args: quality.args, version, pid, startedAt: now(), capabilities });
    });
  }

  // Al salir: quality.pid = null (solo si el anotado es este proceso).
  function retire() {
    if (disabled || state.read(dataDir).quality.pid !== pid) return false;
    return state.patch(dataDir, (raw) => state.assignSection(raw, 'quality', { pid: null }));
  }

  async function status() {
    const unavailable = (reason) => ({ available: false, mode: 'quality', reason });
    if (disabled) return unavailable('disabled');
    if (state.read(dataDir).protocol > state.PROTOCOL) return unavailable('protocol');
    try {
      const found = await findBinary();
      return { available: found.available, mode: 'quality', reason: found.reason };
    } catch (err) {
      console.warn('[launchmode] binario:', err?.message || err);
      return unavailable('copyFailed');
    }
  }

  // Cambia al modo Performance: anota la preferencia y el traspaso, lanza el binario y cierra el launcher.
  async function switchMode() {
    if (isBusy()) throw fail('busy', 'errBusy');
    if (!(await status()).available) throw fail('unavailable', 'errUnavailable');
    const before = state.read(dataDir);
    try {
      state.patch(dataDir, (raw) => {
        raw.preferred = 'performance';
        raw.handover = { to: 'performance', at: now(), fromPid: pid };
      });
      const args = handover.performanceArgs({ dataDir, quality, waitPid: pid, lang: getLanguage() });
      await handover.spawnPerformance(binary.path, args, { env, cwd: dataDir, spawn }).started;
    } catch (err) {
      console.warn('[launchmode] no se pudo abrir el modo Performance:', err?.message || err);
      binary = null; // la próxima vez se comprueba de nuevo
      try {
        state.patch(dataDir, (raw) => {
          raw.preferred = before.preferred;
          raw.handover = before.handover;
        });
      } catch {
        /* quedó anotado: el arranque siguiente lo corrige (protocolo §4.3) */
      }
      throw fail('spawnFailed', 'errSpawnFailed');
    }
    setImmediate(quit);
    return true;
  }

  // Jugar liberando memoria (protocolo §3.8): el modo Performance abre esa instancia y este launcher se cierra; al
  // terminar la partida el modo Performance lo vuelve a abrir. No cambia el modo preferido. Devuelve false, sin
  // tocar nada, cuando no se puede (hay otra partida o una descarga, no está el binario, o el modo Performance no
  // puede abrir esa instancia): quien llama lanza el juego de la forma habitual.
  async function playLight(instanceId) {
    if (typeof instanceId !== 'string' || !instanceId || instanceId.startsWith('-') || isBusy()) return false;
    if (!(await status()).available) return false;
    if (!(await Promise.resolve(canPlay(binary, instanceId)).catch(() => false))) return false;
    const before = state.read(dataDir);
    try {
      state.patch(dataDir, (raw) => {
        raw.handover = { to: 'performance', at: now(), fromPid: pid, play: instanceId };
      });
      const args = handover.performanceArgs({ dataDir, quality, waitPid: pid, lang: getLanguage(), play: instanceId });
      await handover.spawnPerformance(binary.path, args, { env, cwd: dataDir, spawn }).started;
    } catch (err) {
      console.warn('[launchmode] no se pudo jugar desde el modo Performance:', err?.message || err);
      binary = null;
      try {
        state.patch(dataDir, (raw) => {
          raw.handover = before.handover;
        });
      } catch {
        /* quedó anotado: el arranque siguiente lo corrige (protocolo §4.3) */
      }
      return false;
    }
    setImmediate(quit);
    return true;
  }

  // Aviso que dejó el arranque (perfFailed | handoverFailed): se entrega una sola vez.
  function takeNotice() {
    const value = pendingNotice;
    pendingNotice = null;
    return value;
  }

  return { announce, retire, status, switchMode, playLight, takeNotice };
}

module.exports = { createController };
