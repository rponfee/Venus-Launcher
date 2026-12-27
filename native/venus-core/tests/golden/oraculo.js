'use strict';
// Oráculo de la prueba de integración: reproduce en Node puro (sin Electron, sin ventana, sin lanzar nada) lo que
// hacen `instances:launch` (src/main/ipc.js:322-327), `game.start` (src/main/core/game.js:146-213) y el chequeo
// previo de memoria (src/main/modules/perf.js:127-140) con los módulos REALES del launcher, y escribe lo que
// entrega `launch.buildCommand`. No llama a `instances.prepare` (bajaría archivos): el Java se elige con la parte
// de solo lectura de `resolveJava` (src/main/core/instances.js:449-461). Por eso el fixture ya trae lo que esa
// preparación deja siempre hecho antes de armar la orden: la copia del jar con el nombre de cada loader.
//
// OJO: `buildCommand` crea `natives/<versión>/` y la carpeta de la instancia dentro de <carpeta de datos>. Hay que
// correrlo siempre sobre una copia de prueba, nunca sobre la carpeta de datos real.
//
// Uso: node oraculo.js <carpeta fuente del launcher> <carpeta de datos> <id>[=<id de cuenta>]...
const path = require('path');
const fs = require('fs');
const os = require('os');

const [root, dataDir, ...cases] = process.argv.slice(2);
const main = (name) => require(path.join(root, 'src/main', name));
const paths = main('core/paths');
paths.setRoot(dataDir);
const settings = main('core/settings');
const instances = main('core/instances');
const accounts = main('core/accounts');
const java = main('core/java');
const launch = main('core/launch');
const minecraft = main('core/minecraft');
const memory = main('modules/perf/memory');
const launcherVersion = require(path.join(root, 'package.json')).version; // app.getVersion()

// Texto con el que `venus play --dry-run` tapa el token de una cuenta de Microsoft.
const REDACTED = '<oculto>';

// accounts.getLaunchAccount (accounts.js:422-451). Una cuenta de Microsoft no se puede descifrar ni renovar acá:
// se arma con los mismos campos y el token tapado, que es lo que muestra el modo Rendimiento en un dry-run.
async function accountFor(accountId) {
  if (!accountId) return accounts.getLaunchAccount();
  const data = JSON.parse(fs.readFileSync(paths.data('accounts.json'), 'utf8'));
  const acc = data.accounts.find((a) => a.id === accountId);
  if (!acc) throw new Error(`No existe la cuenta ${accountId}`);
  if (acc.type !== 'msa') return accounts.getLaunchAccount(accountId);
  return { type: 'msa', name: acc.name, uuid: acc.uuid, accessToken: REDACTED, clientId: data.clientId, xuid: acc.xuid ? String(acc.xuid) : '0' };
}

async function javaFor(inst, local) {
  const custom = inst.java?.path;
  if (custom && fs.existsSync(custom)) return custom;
  const component = local.resolved.javaVersion?.component || 'jre-legacy';
  const marker = await instances.readPrepared(inst.id);
  const quick = instances.preparedFresh(marker, inst.versionId) && local.hash === marker.hash && (await minecraft.quickVerify(local.resolved)).ok;
  if (quick && marker.javaPath && marker.javaComponent === component && !marker.javaArch && fs.existsSync(marker.javaPath)) return marker.javaPath;
  // Lo que devuelve ensureRuntime cuando el runtime ya está instalado y sirve.
  return java.findJava(path.join(paths.runtime(), component));
}

async function one(id, accountId) {
  const account = await accountFor(accountId);
  const s = structuredClone(await settings.get());
  const inst = await instances.get(id);
  const local = await minecraft.resolveVersionLocal(inst.versionId);
  const resolved = local.resolved;
  if (s.memoryMode !== 'manual' && !inst.memory?.override) {
    const r = await memory.forInstance(inst, { totalMb: os.totalmem() / memory.MB, freeMb: os.freemem() / memory.MB });
    s.memory = { min: r.min, max: r.max };
  }
  const mem = (inst.memory?.override ? inst.memory : s.memory) || {};
  const win = inst.window?.override ? inst.window : s.window || {};
  const jvmArgs = [s.jvmArgs, inst.java?.args].filter((a) => typeof a === 'string' && a).join(' ');
  const javaPath = await javaFor(inst, local);
  const info = await java.getJavaVersion(javaPath);
  const cmd = await launch.buildCommand({
    resolved,
    gameDir: inst.dir,
    account,
    javaPath,
    javaMajor: info?.major,
    memory: mem,
    jvmPreset: inst.java?.preset || s.jvmPreset,
    jvmArgs,
    window: win,
    launcherVersion,
  });
  return { id, account: accountId || null, cwd: cmd.cwd, java: cmd.java, javaMajor: cmd.javaMajor, args: cmd.args };
}

(async () => {
  const out = [];
  for (const item of cases) {
    const [id, accountId] = item.split('=');
    out.push(await one(id, accountId));
  }
  process.stdout.write(JSON.stringify(out, null, 1) + '\n');
})().catch((err) => {
  process.stderr.write(`El oráculo falló: ${err.stack}\n`);
  process.exit(1);
});
