'use strict';
// data/launchmode.json: lo que el modo Calidad (Electron) y el modo Performance (Rust) se dejan anotado
// (native/docs/protocolo-modos.md §4). Cada programa escribe solo sus claves, releyendo el archivo justo antes y
// conservando todo lo demás; la escritura es atómica (temporal en la misma carpeta, fsync y rename).
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const PROTOCOL = 1;

const filePath = (dataDir) => path.join(dataDir, 'data', 'launchmode.json');
const isObject = (v) => Boolean(v) && typeof v === 'object' && !Array.isArray(v);

// Contenido crudo. Archivo ausente = objeto vacío; uno que no se puede interpretar también, pero queda marcado
// para apartarlo antes de reemplazarlo. Un error de lectura que no sea "no existe" se propaga: no se pisa a ciegas.
function readRaw(dataDir) {
  let text;
  try {
    text = fs.readFileSync(filePath(dataDir), 'utf8');
  } catch (err) {
    if (err.code === 'ENOENT' || err.code === 'ENOTDIR') return { raw: {}, corrupt: false };
    throw err;
  }
  try {
    const data = JSON.parse(text);
    if (isObject(data)) return { raw: data, corrupt: false };
  } catch {
    /* se trata como ausente */
  }
  return { raw: {}, corrupt: text.trim() !== '' };
}

// Vista con los valores por defecto del protocolo: protocol 0, preferred "quality" y secciones vacías.
function view(raw) {
  return {
    protocol: Number.isInteger(raw.protocol) ? raw.protocol : 0,
    preferred: raw.preferred === 'performance' ? 'performance' : 'quality',
    quality: isObject(raw.quality) ? raw.quality : {},
    performance: isObject(raw.performance) ? raw.performance : {},
    handover: isObject(raw.handover) ? raw.handover : null,
  };
}

function read(dataDir) {
  try {
    return view(readRaw(dataDir).raw);
  } catch {
    return view({});
  }
}

function writeAtomic(file, data) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.${process.pid}.${crypto.randomBytes(4).toString('hex')}.tmp`;
  try {
    const fd = fs.openSync(tmp, 'w');
    try {
      fs.writeFileSync(fd, JSON.stringify(data, null, 2));
      try {
        fs.fsyncSync(fd);
      } catch {
        /* sistema de archivos sin fsync */
      }
    } finally {
      fs.closeSync(fd);
    }
    fs.renameSync(tmp, file);
  } catch (err) {
    fs.rmSync(tmp, { force: true });
    throw err;
  }
}

// Relee, aplica change(raw, vista) sobre el contenido crudo y guarda. Devuelve false sin escribir si el archivo
// es de un protocolo más nuevo que este (§4.1: se actúa como si el otro programa no existiera).
function patch(dataDir, change) {
  const file = filePath(dataDir);
  const { raw, corrupt } = readRaw(dataDir);
  if (view(raw).protocol > PROTOCOL) return false;
  change(raw, view(raw));
  raw.protocol = PROTOCOL;
  if (corrupt) fs.renameSync(file, `${file}.corrupt-${Date.now()}`);
  writeAtomic(file, raw);
  return true;
}

// Cambia claves de una sección sin perder las que escribió el otro programa ni las desconocidas.
function assignSection(raw, name, values) {
  raw[name] = { ...(isObject(raw[name]) ? raw[name] : {}), ...values };
}

module.exports = { PROTOCOL, filePath, read, patch, assignSection };
