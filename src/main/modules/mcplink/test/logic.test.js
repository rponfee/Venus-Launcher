'use strict';
// Conexión con Claude y Codex por MCP. node --test "src/main/modules/mcplink/test/"
const test = require('node:test');
const assert = require('node:assert/strict');
const L = require('../logic');

test('la copia del binario no usa el prefijo que launchmode limpia de <datos>/bin', () => {
  for (const platform of L.PLATFORMS) assert.doesNotMatch(L.cliFileName(platform), /^venus(-performance)?-/);
  assert.equal(L.cliFileName('win32'), 'mcp-venus.exe');
  assert.equal(L.cliFileName('linux'), 'mcp-venus');
});

test('comandos con la ruta real de esta PC, entre comillas', () => {
  const linux = L.commands({ platform: 'linux', exe: '/home/ana maria/.config/.venuslauncher/bin/mcp-venus' });
  assert.equal(linux.claude, 'claude mcp add --transport stdio --scope user venus-launcher -- "/home/ana maria/.config/.venuslauncher/bin/mcp-venus" mcp');
  assert.equal(linux.codex, 'codex mcp add venus-launcher -- "/home/ana maria/.config/.venuslauncher/bin/mcp-venus" mcp');
  const win = L.commands({ platform: 'win32', exe: 'C:\\Users\\Ana\\AppData\\Roaming\\.venuslauncher\\bin\\mcp-venus.exe' });
  assert.equal(win.claude, 'claude mcp add --transport stdio --scope user venus-launcher -- "C:\\Users\\Ana\\AppData\\Roaming\\.venuslauncher\\bin\\mcp-venus.exe" mcp');
  assert.deepEqual(JSON.parse(win.desktopJson), { mcpServers: { 'venus-launcher': { command: 'C:\\Users\\Ana\\AppData\\Roaming\\.venuslauncher\\bin\\mcp-venus.exe', args: ['mcp'] } } });
});

test('una ruta con caracteres del intérprete no se expande', () => {
  assert.match(L.commands({ platform: 'linux', exe: '/tmp/$HOME/`x`/mcp-venus' }).claude, /"\/tmp\/\\\$HOME\/\\`x\\`\/mcp-venus"/);
  assert.match(L.commands({ platform: 'win32', exe: 'C:\\a$b\\mcp-venus.exe' }).claude, /"C:\\a`\$b\\mcp-venus\.exe"/);
});

test('comandos de las otras plataformas: ruta por defecto con la variable de cada sistema', () => {
  assert.equal(L.commands({ platform: 'linux' }).claude, 'claude mcp add --transport stdio --scope user venus-launcher -- "$HOME/.config/.venuslauncher/bin/mcp-venus" mcp');
  assert.equal(L.commands({ platform: 'darwin' }).codex, 'codex mcp add venus-launcher -- "$HOME/Library/Application Support/.venuslauncher/bin/mcp-venus" mcp');
  const win = L.commands({ platform: 'win32' });
  assert.equal(win.claude, 'claude mcp add --transport stdio --scope user venus-launcher -- "$env:APPDATA\\.venuslauncher\\bin\\mcp-venus.exe" mcp');
  // En el JSON no hay intérprete que expanda variables: va la forma que la persona reconoce
  assert.equal(JSON.parse(win.desktopJson).mcpServers['venus-launcher'].command, '%APPDATA%\\.venuslauncher\\bin\\mcp-venus.exe');
  assert.equal(win.desktopFile, '%APPDATA%\\Claude\\claude_desktop_config.json');
  assert.equal(L.commands({ platform: 'darwin' }).desktopFile, '~/Library/Application Support/Claude/claude_desktop_config.json');
});

test('argumentos para conectar sin pasar por un intérprete', () => {
  assert.deepEqual(L.claudeAddArgs('/bin/mcp venus'), ['mcp', 'add', '--transport', 'stdio', '--scope', 'user', 'venus-launcher', '--', '/bin/mcp venus', 'mcp']);
  assert.deepEqual(L.claudeRemoveArgs(), ['mcp', 'remove', 'venus-launcher', '--scope', 'user']);
  assert.deepEqual(L.codexAddArgs('/bin/mcp-venus'), ['mcp', 'add', 'venus-launcher', '--', '/bin/mcp-venus', 'mcp']);
  assert.deepEqual(L.codexRemoveArgs(), ['mcp', 'remove', 'venus-launcher']);
});

test('dónde guarda su configuración cada programa', () => {
  assert.equal(L.desktopConfigPath({ platform: 'linux', env: {}, homedir: '/home/ana' }), '/home/ana/.config/Claude/claude_desktop_config.json');
  assert.equal(L.desktopConfigPath({ platform: 'linux', env: { XDG_CONFIG_HOME: '/cfg' }, homedir: '/home/ana' }), '/cfg/Claude/claude_desktop_config.json');
  assert.equal(L.desktopConfigPath({ platform: 'darwin', env: {}, homedir: '/Users/ana' }), '/Users/ana/Library/Application Support/Claude/claude_desktop_config.json');
  assert.equal(L.desktopConfigPath({ platform: 'win32', env: { APPDATA: 'C:\\Users\\Ana\\AppData\\Roaming' }, homedir: 'C:\\Users\\Ana' }), 'C:\\Users\\Ana\\AppData\\Roaming\\Claude\\claude_desktop_config.json');
  assert.equal(L.claudeCodeConfigPath({ env: {}, homedir: '/home/ana', platform: 'linux' }), '/home/ana/.claude.json');
  assert.equal(L.claudeCodeConfigPath({ env: { CLAUDE_CONFIG_DIR: '/otra' }, homedir: '/home/ana', platform: 'linux' }), '/otra/.claude.json');
  assert.equal(L.codexConfigPath({ env: {}, homedir: '/home/ana', platform: 'linux' }), '/home/ana/.codex/config.toml');
});

test('sumar a Claude Desktop conserva los otros servidores y las preferencias', () => {
  const before = JSON.stringify({ globalShortcut: 'Ctrl+Space', mcpServers: { otro: { command: 'npx', args: ['x'] } }, preferences: { a: 1 } });
  const { text, changed } = L.addDesktopEntry(before, '/bin/mcp-venus');
  assert.equal(changed, true);
  const doc = JSON.parse(text);
  assert.deepEqual(Object.keys(doc), ['globalShortcut', 'mcpServers', 'preferences']);
  assert.deepEqual(doc.mcpServers, { otro: { command: 'npx', args: ['x'] }, 'venus-launcher': { command: '/bin/mcp-venus', args: ['mcp'] } });
  assert.equal(doc.preferences.a, 1);
  assert.equal(L.hasDesktopEntry(text), true);
});

test('sumar sobre un archivo vacío o inexistente crea la configuración', () => {
  for (const empty of ['', '   \n', null, undefined]) {
    const { text, changed } = L.addDesktopEntry(empty, '/bin/mcp-venus');
    assert.equal(changed, true);
    assert.deepEqual(JSON.parse(text), { mcpServers: { 'venus-launcher': { command: '/bin/mcp-venus', args: ['mcp'] } } });
  }
});

test('sumar dos veces lo mismo no reescribe el archivo; con otra ruta lo actualiza', () => {
  const first = L.addDesktopEntry('{}', '/bin/mcp-venus').text;
  assert.deepEqual(L.addDesktopEntry(first, '/bin/mcp-venus'), { text: first, changed: false });
  const moved = L.addDesktopEntry(first, '/otra/mcp-venus');
  assert.equal(moved.changed, true);
  assert.equal(JSON.parse(moved.text).mcpServers['venus-launcher'].command, '/otra/mcp-venus');
});

test('un archivo que no es JSON no se pisa: avisa', () => {
  assert.throws(() => L.addDesktopEntry('{ roto', '/bin/mcp-venus'), { code: 'INVALID' });
  assert.throws(() => L.addDesktopEntry('[1, 2]', '/bin/mcp-venus'), { code: 'INVALID' });
  assert.throws(() => L.removeDesktopEntry('{ roto'), { code: 'INVALID' });
  assert.equal(L.hasDesktopEntry('{ roto'), false);
});

test('quitar saca solo la entrada de Venus', () => {
  const start = L.addDesktopEntry(JSON.stringify({ mcpServers: { otro: { command: 'npx' } } }), '/bin/mcp-venus').text;
  const { text, changed } = L.removeDesktopEntry(start);
  assert.equal(changed, true);
  assert.deepEqual(JSON.parse(text), { mcpServers: { otro: { command: 'npx' } } });
  assert.deepEqual(L.removeDesktopEntry(text), { text, changed: false });
  assert.equal(L.hasDesktopEntry(text), false);
});

test('un archivo con marca de orden de bytes se lee igual', () => {
  assert.equal(L.hasDesktopEntry(`\uFEFF${JSON.stringify({ mcpServers: { 'venus-launcher': { command: 'x', args: ['mcp'] } } })}`), true);
});

test('Codex: reconoce la tabla del servidor con o sin comillas', () => {
  assert.equal(L.hasCodexEntry('model = "gpt"\n\n[mcp_servers.venus-launcher]\ncommand = "/bin/mcp-venus"\nargs = ["mcp"]\n'), true);
  assert.equal(L.hasCodexEntry('[mcp_servers."venus-launcher"]\ncommand = "x"\n'), true);
  assert.equal(L.hasCodexEntry('[mcp_servers.otro]\ncommand = "x"\n'), false);
  assert.equal(L.hasCodexEntry('# [mcp_servers.venus-launcher]\n'), false);
  assert.equal(L.hasCodexEntry(''), false);
});
