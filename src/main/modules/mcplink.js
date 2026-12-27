'use strict';
// Claude y ChatGPT por MCP: conecta las instancias de Venus con la IA de la cuenta de la persona (no gasta Venus IA).
// El servidor es el binario `venus` del modo Performance con el argumento `mcp` (native/venus-cli/src/mcp.rs): local,
// por entrada y salida estándar, sin puertos ni túneles. Acá se detecta qué programas hay (Claude Code, Claude
// Desktop, Codex; la app de escritorio de ChatGPT comparte la configuración de Codex), con qué plan, y se los conecta.
//
//   mcplink:status({ refresh }) -> { available, reason, platform, clients: { claude, codex, desktop }, commands }
//       clients.<x>: { installed, loggedIn, plan, method, connected }   commands: { linux, darwin, win32 } con
//       { claude, codex, desktopJson, desktopFile } para copiar (en esta plataforma, con la ruta real del binario)
//   mcplink:connect(target) / mcplink:disconnect(target) -> { ok: true, status } | { ok: false, error, detail? }
//       target: 'claude' | 'codex' | 'desktop'
//       error: unavailable | notInstalled | invalid (el archivo de Claude Desktop no es JSON) | failed | badTarget
// El binario se copia a <datos>/bin/mcp-venus con nombre fijo: la ruta que queda anotada en cada programa no cambia
// cuando el launcher se actualiza ni cuando corre desde un AppImage.
const fs = require('fs');
const fsp = require('fs/promises');
const os = require('os');
const path = require('path');
const { execFile } = require('child_process');
const paths = require('../core/paths');
const cli = require('./smartsearch/cli');
const binary = require('./launchmode/binary');
const L = require('./mcplink/logic');

const TARGETS = Object.freeze(['claude', 'codex', 'desktop']);
const CLI_TIMEOUT = 30000;

const isFile = (p) => {
  try {
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
};

function runs(exe) {
  return new Promise((resolve) => {
    execFile(exe, ['version'], { timeout: 5000, windowsHide: true }, (err, stdout) => resolve(!err && /^venus\s+\S/.test(String(stdout))));
  });
}

// Deja la copia de nombre fijo al día. Si la copia está en uso (un cliente tiene el servidor abierto en Windows) y no
// se puede reemplazar, sirve la que está.
async function ensureCli(app) {
  const name = process.platform === 'win32' ? 'venus.exe' : 'venus';
  const src = path.join(binary.sourceDir({ isPackaged: app.isPackaged, resourcesPath: process.resourcesPath, appPath: app.getAppPath() }), name);
  if (!isFile(src)) return { available: false, reason: 'missing', exe: null };
  const dir = path.join(paths.root(), 'bin');
  const dest = path.join(dir, L.cliFileName());
  try {
    const a = await fsp.stat(src);
    const b = await fsp.stat(dest).catch(() => null);
    if (!b || b.size !== a.size || b.mtimeMs < a.mtimeMs) {
      await fsp.mkdir(dir, { recursive: true });
      const tmp = `${dest}.${process.pid}.tmp`;
      try {
        await fsp.copyFile(src, tmp);
        if (process.platform !== 'win32') await fsp.chmod(tmp, 0o755);
        await fsp.rename(tmp, dest);
      } catch (err) {
        await fsp.rm(tmp, { force: true }).catch(() => {});
        throw err;
      }
    }
  } catch (err) {
    if (!isFile(dest)) return { available: false, reason: 'copyFailed', exe: null };
    console.warn('[mcplink] no se pudo actualizar la copia del binario:', err?.message || err);
  }
  if (!(await runs(dest))) return { available: false, reason: 'noexec', exe: null };
  return { available: true, reason: null, exe: dest };
}

const readText = (file) => fsp.readFile(file, 'utf8').catch(() => null);

function clientInfo(det) {
  return { installed: Boolean(det?.installed), loggedIn: typeof det?.loggedIn === 'boolean' ? det.loggedIn : null, plan: det?.plan || null, method: det?.method || null };
}

function register({ app, handle }) {
  const homedir = os.homedir();
  const desktopFile = L.desktopConfigPath({ homedir });

  async function status({ refresh = false } = {}) {
    const [bin, det, desktopText, claudeText, codexText] = await Promise.all([
      ensureCli(app),
      cli.detect({ refresh }).catch(() => null),
      readText(desktopFile),
      readText(L.claudeCodeConfigPath({ homedir })),
      readText(L.codexConfigPath({ homedir })),
    ]);
    return {
      available: bin.available,
      reason: bin.reason,
      platform: process.platform,
      clients: {
        claude: { ...clientInfo(det?.claude), connected: L.hasClaudeCodeEntry(claudeText) },
        codex: { ...clientInfo(det?.chatgpt), connected: L.hasCodexEntry(codexText) },
        // Claude Desktop no tiene un comando para preguntarle: está si existe su carpeta de configuración.
        desktop: { installed: desktopText !== null || fs.existsSync(path.dirname(desktopFile)), loggedIn: null, plan: null, method: null, connected: L.hasDesktopEntry(desktopText) },
      },
      commands: Object.fromEntries(L.PLATFORMS.map((p) => [p, L.commands({ platform: p, exe: p === process.platform ? bin.exe : null })])),
    };
  }

  // El archivo de Claude Desktop se reemplaza entero (temporal y rename) y la primera vez queda una copia al lado.
  async function writeDesktop(change) {
    const before = await readText(desktopFile);
    if (before === null && !fs.existsSync(path.dirname(desktopFile))) return { ok: false, error: 'notInstalled' };
    let next;
    try {
      next = change(before);
    } catch (err) {
      if (err?.code === 'INVALID') return { ok: false, error: 'invalid' };
      throw err;
    }
    if (!next.changed) return { ok: true };
    const backup = `${desktopFile}.venus-backup`;
    if (before !== null && !isFile(backup)) await fsp.copyFile(desktopFile, backup);
    const tmp = `${desktopFile}.${process.pid}.tmp`;
    try {
      await fsp.writeFile(tmp, next.text, 'utf8');
      await fsp.rename(tmp, desktopFile);
    } catch (err) {
      await fsp.rm(tmp, { force: true }).catch(() => {});
      throw err;
    }
    return { ok: true };
  }

  async function runClient(kind, args, { mustWork }) {
    const det = await cli.detect({}).catch(() => null);
    const info = kind === 'claude' ? det?.claude : det?.chatgpt;
    if (!info?.cli) return { ok: false, error: 'notInstalled' };
    const r = await cli.runCli(info.cli, args, { timeout: CLI_TIMEOUT });
    if (r.code !== 0 && mustWork) return { ok: false, error: 'failed', detail: String(r.stderr || r.stdout || '').trim().slice(0, 240) };
    return { ok: true };
  }

  async function change(target, connect) {
    if (!TARGETS.includes(target)) return { ok: false, error: 'badTarget' };
    let result;
    if (connect) {
      const bin = await ensureCli(app);
      if (!bin.available) return { ok: false, error: 'unavailable' };
      if (target === 'desktop') result = await writeDesktop((text) => L.addDesktopEntry(text, bin.exe));
      else {
        // Si ya estaba anotado (con otra ruta), se saca primero: "add" falla cuando el nombre existe.
        await runClient(target, target === 'claude' ? L.claudeRemoveArgs() : L.codexRemoveArgs(), { mustWork: false });
        result = await runClient(target, target === 'claude' ? L.claudeAddArgs(bin.exe) : L.codexAddArgs(bin.exe), { mustWork: true });
      }
    } else if (target === 'desktop') result = await writeDesktop((text) => L.removeDesktopEntry(text));
    else result = await runClient(target, target === 'claude' ? L.claudeRemoveArgs() : L.codexRemoveArgs(), { mustWork: true });
    if (!result.ok) return result;
    return { ok: true, status: await status({ refresh: false }) };
  }

  const guarded = (fn) => async (...args) => {
    try {
      return await fn(...args);
    } catch (err) {
      console.warn('[mcplink]', err?.message || err);
      return { ok: false, error: 'failed' };
    }
  };

  handle('mcplink:status', (opts) => status(opts && typeof opts === 'object' ? { refresh: opts.refresh === true } : {}));
  handle('mcplink:connect', guarded((target) => change(target, true)));
  handle('mcplink:disconnect', guarded((target) => change(target, false)));
}

module.exports = { register };
