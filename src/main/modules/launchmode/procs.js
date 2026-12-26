'use strict';
// Procesos del otro modo: si un PID sigue vivo, de qué programa es, cómo pedirle a la ventana del modo Performance
// que se muestre y cómo esperar a que un proceso termine (native/docs/protocolo-modos.md §3.4, §3.6 y §3.7).
const fs = require('fs');
const childProcess = require('child_process');

const NAME_TTL_MS = 2000; // lo que se recuerda el nombre de un PID fuera de Linux (averiguarlo lanza un proceso)
const RAISE_SIGNAL = 'SIGUSR1'; // la misma señal que atiende native/venus-performance/src/signals.rs

const baseName = (name) => String(name).toLowerCase().replace(/\.exe$/, '');

// El modo Performance: la ventana (venus-performance; "venus-performan" en /proc/<pid>/comm, que corta a 15
// caracteres), la línea de comandos (venus) o sus copias estables (<nombre>-<versión>).
const isPerformanceName = (name) => /^venus(-perf.*|-\d.*)?$/.test(baseName(name));
// Solo la ventana: es la única que atiende el pedido de mostrarse.
const isPerformanceWindowName = (name) => /^venus-perf/.test(baseName(name));
// El modo Calidad: "venus-launcher" o "Venus Launcher" instalado y "electron" en desarrollo.
const isQualityName = (name) => /^(venus|electron)/.test(baseName(name)) && !isPerformanceName(name);

// "Vivo" = el proceso existe: kill(pid, 0) da éxito o EPERM (existe pero es de otro usuario).
function isAlive(pid, kill = process.kill) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    kill(pid, 0);
    return true;
  } catch (err) {
    return err?.code === 'EPERM';
  }
}

// Nombre del ejecutable de un proceso, o null si no se puede averiguar:
//   Linux    /proc/<pid>/comm
//   Windows  primera columna de `tasklist /FI "PID eq <pid>" /FO CSV /NH`
//   macOS    último componente de `ps -p <pid> -o comm=`
function readName(pid, { platform = process.platform, readFile = fs.readFileSync, run = childProcess.execFileSync } = {}) {
  const exec = { encoding: 'utf8', windowsHide: true, timeout: 5000, stdio: ['ignore', 'pipe', 'ignore'] };
  try {
    if (platform === 'linux') return String(readFile(`/proc/${pid}/comm`, 'utf8')).trim() || null;
    if (platform === 'win32') {
      const row = /^"([^"]+)","(\d+)"/m.exec(String(run('tasklist', ['/FI', `PID eq ${pid}`, '/FO', 'CSV', '/NH'], exec)));
      return row && Number(row[2]) === pid ? row[1] : null;
    }
    if (platform === 'darwin') {
      const file = String(run('ps', ['-p', String(pid), '-o', 'comm='], exec)).trim();
      return file.slice(file.lastIndexOf('/') + 1) || null;
    }
  } catch {
    /* el proceso ya no está o el sistema no deja preguntar */
  }
  return null;
}

const names = new Map(); // pid -> { name, at }

// Como readName, recordando un rato la respuesta donde averiguarla cuesta un proceso (las esperas consultan cada 100 ms).
function processName(pid, { platform = process.platform, now = Date.now } = {}) {
  if (platform === 'linux') return readName(pid, { platform });
  const known = names.get(pid);
  if (known && now() - known.at < NAME_TTL_MS) return known.name;
  const name = readName(pid, { platform });
  names.set(pid, { name, at: now() });
  if (names.size > 64) names.delete(names.keys().next().value);
  return name;
}

// ¿Ese PID es de uno de nuestros programas? Tras un cierre abrupto el PID anotado queda viejo y el sistema lo puede
// reutilizar: si se puede saber el nombre del proceso y no es de los nuestros (`matches`), no cuenta. Sin esto, en
// Windows y macOS un PID reutilizado por cualquier programa dejaba al modo Calidad sin poder abrirse.
function isProgram(pid, matches, { alive = isAlive, platform = process.platform, name = processName } = {}) {
  if (!alive(pid)) return false;
  const found = name(pid, { platform });
  return found === null || matches(found);
}

// Le pide a la ventana del modo Performance que vuelva a mostrarse (estaba oculta por una partida o la cerraron con
// el juego abierto). Quien llama ya comprobó que declara la capacidad "raise". Solo fuera de Windows, y solo si el
// proceso es la ventana: por defecto esa señal termina al que la recibe. Devuelve si el pedido se mandó.
function requestRaise(pid, { platform = process.platform, name = processName, kill = process.kill } = {}) {
  if (platform === 'win32' || !Number.isInteger(pid) || pid <= 0) return false;
  const found = name(pid, { platform });
  if (found === null || !isPerformanceWindowName(found)) return false;
  try {
    kill(pid, RAISE_SIGNAL);
    return true;
  } catch {
    return false;
  }
}

function sleepSync(ms) {
  try {
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
  } catch {
    // Sin Atomics.wait en este hilo: se espera ocupando el procesador (son esperas cortas, antes de abrir nada).
    const until = Date.now() + ms;
    while (Date.now() < until);
  }
}

// Espera (bloqueando: se usa antes de que exista ninguna ventana) hasta que done() sea verdadero o pase el plazo.
function waitSync(done, timeoutMs, { sleep = sleepSync, now = Date.now, step = 100 } = {}) {
  const until = now() + timeoutMs;
  while (!done()) {
    if (now() >= until) return false;
    sleep(step);
  }
  return true;
}

module.exports = { RAISE_SIGNAL, isQualityName, isPerformanceName, isPerformanceWindowName, isAlive, readName, processName, isProgram, requestRaise, waitSync };
