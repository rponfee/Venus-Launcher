'use strict';
// Carpetas temporales para las pruebas del cambio de modo (se borran al terminar cada prueba).
const fs = require('fs');
const os = require('os');
const path = require('path');
const crypto = require('crypto');

function tempDir(t, prefix = 'venus-launchmode-') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function writeState(dataDir, data) {
  fs.mkdirSync(path.join(dataDir, 'data'), { recursive: true });
  fs.writeFileSync(path.join(dataDir, 'data', 'launchmode.json'), typeof data === 'string' ? data : JSON.stringify(data, null, 2));
}

function readState(dataDir) {
  return JSON.parse(fs.readFileSync(path.join(dataDir, 'data', 'launchmode.json'), 'utf8'));
}

const sha1 = (data) => crypto.createHash('sha1').update(data).digest('hex');

// Carpeta con binarios de mentira (texto) y su perf-manifest.json, como la que deja scripts/stage-perf.js.
function fakePerfDir(dir, { version = '0.1.0', gui = 'gui-v1', cli = 'cli-v1', manifest = true, ext = '' } = {}) {
  fs.mkdirSync(dir, { recursive: true });
  const files = {};
  for (const [base, body] of [['venus-performance', gui], ['venus', cli]]) {
    if (body === null) continue;
    fs.writeFileSync(path.join(dir, `${base}${ext}`), body);
    files[base] = { size: Buffer.byteLength(body), sha1: sha1(body) };
  }
  if (manifest) fs.writeFileSync(path.join(dir, 'perf-manifest.json'), JSON.stringify({ version, protocol: 1, files }));
  return dir;
}

module.exports = { tempDir, writeState, readState, fakePerfDir, sha1 };
