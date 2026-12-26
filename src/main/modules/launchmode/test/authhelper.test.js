'use strict';
// Ayudante de cuentas (--venus-auth): la respuesta que arma, los códigos de error y que salga una sola línea.
// Las cuentas y el almacén seguro son simulados; los tokens de estas pruebas son inventados.
const test = require('node:test');
const assert = require('node:assert/strict');
const helper = require('../authhelper');

const FAKE_TOKEN = `eyJ.${'t'.repeat(60)}.firma`;
const storage = (available = true, backend = 'kwallet6') => ({ isEncryptionAvailable: () => available, getSelectedStorageBackend: () => backend });
const coded = (code, message = code) => Object.assign(new Error(message), { code });

function fakeAccounts({ selected = 'msa-aaa', ids = ['msa-aaa', 'offline-bbb'], launch } = {}) {
  const calls = { configured: null, launched: [] };
  return {
    calls,
    configure: (cipher) => (calls.configured = cipher),
    list: async () => ({ selected, accounts: ids.map((id) => ({ id })) }),
    getLaunchAccount: async (id) => {
      calls.launched.push(id);
      if (launch) return launch(id);
      if (String(id).startsWith('offline-')) return { type: 'offline', name: 'Jugador', uuid: 'b'.repeat(32), accessToken: '0', clientId: 'cid', xuid: '0' };
      return { type: 'msa', name: 'Jugadora', uuid: 'a'.repeat(32), accessToken: FAKE_TOKEN, clientId: 'cid', xuid: '2535' };
    },
  };
}

const CIPHER = { encrypt: (s) => s, decrypt: (s) => s };
const stored = (expiresAt) => async (id) => ({ id, expiresAt });

test('answer: sesión de la cuenta pedida, con el id y el vencimiento que quedó en el archivo', async () => {
  const accounts = fakeAccounts();
  const out = await helper.answer({ id: 'msa-aaa', safeStorage: storage(), accounts, cipher: CIPHER, readStored: stored(1766800000000), platform: 'linux' });
  assert.deepEqual(out, {
    v: 1,
    ok: true,
    account: { id: 'msa-aaa', type: 'msa', name: 'Jugadora', uuid: 'a'.repeat(32), accessToken: FAKE_TOKEN, clientId: 'cid', xuid: '2535' },
    expiresAt: 1766800000000,
  });
  assert.deepEqual(Object.keys(out), ['v', 'ok', 'account', 'expiresAt']);
  assert.deepEqual(Object.keys(out.account), ['id', 'type', 'name', 'uuid', 'accessToken', 'clientId', 'xuid']);
  assert.equal(accounts.calls.configured, CIPHER, 'usa el cifrado del sistema, sin ventana de inicio de sesión');
  assert.deepEqual(accounts.calls.launched, ['msa-aaa']);
});

test('answer: sin id usa la cuenta seleccionada; una cuenta sin conexión no tiene vencimiento', async () => {
  const accounts = fakeAccounts({ selected: 'offline-bbb' });
  const out = await helper.answer({ id: null, safeStorage: storage(), accounts, cipher: CIPHER, readStored: () => assert.fail('no hace falta leer el archivo'), platform: 'linux' });
  assert.equal(out.account.id, 'offline-bbb');
  assert.equal(out.account.accessToken, '0');
  assert.equal(out.expiresAt, null);
  assert.deepEqual(accounts.calls.launched, ['offline-bbb']);
});

test('answer: un id que no existe da notFound en vez de caer a la cuenta seleccionada', async () => {
  const accounts = fakeAccounts();
  await assert.rejects(helper.answer({ id: 'msa-zzz', safeStorage: storage(), accounts, cipher: CIPHER, readStored: stored(1) }), { code: 'notFound' });
  assert.deepEqual(accounts.calls.launched, []);
});

test('answer: sin almacén seguro (o basic_text en Linux) da keyringUnavailable sin tocar las cuentas', async () => {
  for (const [safeStorage, platform] of [[storage(false), 'win32'], [storage(true, 'basic_text'), 'linux']]) {
    const accounts = fakeAccounts();
    await assert.rejects(helper.answer({ id: null, safeStorage, accounts, cipher: CIPHER, readStored: stored(1), platform }), { code: 'keyringUnavailable' });
    assert.equal(accounts.calls.configured, null);
  }
  assert.equal(helper.keyringAvailable(storage(true, 'basic_text'), 'win32'), true, 'basic_text solo importa en Linux');
  assert.equal(helper.keyringAvailable(storage(true, 'gnome_libsecret'), 'linux'), true);
});

test('answer: los errores de core/accounts.js pasan con su código (sin cuentas, sesión vencida)', async () => {
  const none = fakeAccounts({ selected: null, ids: [], launch: () => Promise.reject(coded('noAccount')) });
  await assert.rejects(helper.answer({ id: null, safeStorage: storage(), accounts: none, cipher: CIPHER, readStored: stored(1) }), { code: 'noAccount' });
  assert.deepEqual(none.calls.launched, [undefined]);
  const expired = fakeAccounts({ launch: () => Promise.reject(coded('sessionExpired', 'La sesión de Jugadora venció')) });
  await assert.rejects(helper.answer({ id: 'msa-aaa', safeStorage: storage(), accounts: expired, cipher: CIPHER, readStored: stored(1) }), { code: 'sessionExpired' });
});

test('outputIsPipe: la sesión solo se entrega por un pipe, nunca a una terminal, un archivo o un dispositivo', () => {
  const kind = (which) => () => ({
    isFile: () => which === 'file',
    isCharacterDevice: () => which === 'char',
    isBlockDevice: () => which === 'block',
    isDirectory: () => which === 'dir',
    isFIFO: () => which === 'fifo',
    isSocket: () => which === 'socket',
  });
  assert.equal(helper.outputIsPipe({ isTTY: false, fstat: kind('fifo') }), true, 'el pipe que abre el modo Performance');
  assert.equal(helper.outputIsPipe({ isTTY: false, fstat: kind('socket') }), true, 'el pipe que abre Node');
  assert.equal(helper.outputIsPipe({ isTTY: true, fstat: kind('char') }), false, 'una terminal');
  assert.equal(helper.outputIsPipe({ isTTY: false, fstat: kind('file') }), false, '> archivo');
  assert.equal(helper.outputIsPipe({ isTTY: false, fstat: kind('char') }), false, '/dev/null u otro dispositivo');
  const boom = () => {
    throw new Error('EBADF');
  };
  assert.equal(helper.outputIsPipe({ isTTY: false, fstat: boom }), true, 'sin poder consultar no se corta: ya se sabe que no es una terminal');
  assert.equal(helper.outputIsPipe({ isTTY: true, fstat: boom }), false);
});

test('run: con la salida a un archivo responde internal sin tocar las cuentas ni esperar a Electron', (t) => {
  const { spawnSync } = require('node:child_process');
  const fs = require('node:fs');
  const os = require('node:os');
  const path = require('node:path');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'venus-authhelper-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const out = path.join(dir, 'salida.txt');
  const script = `
    const helper = require(${JSON.stringify(require.resolve('../authhelper'))});
    const app = { exit: (code) => process.exit(code), disableHardwareAcceleration() {}, whenReady: () => { console.error('no tenía que esperar a Electron'); process.exit(9); } };
    helper.run({ app, safeStorage: {}, resolveDataDir: () => { throw new Error('no tenía que leer la carpeta de datos'); }, id: 'msa-aaa' });
  `;
  const fd = fs.openSync(out, 'w');
  const r = spawnSync(process.execPath, ['-e', script], { stdio: ['ignore', fd, 'pipe'], encoding: 'utf8', timeout: 20000 });
  fs.closeSync(fd);
  assert.equal(r.status, 1, r.stderr);
  assert.equal(fs.readFileSync(out, 'utf8'), 'VENUS-AUTH {"v":1,"ok":false,"code":"internal"}\n');
});

test('failure: código tal cual, internal si no hay, y un mensaje de una línea sin nada que parezca un token', () => {
  assert.deepEqual(helper.failure(coded('sessionExpired', 'La sesión de Jugadora venció.\nIniciá sesión de nuevo.')), {
    v: 1,
    ok: false,
    code: 'sessionExpired',
    message: 'La sesión de Jugadora venció. Iniciá sesión de nuevo.',
  });
  assert.deepEqual(helper.failure(new Error('se rompió algo')), { v: 1, ok: false, code: 'internal', message: 'se rompió algo' });
  assert.deepEqual(helper.failure(Object.assign(new Error('x'), { code: 42 })), { v: 1, ok: false, code: 'internal', message: 'x' });
  assert.deepEqual(helper.failure(coded('notFound')), { v: 1, ok: false, code: 'notFound' });
  assert.deepEqual(helper.failure(null), { v: 1, ok: false, code: 'internal' });
  const leaked = helper.failure(coded('refreshFailed', `falló con Bearer ${FAKE_TOKEN} en la respuesta`));
  assert.equal(leaked.message.includes(FAKE_TOKEN), false);
  assert.equal(leaked.message, 'falló con Bearer […] en la respuesta');
  assert.equal(helper.safeMessage(new Error('a'.repeat(30) + ' ' + 'palabra '.repeat(80))).length, 300);
});

function replyHarness(opts = {}) {
  const out = { lines: [], exits: [], timers: [], cleared: 0 };
  const reply = helper.createReply({
    write: (line, cb) => {
      out.lines.push(line);
      cb();
    },
    exit: (code) => out.exits.push(code),
    setTimer: (fn, ms) => out.timers.push({ fn, ms }),
    clearTimer: () => out.cleared++,
    ...opts,
  });
  return { reply, out };
}

test('createReply: una sola línea VENUS-AUTH terminada en salto de línea y código de salida 0', () => {
  const { reply, out } = replyHarness();
  const payload = { v: 1, ok: true, account: { id: 'msa-aaa', accessToken: FAKE_TOKEN }, expiresAt: 5 };
  reply.finish(payload);
  assert.deepEqual(out.lines, [`VENUS-AUTH ${JSON.stringify(payload)}\n`]);
  assert.equal(out.lines[0].indexOf('\n'), out.lines[0].length - 1, 'el JSON va en una sola línea');
  assert.deepEqual(out.exits, [0]);
  assert.equal(out.cleared, 1, 'el límite de tiempo se cancela');
});

test('createReply: un error sale con código 1; después de la primera respuesta no se escribe nada más', () => {
  const { reply, out } = replyHarness();
  reply.fail(coded('sessionExpired'));
  reply.finish({ v: 1, ok: true });
  reply.fail(new Error('tarde'));
  assert.deepEqual(out.lines, ['VENUS-AUTH {"v":1,"ok":false,"code":"sessionExpired"}\n']);
  assert.deepEqual(out.exits, [1]);
});

test('createReply: a los 80 s responde timeout y sale con 1', () => {
  const { reply, out } = replyHarness();
  assert.equal(out.timers.length, 1);
  assert.equal(out.timers[0].ms, 80000);
  assert.equal(helper.TIMEOUT_MS, 80000);
  out.timers[0].fn();
  assert.deepEqual(out.lines, ['VENUS-AUTH {"v":1,"ok":false,"code":"timeout"}\n']);
  assert.deepEqual(out.exits, [1]);
  reply.finish({ v: 1, ok: true });
  assert.equal(out.lines.length, 1, 'una respuesta que llega después del límite se descarta');
});

test('createReply: no sale hasta que la línea terminó de escribirse', () => {
  let flush = null;
  const { reply, out } = replyHarness({ write: (line, cb) => (flush = cb) });
  reply.finish({ v: 1, ok: true });
  assert.deepEqual(out.exits, []);
  flush();
  assert.deepEqual(out.exits, [0]);
});
