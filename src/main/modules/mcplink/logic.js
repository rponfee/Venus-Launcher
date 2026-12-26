'use strict';
// Conexión con Claude y Codex por MCP: la parte sin Electron ni procesos (pruebas en test/logic.test.js).
// El servidor es el binario `venus` del modo Performance con el argumento `mcp` (native/venus-cli/src/mcp.rs).
//   cliFileName(platform)                    -> nombre de la copia estable del binario en <datos>/bin
//   defaultCliPath(platform)                 -> esa ruta con la carpeta de datos por defecto, escrita para copiar
//   commands({ platform, exe })              -> { claude, codex, desktopJson, desktopFile } listos para mostrar
//   desktopConfigPath({ platform, env, homedir }) / claudeCodeConfigPath({ env, homedir }) / codexConfigPath(...)
//   addDesktopEntry(text, exe) / removeDesktopEntry(text) -> { text, changed }   (lanzan INVALID si no es JSON)
//   hasDesktopEntry(text) / hasClaudeCodeEntry(text) / hasCodexEntry(text)
const path = require('path');

const NAME = 'venus-launcher';
const ARGS = Object.freeze(['mcp']);
const PLATFORMS = Object.freeze(['linux', 'darwin', 'win32']);

// No puede empezar con "venus-": launchmode/binary.js borra de <datos>/bin las versiones viejas con ese prefijo.
function cliFileName(platform = process.platform) {
  return platform === 'win32' ? 'mcp-venus.exe' : 'mcp-venus';
}

// Dónde queda el binario con la carpeta de datos por defecto, con la variable de cada sistema (para los comandos de
// las otras plataformas: ahí no se conoce la ruta real).
function defaultCliPath(platform) {
  if (platform === 'win32') return `$env:APPDATA\\.venuslauncher\\bin\\${cliFileName('win32')}`;
  if (platform === 'darwin') return `$HOME/Library/Application Support/.venuslauncher/bin/${cliFileName('darwin')}`;
  return `$HOME/.config/.venuslauncher/bin/${cliFileName('linux')}`;
}

// Entre comillas dobles: sirve en bash, zsh y PowerShell. Una ruta real no lleva $ ni comillas en la práctica; si
// las tuviera, se escapan para que el intérprete no las expanda.
function quote(text, { expand = false, platform } = {}) {
  const s = String(text);
  if (expand) return `"${s}"`;
  if (platform === 'win32') return `"${s.replace(/[`$"]/g, '`$&')}"`;
  return `"${s.replace(/[\\$`"]/g, '\\$&')}"`;
}

function serverEntry(exe) {
  return { command: exe, args: [...ARGS] };
}

// exe: ruta real en esta PC, o null para mostrar la ruta por defecto de esa plataforma.
function commands({ platform = process.platform, exe = null } = {}) {
  const shown = exe ? quote(exe, { platform }) : quote(defaultCliPath(platform), { expand: true });
  const jsonPath = exe || defaultCliPath(platform).replace(/^\$env:APPDATA/, '%APPDATA%').replace(/^\$HOME/, '~');
  return {
    // Sintaxis de la documentación de Claude Code (opciones antes del nombre; después de `--`, el comando del servidor).
    claude: `claude mcp add --transport stdio --scope user ${NAME} -- ${shown} ${ARGS.join(' ')}`,
    // Codex guarda el servidor en ~/.codex/config.toml; la app de escritorio de ChatGPT comparte esa configuración.
    codex: `codex mcp add ${NAME} -- ${shown} ${ARGS.join(' ')}`,
    desktopJson: JSON.stringify({ mcpServers: { [NAME]: serverEntry(jsonPath) } }, null, 2),
    desktopFile: desktopConfigLabel(platform),
  };
}

function desktopConfigLabel(platform) {
  if (platform === 'win32') return '%APPDATA%\\Claude\\claude_desktop_config.json';
  if (platform === 'darwin') return '~/Library/Application Support/Claude/claude_desktop_config.json';
  return '~/.config/Claude/claude_desktop_config.json';
}

function desktopConfigPath({ platform = process.platform, env = process.env, homedir }) {
  if (platform === 'win32') return path.win32.join(env.APPDATA || path.win32.join(homedir, 'AppData', 'Roaming'), 'Claude', 'claude_desktop_config.json');
  if (platform === 'darwin') return path.posix.join(homedir, 'Library', 'Application Support', 'Claude', 'claude_desktop_config.json');
  return path.posix.join(env.XDG_CONFIG_HOME || path.posix.join(homedir, '.config'), 'Claude', 'claude_desktop_config.json');
}

function claudeCodeConfigPath({ env = process.env, homedir, platform = process.platform }) {
  const p = platform === 'win32' ? path.win32 : path.posix;
  return env.CLAUDE_CONFIG_DIR ? p.join(env.CLAUDE_CONFIG_DIR, '.claude.json') : p.join(homedir, '.claude.json');
}

function codexConfigPath({ env = process.env, homedir, platform = process.platform }) {
  const p = platform === 'win32' ? path.win32 : path.posix;
  return p.join(env.CODEX_HOME || p.join(homedir, '.codex'), 'config.toml');
}

const isObject = (v) => Boolean(v) && typeof v === 'object' && !Array.isArray(v);

function parseConfig(text) {
  const raw = String(text ?? '').replace(/^\uFEFF/, '');
  if (!raw.trim()) return {};
  let doc;
  try {
    doc = JSON.parse(raw);
  } catch {
    throw Object.assign(new Error('El archivo de configuración no es JSON válido'), { code: 'INVALID' });
  }
  if (!isObject(doc)) throw Object.assign(new Error('El archivo de configuración no es un objeto JSON'), { code: 'INVALID' });
  return doc;
}

// Suma o actualiza la entrada de Venus sin tocar nada más del archivo (el resto de los servidores y de las
// preferencias queda igual y en el mismo orden).
function addDesktopEntry(text, exe) {
  const doc = parseConfig(text);
  const servers = isObject(doc.mcpServers) ? doc.mcpServers : {};
  const next = serverEntry(exe);
  const same = isObject(servers[NAME]) && servers[NAME].command === next.command && JSON.stringify(servers[NAME].args) === JSON.stringify(next.args);
  if (same && isObject(doc.mcpServers)) return { text: String(text), changed: false };
  doc.mcpServers = { ...servers, [NAME]: next };
  return { text: `${JSON.stringify(doc, null, 2)}\n`, changed: true };
}

function removeDesktopEntry(text) {
  const doc = parseConfig(text);
  if (!isObject(doc.mcpServers) || !(NAME in doc.mcpServers)) return { text: String(text ?? ''), changed: false };
  const { [NAME]: _gone, ...rest } = doc.mcpServers;
  doc.mcpServers = rest;
  return { text: `${JSON.stringify(doc, null, 2)}\n`, changed: true };
}

// Un archivo ilegible o roto cuenta como "no conectado": acá solo se mira, no se corrige.
function hasDesktopEntry(text) {
  try {
    return isObject(parseConfig(text).mcpServers?.[NAME]);
  } catch {
    return false;
  }
}

// Claude Code guarda los servidores de alcance usuario en la raíz de ~/.claude.json.
const hasClaudeCodeEntry = hasDesktopEntry;

// Codex: una tabla [mcp_servers.venus-launcher] en config.toml (con o sin comillas en el nombre).
function hasCodexEntry(text) {
  return new RegExp(`^\\s*\\[\\s*mcp_servers\\s*\\.\\s*(?:"${NAME}"|'${NAME}'|${NAME})\\s*\\]`, 'm').test(String(text ?? ''));
}

// Argumentos (sin intérprete de por medio) para conectar y desconectar con el propio programa de cada cliente.
function claudeAddArgs(exe) {
  return ['mcp', 'add', '--transport', 'stdio', '--scope', 'user', NAME, '--', exe, ...ARGS];
}
function claudeRemoveArgs() {
  return ['mcp', 'remove', NAME, '--scope', 'user'];
}
function codexAddArgs(exe) {
  return ['mcp', 'add', NAME, '--', exe, ...ARGS];
}
function codexRemoveArgs() {
  return ['mcp', 'remove', NAME];
}

module.exports = {
  NAME,
  ARGS,
  claudeAddArgs,
  claudeRemoveArgs,
  codexAddArgs,
  codexRemoveArgs,
  PLATFORMS,
  cliFileName,
  defaultCliPath,
  commands,
  desktopConfigPath,
  claudeCodeConfigPath,
  codexConfigPath,
  addDesktopEntry,
  removeDesktopEntry,
  hasDesktopEntry,
  hasClaudeCodeEntry,
  hasCodexEntry,
};
