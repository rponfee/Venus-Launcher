#!/bin/sh
# Rehace esperado.json con el código real del launcher de Electron (hace falta `node` en el PATH).
# Uso: regenerar.sh <carpeta fuente del launcher>
# Trabaja sobre una copia temporal de fixture/ (respeta TMPDIR): el oráculo crea carpetas en la carpeta de datos.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
source_dir=$(cd "$1" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -r "$here/fixture" "$work/datos"
# Las rutas absolutas del fixture van como ${RAIZ}.
grep -rl --include=venus-instance.json -F '${RAIZ}' "$work/datos/instances" | while read -r file; do
  sed -i "s|\${RAIZ}|$work/datos|g" "$file"
done
chmod +x "$work"/datos/java/* "$work"/datos/runtime/*/bin/java
msa=msa-0123456789abcdef0123456789abcdef
node "$here/oraculo.js" "$source_dir" "$work/datos" \
  fabric "vanilla con ventana=$msa" vanilla-equipo-chico "forge-viejo=$msa" quilt neoforge \
  | sed "s|$work/datos|\${RAIZ}|g" > "$here/esperado.json"
