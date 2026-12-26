'use strict';
// Argumentos del cambio de modo que lee el modo Calidad (native/docs/protocolo-modos.md, tabla de argumentos):
//   --venus-auth[=<idCuenta>]  ayudante de cuentas sin ventana (§1)
//   --quality                  abrir en modo Calidad aunque el preferido sea Performance
//   --wait-pid=<pid>           esperar a que termine ese proceso antes de leer o escribir datos
//   --perf-failed              el modo Performance no pudo abrir su ventana: mostrar un aviso
// Un link venus:// o un acceso --play-instance abren siempre el modo Calidad (§4.3): quedan marcados en `direct`.
const AUTH = '--venus-auth';
const WAIT_PID = '--wait-pid=';
const PLAY = '--play-instance';

function parseArgs(argv) {
  const out = { auth: false, authId: null, quality: false, perfFailed: false, waitPid: null, direct: false };
  for (const arg of Array.isArray(argv) ? argv : []) {
    if (typeof arg !== 'string') continue;
    if (arg === AUTH) out.auth = true;
    else if (arg.startsWith(`${AUTH}=`)) {
      out.auth = true;
      out.authId = arg.slice(AUTH.length + 1) || null;
    } else if (arg === '--quality') out.quality = true;
    else if (arg === '--perf-failed') out.perfFailed = true;
    else if (arg.startsWith(WAIT_PID)) {
      const pid = Number(arg.slice(WAIT_PID.length));
      if (Number.isInteger(pid) && pid > 0) out.waitPid = pid;
    } else if (/^venus:\/\//i.test(arg) || arg === PLAY || arg.startsWith(`${PLAY}=`)) out.direct = true;
  }
  return out;
}

// Argumentos para reiniciar este launcher (app.relaunch) sin los del traspaso entre modos: --wait-pid nombra un
// proceso que ya no existe y --perf-failed repetiría un aviso que ya se mostró. `argv` es process.argv.
function relaunchArgs(argv) {
  return (Array.isArray(argv) ? argv : []).slice(1).filter((arg) => typeof arg === 'string' && arg !== '--perf-failed' && !arg.startsWith(WAIT_PID));
}

module.exports = { parseArgs, relaunchArgs };
