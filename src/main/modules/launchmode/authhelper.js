'use strict';
// Ayudante de cuentas sin ventana: `<ejecutable> --venus-auth[=<idCuenta>]` (native/docs/protocolo-modos.md §1).
// El modo Performance no puede descifrar ni renovar la sesión de Microsoft (safeStorage); se la pide a este mismo
// ejecutable, que la renueva con el código de siempre (core/accounts.js) y la entrega por la salida estándar:
//   VENUS-AUTH {"v":1,"ok":true,"account":{id,type,name,uuid,accessToken,clientId,xuid},"expiresAt":<ms>|null}
//   VENUS-AUTH {"v":1,"ok":false,"code":"<código>","message":"<texto para registros>"}
// Sale con 0 si ok y con 1 si no. El token viaja solo por ese pipe: nunca a disco, a registros ni a `message`. Si la
// salida estándar no es un pipe (una terminal, un archivo, un dispositivo) no se renueva ni se descifra nada: se
// responde "internal".
// No carga módulos, no pide el candado de instancia única, no crea ventanas ni bandeja y no escribe
// launchmode.json ni settings.json. Códigos propios: notFound, keyringUnavailable, timeout, internal.
const fs = require('fs');

const PREFIX = 'VENUS-AUTH ';
const TIMEOUT_MS = 80000; // cada pedido de red tiene 25 s y la renovación son varios saltos (core/accounts.js)

function coded(code) {
  return Object.assign(new Error(code), { code });
}

// La sesión solo puede salir por un pipe hacia el proceso que la pidió. Corrido a mano en una terminal, con
// `> archivo` o con la salida en un dispositivo, el token quedaría en pantalla o en disco: ahí no se entrega.
// (Un pipe es un FIFO, o un socket cuando quien lo abre es Node.)
function outputIsPipe({ isTTY = Boolean(process.stdout.isTTY), fstat = () => fs.fstatSync(1) } = {}) {
  if (isTTY) return false;
  try {
    const st = fstat();
    return !st.isFile() && !st.isCharacterDevice() && !st.isBlockDevice() && !st.isDirectory();
  } catch {
    return true; // sin poder mirar (hay sistemas que no dejan consultar un pipe) vale lo que ya dijo isTTY
  }
}

// Sin almacén seguro los tokens viven solo en la memoria del launcher que inició sesión: acá no hay nada que leer.
function keyringAvailable(safeStorage, platform = process.platform) {
  if (!safeStorage.isEncryptionAvailable()) return false;
  return platform !== 'linux' || safeStorage.getSelectedStorageBackend?.() !== 'basic_text';
}

// Texto del error para registros: una línea, corto y sin nada que parezca un token.
function safeMessage(err) {
  return String(err?.message || '')
    .replace(/\s+/g, ' ')
    .replace(/[A-Za-z0-9_\-.+/=]{40,}/g, '[…]')
    .trim()
    .slice(0, 300);
}

function failure(err) {
  const code = typeof err?.code === 'string' && err.code ? err.code : 'internal';
  const message = safeMessage(err);
  return message && message !== code ? { v: 1, ok: false, code, message } : { v: 1, ok: false, code };
}

// Renueva (si hace falta) la sesión de la cuenta pedida, o de la seleccionada, y arma la respuesta.
// readStored(id) devuelve la cuenta tal como quedó en accounts.json después de la llamada.
async function answer({ id, safeStorage, accounts, cipher, readStored, platform = process.platform }) {
  if (!keyringAvailable(safeStorage, platform)) throw coded('keyringUnavailable');
  accounts.configure(cipher);
  const listed = await accounts.list();
  // getLaunchAccount caería en silencio a la cuenta seleccionada: un id que no existe se informa.
  if (id && !listed.accounts.some((a) => a.id === id)) throw coded('notFound');
  const accountId = id || listed.selected;
  const account = await accounts.getLaunchAccount(accountId || undefined);
  const stored = account.type === 'msa' ? await readStored(accountId) : null;
  return { v: 1, ok: true, account: { id: accountId, ...account }, expiresAt: Number.isFinite(stored?.expiresAt) ? stored.expiresAt : null };
}

// Escribe una sola respuesta (la primera gana) y sale. Devuelve { finish, fail }.
function createReply({ write, exit, setTimer = setTimeout, clearTimer = clearTimeout, timeoutMs = TIMEOUT_MS }) {
  let done = false;
  const finish = (payload) => {
    if (done) return;
    done = true;
    clearTimer(timer);
    const code = payload.ok ? 0 : 1;
    write(`${PREFIX}${JSON.stringify(payload)}\n`, () => exit(code));
  };
  const timer = setTimer(() => finish({ v: 1, ok: false, code: 'timeout' }), timeoutMs);
  return { finish, fail: (err) => finish(failure(err)) };
}

function run({ app, safeStorage, resolveDataDir, id }) {
  const reply = createReply({
    write: (line, cb) => process.stdout.write(line, cb),
    exit: (code) => app.exit(code),
  });
  // Nada de cuadros de error de Electron: cualquier excepción termina como respuesta "internal".
  process.on('uncaughtException', reply.fail);
  process.on('unhandledRejection', reply.fail);
  // Quien pidió la sesión cerró el pipe: ya no hay a quién responder.
  process.stdout.on('error', () => app.exit(1));
  if (process.platform === 'darwin') app.dock?.hide();
  app.disableHardwareAcceleration(); // sin ventanas no hace falta el proceso de la GPU
  if (!outputIsPipe()) {
    reply.finish({ v: 1, ok: false, code: 'internal' });
    return;
  }
  app
    .whenReady()
    .then(() => {
      const paths = require('../../core/paths');
      const { readJson } = require('../../core/util');
      paths.setRoot(resolveDataDir());
      return answer({
        id,
        safeStorage,
        accounts: require('../../core/accounts'),
        cipher: require('../../core/cipher').createCipher(safeStorage),
        readStored: async (accountId) => ((await readJson(paths.data('accounts.json'), null))?.accounts || []).find((a) => a?.id === accountId) || null,
      });
    })
    .then(reply.finish, reply.fail);
}

module.exports = { PREFIX, TIMEOUT_MS, keyringAvailable, outputIsPipe, safeMessage, failure, answer, createReply, run };
