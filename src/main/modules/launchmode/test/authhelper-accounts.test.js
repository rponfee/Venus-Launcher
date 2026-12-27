'use strict';
// Ayudante de cuentas contra el código real de core/accounts.js, sobre una carpeta de datos de prueba con cuentas
// inventadas: sesión vigente, renovación (servicios simulados), sesión vencida y la rama completa de run().
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const paths = require('../../../core/paths');
const accounts = require('../../../core/accounts');
const { createCipher } = require('../../../core/cipher');
const helper = require('../authhelper');

const ROOT = fs.mkdtempSync(path.join(os.tmpdir(), 'venus-authhelper-'));
test.after(() => fs.rmSync(ROOT, { recursive: true, force: true }));
paths.setRoot(ROOT);

// Almacén seguro de mentira: "cifra" dando vuelta el texto, así lo guardado nunca contiene el secreto tal cual.
const flip = (s) => [...s].reverse().join('');
const safeStorage = {
  isEncryptionAvailable: () => true,
  getSelectedStorageBackend: () => 'kwallet6',
  encryptString: (s) => Buffer.from(flip(s)),
  decryptString: (b) => flip(b.toString()),
};
const enc = (s) => `enc:${safeStorage.encryptString(s).toString('base64')}`;

const HOUR = 3600 * 1000;
const MSA_UUID = 'aabbccddeeff00112233445566778899';
const jwt = (exp) => `cabecera.${Buffer.from(JSON.stringify({ exp, xuid: '2535400000000001' })).toString('base64url')}.firma-inventada-${'x'.repeat(40)}`;
const OLD_TOKEN = jwt(Math.floor(Date.now() / 1000) + 12 * 3600);
const NEW_EXP = Math.floor(Date.now() / 1000) + 24 * 3600;
const NEW_TOKEN = jwt(NEW_EXP);
const FILE = () => paths.data('accounts.json');

function writeAccounts({ expiresAt = Date.now() + 12 * HOUR, selected = 'msa-' + MSA_UUID } = {}) {
  fs.writeFileSync(
    FILE(),
    JSON.stringify({
      selected,
      clientId: '11111111-2222-4333-8444-555555555555',
      accounts: [
        { id: 'offline-' + 'c'.repeat(32), type: 'offline', name: 'SinConexion', uuid: 'c'.repeat(32), addedAt: 1 },
        { id: 'msa-' + MSA_UUID, type: 'msa', name: 'Prueba', uuid: MSA_UUID, addedAt: 2, refresh: enc('refresh-inventado'), token: enc(OLD_TOKEN), expiresAt, xuid: '2535400000000001', entitled: true, needsLogin: false },
      ],
    }),
  );
}

const readStored = async (id) => JSON.parse(fs.readFileSync(FILE(), 'utf8')).accounts.find((a) => a.id === id) || null;
const ask = (id) => helper.answer({ id, safeStorage, accounts, cipher: createCipher(safeStorage), readStored, platform: 'linux' });

const json = (body, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
function fakeServices({ tokenError = null } = {}) {
  const calls = [];
  global.fetch = async (url) => {
    const u = String(url);
    calls.push(u);
    if (u.includes('oauth20_token.srf')) return tokenError ? json({ error: tokenError }, 400) : json({ access_token: 'ms-access', refresh_token: 'refresh-nuevo-inventado' });
    if (u.includes('user.auth.xboxlive.com')) return json({ Token: 'xbl', DisplayClaims: { xui: [{ uhs: 'uhs' }] } });
    if (u.includes('xsts.auth.xboxlive.com')) return json({ Token: 'xsts', DisplayClaims: { xui: [{ uhs: 'uhs' }] } });
    if (u.includes('login_with_xbox')) return json({ access_token: NEW_TOKEN, expires_in: 86400 });
    if (u.includes('/minecraft/profile')) return json({ id: MSA_UUID, name: 'Prueba' });
    if (u.includes('/entitlements/')) return json({ items: [{ name: 'game_minecraft' }] });
    return json({}, 404);
  };
  return calls;
}

test('sesión vigente: entrega el token guardado sin tocar la red ni el archivo', async () => {
  writeAccounts();
  const calls = fakeServices();
  const before = fs.readFileSync(FILE(), 'utf8');
  const out = await ask('msa-' + MSA_UUID);
  assert.equal(out.ok, true);
  assert.deepEqual(out.account, { id: 'msa-' + MSA_UUID, type: 'msa', name: 'Prueba', uuid: MSA_UUID, accessToken: OLD_TOKEN, clientId: '11111111-2222-4333-8444-555555555555', xuid: '2535400000000001' });
  assert.equal(out.expiresAt, JSON.parse(before).accounts[1].expiresAt);
  assert.deepEqual(calls, []);
  assert.equal(fs.readFileSync(FILE(), 'utf8'), before);
});

test('sesión por vencer: renueva como al jugar desde Calidad, guarda cifrado y devuelve el vencimiento nuevo', async () => {
  writeAccounts({ expiresAt: Date.now() + 60 * 1000 });
  const calls = fakeServices();
  const out = await ask(null); // la cuenta seleccionada
  assert.equal(out.account.id, 'msa-' + MSA_UUID);
  assert.equal(out.account.accessToken, NEW_TOKEN);
  assert.equal(out.expiresAt, NEW_EXP * 1000);
  assert.ok(calls.some((u) => u.includes('oauth20_token.srf')), 'pasó por Microsoft');
  const text = fs.readFileSync(FILE(), 'utf8');
  assert.equal((await readStored('msa-' + MSA_UUID)).expiresAt, NEW_EXP * 1000);
  for (const secret of [NEW_TOKEN, OLD_TOKEN, 'refresh-nuevo-inventado']) assert.equal(text.includes(secret), false, 'ningún token queda sin cifrar en el archivo');
});

test('Microsoft ya no acepta la sesión: sessionExpired, y la cuenta queda marcada para iniciar sesión de nuevo', async () => {
  writeAccounts({ expiresAt: Date.now() - HOUR });
  fakeServices({ tokenError: 'invalid_grant' });
  const err = await ask('msa-' + MSA_UUID).then(() => null, (e) => e);
  assert.equal(err?.code, 'sessionExpired');
  assert.deepEqual(Object.keys(helper.failure(err)), ['v', 'ok', 'code', 'message']);
  assert.equal((await readStored('msa-' + MSA_UUID)).needsLogin, true);
});

test('cuenta sin conexión y cuenta inexistente', async () => {
  writeAccounts({ selected: 'offline-' + 'c'.repeat(32) });
  const calls = fakeServices();
  const out = await ask(null);
  assert.deepEqual(out, {
    v: 1,
    ok: true,
    account: { id: 'offline-' + 'c'.repeat(32), type: 'offline', name: 'SinConexion', uuid: 'c'.repeat(32), accessToken: '0', clientId: '11111111-2222-4333-8444-555555555555', xuid: '0' },
    expiresAt: null,
  });
  await assert.rejects(ask('msa-no-existe'), { code: 'notFound' });
  assert.deepEqual(calls, []);
});

// run() completo en otro proceso de Node, con un `app` de mentira: lo que sale por stdout y el código de salida.
function runHelper(id) {
  const script = `
    const flip = (s) => [...s].reverse().join('');
    const safeStorage = { isEncryptionAvailable: () => true, getSelectedStorageBackend: () => 'kwallet6', encryptString: (s) => Buffer.from(flip(s)), decryptString: (b) => flip(b.toString()) };
    const app = { whenReady: () => Promise.resolve(), exit: (code) => process.exit(code), disableHardwareAcceleration() {} };
    require(${JSON.stringify(path.join(__dirname, '..', 'authhelper.js'))}).run({ app, safeStorage, resolveDataDir: () => ${JSON.stringify(ROOT)}, id: ${JSON.stringify(id)} });
  `;
  return spawnSync(process.execPath, ['-e', script], { encoding: 'utf8', timeout: 20000 });
}

test('run(): una sola línea VENUS-AUTH por stdout y código de salida 0; nada del token por stderr', () => {
  writeAccounts();
  const r = runHelper('msa-' + MSA_UUID);
  assert.equal(r.status, 0, r.stderr);
  const lines = r.stdout.split('\n');
  assert.equal(lines.length, 2);
  assert.equal(lines[1], '', 'termina en salto de línea');
  assert.ok(lines[0].startsWith('VENUS-AUTH '));
  const payload = JSON.parse(lines[0].slice('VENUS-AUTH '.length));
  assert.equal(payload.v, 1);
  assert.equal(payload.ok, true);
  assert.equal(payload.account.accessToken, OLD_TOKEN);
  assert.equal(typeof payload.expiresAt, 'number');
  assert.equal(r.stderr.includes(OLD_TOKEN), false);
  assert.deepEqual(fs.readdirSync(path.join(ROOT, 'data')), ['accounts.json'], 'no escribe launchmode.json ni settings.json');
});

test('run(): un error sale con código 1 y la línea con ok: false', () => {
  writeAccounts();
  const r = runHelper('msa-no-existe');
  assert.equal(r.status, 1, r.stderr);
  assert.equal(r.stdout, 'VENUS-AUTH {"v":1,"ok":false,"code":"notFound"}\n');
});
