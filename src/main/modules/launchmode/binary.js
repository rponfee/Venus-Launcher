'use strict';
// Binario del modo Performance (native/docs/protocolo-modos.md §5.2 a §5.4): dónde viaja con la app, la copia
// estable que hace falta cuando no puede ejecutarse desde donde viaja (AppImage, portable de Windows y Windows
// instalado) y la comprobación de que arranca (--selfcheck, sin ventana).
//
// resolve(opts) y resolveSync(opts) -> { available, path, version, reason }
//   reason: missing (no hay binario o manifiesto) | copyFailed | noexec | selfcheck | protocol
const fs = require('fs');
const os = require('os');
const path = require('path');
const crypto = require('crypto');
const childProcess = require('child_process');
const { PROTOCOL } = require('./state');
const { cleanEnv } = require('./handover');

const GUI = 'venus-performance';
const CLI = 'venus';
const MANIFEST = 'perf-manifest.json';
const SELFCHECK_TIMEOUT = 5000;
const SELFCHECK_LINE = /^VENUS-PERF OK (\S+) protocol=(\d+)$/;

const exeName = (base, platform) => (platform === 'win32' ? `${base}.exe` : base);

function isFile(p) {
  try {
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
}

// Carpeta donde viaja el binario: junto a app.asar en la app empaquetada, o la compilación de release en desarrollo.
function sourceDir({ isPackaged, resourcesPath, appPath }) {
  return isPackaged ? path.join(resourcesPath, 'perf') : path.join(appPath, 'native', 'target', 'release');
}

// El montaje del AppImage y la carpeta temporal del portable se van cuando Electron sale. En Windows instalado
// (NSIS) la carpeta perdura, pero el instalador busca y termina todo proceso cuya ruta empiece con la carpeta de
// instalación: una actualización ya descargada se instala al cerrar el launcher (o sea, justo al cambiar de modo) y
// mataría al modo Performance recién abierto, además de chocar con un .exe en uso al reemplazarlo.
function needsStableCopy({ isPackaged, env, platform = process.platform }) {
  return Boolean(isPackaged && (env.APPIMAGE || env.PORTABLE_EXECUTABLE_DIR || platform === 'win32'));
}

// perf-manifest.json: { version, protocol, files: { "venus-performance": { size, sha1 }, "venus": {...} } }.
// La versión termina en el nombre de la copia: solo se aceptan caracteres seguros para un nombre de archivo.
function readManifest(dir) {
  try {
    const m = JSON.parse(fs.readFileSync(path.join(dir, MANIFEST), 'utf8'));
    if (typeof m?.version === 'string' && /^[\w.+-]{1,64}$/.test(m.version) && m.files && typeof m.files === 'object') return m;
  } catch {
    /* sin manifiesto */
  }
  return null;
}

function manifestEntry(manifest, base, platform) {
  const entry = manifest.files[base] || manifest.files[exeName(base, platform)];
  return Number.isInteger(entry?.size) && typeof entry?.sha1 === 'string' ? entry : null;
}

function sha1(file) {
  return crypto.createHash('sha1').update(fs.readFileSync(file)).digest('hex');
}

function matches(file, entry) {
  try {
    return fs.statSync(file).size === entry.size && sha1(file) === entry.sha1.toLowerCase();
  } catch {
    return false;
  }
}

// Carpetas que perduran, en orden: <raíz>/bin (la raíz ya ejecuta Java desde runtime/) y, en Linux, la de datos
// del usuario por si la raíz está montada sin permiso de ejecución.
function stableDirs({ dataDir, platform, env, home = os.homedir() }) {
  const dirs = [path.join(dataDir, 'bin')];
  if (platform === 'linux') dirs.push(path.join(env.XDG_DATA_HOME || path.join(home, '.local', 'share'), 'venus-launcher', 'bin'));
  return dirs;
}

// Copia venus-performance (y venus, si viene) como <nombre>-<versión> y borra las versiones anteriores.
// Devuelve la ruta de la copia del binario de la ventana.
function copyStable({ srcDir, destDir, manifest, platform }) {
  fs.mkdirSync(destDir, { recursive: true });
  const keep = new Set();
  for (const base of [GUI, CLI]) {
    const entry = manifestEntry(manifest, base, platform);
    const src = path.join(srcDir, exeName(base, platform));
    if (!entry || !isFile(src)) {
      if (base === GUI) throw Object.assign(new Error(`${GUI} no está en el paquete`), { code: 'ENOENT' });
      continue;
    }
    const name = exeName(`${base}-${manifest.version}`, platform);
    const dest = path.join(destDir, name);
    keep.add(name);
    if (matches(dest, entry)) continue;
    const tmp = `${dest}.${process.pid}.tmp`;
    try {
      fs.copyFileSync(src, tmp);
      const fd = fs.openSync(tmp, 'r+');
      try {
        fs.fsyncSync(fd);
      } finally {
        fs.closeSync(fd);
      }
      if (platform !== 'win32') fs.chmodSync(tmp, 0o755);
      fs.renameSync(tmp, dest);
    } catch (err) {
      fs.rmSync(tmp, { force: true });
      throw err;
    }
  }
  for (const name of fs.readdirSync(destDir)) {
    if (keep.has(name) || !/^venus(-performance)?-/.test(name)) continue;
    try {
      fs.rmSync(path.join(destDir, name), { force: true });
    } catch {
      /* en Windows una versión anterior puede estar en uso */
    }
  }
  return path.join(destDir, exeName(`${GUI}-${manifest.version}`, platform));
}

// Resultado de `<binario> --selfcheck`: una sola línea "VENUS-PERF OK <versión> protocol=<n>" y código 0.
// Cualquier otra salida, código o demora = no disponible. `errno` es el código del error al ejecutar, si lo hubo.
function parseSelfcheck({ errno = null, status = null, stdout = '' }) {
  if (errno === 'EACCES') return { ok: false, reason: 'noexec' };
  if (errno || status !== 0) return { ok: false, reason: 'selfcheck' };
  const lines = String(stdout).split(/\r?\n/).filter((line) => line.trim() !== '');
  const m = lines.length === 1 ? SELFCHECK_LINE.exec(lines[0].trim()) : null;
  if (!m) return { ok: false, reason: 'selfcheck' };
  if (Number(m[2]) !== PROTOCOL) return { ok: false, reason: 'protocol' };
  return { ok: true, version: m[1] };
}

const selfcheckOptions = (env) => ({ timeout: SELFCHECK_TIMEOUT, killSignal: 'SIGKILL', encoding: 'utf8', env: cleanEnv(env), windowsHide: true });

function selfcheckSync(bin, env = process.env) {
  const r = childProcess.spawnSync(bin, ['--selfcheck'], { ...selfcheckOptions(env), stdio: ['ignore', 'pipe', 'ignore'] });
  return { errno: r.error?.code || null, status: r.status, stdout: r.stdout || '' };
}

function selfcheck(bin, env = process.env) {
  return new Promise((resolve) => {
    childProcess.execFile(bin, ['--selfcheck'], selfcheckOptions(env), (error, stdout) => {
      if (!error) return resolve({ errno: null, status: 0, stdout });
      const errno = typeof error.code === 'string' ? error.code : error.killed ? 'ETIMEDOUT' : null;
      resolve({ errno, status: typeof error.code === 'number' ? error.code : null, stdout });
    });
  });
}

// Pasos de la resolución. Cada `yield` entrega la ruta de un binario para comprobar y recibe el resultado crudo
// de --selfcheck: así la misma lógica sirve bloqueando (antes de abrir la app) y sin bloquear (con la app abierta).
function* steps({ isPackaged, resourcesPath, appPath, dataDir, env = process.env, platform = process.platform, home }) {
  const unavailable = (reason) => ({ available: false, path: null, version: null, reason });
  const srcDir = sourceDir({ isPackaged, resourcesPath, appPath });
  if (!isFile(path.join(srcDir, exeName(GUI, platform)))) return unavailable('missing');
  const manifest = readManifest(srcDir);
  const copy = needsStableCopy({ isPackaged, env, platform });
  if (copy && !manifest) return unavailable('missing');

  const places = copy ? stableDirs({ dataDir, platform, env, home }) : [null];
  let reason = 'selfcheck';
  for (const destDir of places) {
    let bin = path.join(srcDir, exeName(GUI, platform));
    if (destDir) {
      try {
        bin = copyStable({ srcDir, destDir, manifest, platform });
      } catch (err) {
        reason = err?.code === 'ENOENT' ? 'missing' : 'copyFailed';
        continue;
      }
    }
    const check = parseSelfcheck(yield bin);
    if (check.ok) return { available: true, path: bin, version: manifest?.version || check.version, reason: null };
    reason = check.reason;
  }
  return unavailable(reason);
}

function resolveSync(opts, run = selfcheckSync) {
  const it = steps(opts);
  let step = it.next();
  while (!step.done) step = it.next(run(step.value, opts.env));
  return step.value;
}

async function resolve(opts, run = selfcheck) {
  const it = steps(opts);
  let step = it.next();
  while (!step.done) step = it.next(await run(step.value, opts.env));
  return step.value;
}

module.exports = { MANIFEST, sourceDir, needsStableCopy, readManifest, stableDirs, copyStable, parseSelfcheck, selfcheck, selfcheckSync, resolve, resolveSync };
