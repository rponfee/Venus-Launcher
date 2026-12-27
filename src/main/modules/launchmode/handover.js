'use strict';
// Traspaso del modo Calidad al modo Performance (native/docs/protocolo-modos.md §2, §3.1 y §5.5): cómo se anota el
// ejecutable de Calidad, la línea de comandos del binario nativo, el entorno que hereda y el lanzamiento desacoplado.
const path = require('path');
const childProcess = require('child_process');

// Ejecutable con el que el modo Performance vuelve a abrir este launcher (mismo criterio que registerProtocol de
// modules/deeplink.js). En desarrollo es el binario de Electron más la carpeta del proyecto.
function qualityTarget({ env = process.env, execPath = process.execPath, defaultApp = Boolean(process.defaultApp), appPath = '' } = {}) {
  if (defaultApp) return { exec: execPath, args: [path.resolve(appPath)] };
  // AppImage: el archivo .AppImage, no la ruta dentro del montaje temporal. Portable de Windows: el .exe portable,
  // no la copia que se extrae y se borra al cerrar.
  if (env.APPIMAGE) return { exec: env.APPIMAGE, args: [] };
  if (env.PORTABLE_EXECUTABLE_FILE) return { exec: env.PORTABLE_EXECUTABLE_FILE, args: [] };
  return { exec: execPath, args: [] };
}

// "authHelper" se declara solo donde la salida estándar llega por un pipe: el portable de Windows pasa por un
// lanzador que extrae la app, y mientras no se compruebe que la deja pasar no lo declara (§1.6).
function qualityCapabilities({ env = process.env } = {}) {
  return env.PORTABLE_EXECUTABLE_FILE ? ['handover'] : ['authHelper', 'handover'];
}

// play: "jugar liberando memoria" (§3.8). El modo Performance abre esa instancia apenas entra y, al terminar la
// partida, vuelve a abrir este launcher.
function performanceArgs({ dataDir, quality, waitPid, lang, play = null }) {
  return [
    `--data-dir=${path.resolve(dataDir)}`,
    `--quality-exec=${quality.exec}`,
    ...quality.args.map((arg) => `--quality-arg=${arg}`),
    `--wait-pid=${waitPid}`,
    `--lang=${lang}`,
    ...(play ? [`--play=${play}`, '--return-quality'] : []),
  ];
}

// Entorno para los procesos nativos. Desde un AppImage se quitan los restos del montaje (APPDIR, OWD, ARGV0 y las
// entradas que apuntan adentro en PATH, LD_LIBRARY_PATH, XDG_DATA_DIRS, GSETTINGS_SCHEMA_DIR...): el montaje
// desaparece cuando Electron sale. APPIMAGE se conserva, porque sirve para volver a abrir el modo Calidad.
function cleanEnv(env = process.env) {
  const out = { ...env };
  const mount = env.APPIMAGE && env.APPDIR ? String(env.APPDIR).replace(/\/+$/, '') : '';
  if (!mount) return out;
  const inside = (entry) => entry === mount || entry.startsWith(`${mount}/`);
  for (const key of ['APPDIR', 'OWD', 'ARGV0']) delete out[key];
  for (const [key, value] of Object.entries(out)) {
    if (key === 'APPIMAGE' || typeof value !== 'string' || !value.includes(mount)) continue;
    const kept = value.split(':').filter((entry) => !inside(entry));
    if (kept.length) out[key] = kept.join(':');
    else delete out[key];
  }
  return out;
}

// Lanza el binario desacoplado. `child.pid` ya dice si el proceso nació; `started` se resuelve con el evento
// 'spawn' y se rechaza con 'error' (no arrancó: el modo Calidad sigue abierto).
function spawnPerformance(bin, args, { env = process.env, cwd, spawn = childProcess.spawn } = {}) {
  const child = spawn(bin, args, { detached: true, stdio: 'ignore', env: cleanEnv(env), cwd });
  const started = new Promise((resolve, reject) => {
    child.once('spawn', resolve);
    child.once('error', reject);
  });
  started.catch(() => {}); // quien solo mira child.pid no deja un rechazo sin atender
  child.unref();
  return { child, started };
}

module.exports = { qualityTarget, qualityCapabilities, performanceArgs, cleanEnv, spawnPerformance };
