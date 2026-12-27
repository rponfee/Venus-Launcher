'use strict';
// Reglas de launch.js que el modo Performance (native/venus-core) repite: los mismos casos están en las pruebas de
// settings.rs, instances.rs y jvm.rs. Si cambia una regla acá, cambia allá.
// node --test "src/main/core/test/launch-args.test.js"
const test = require('node:test');
const assert = require('node:assert/strict');
const { wholeNumber, splitArgs } = require('../launch');

test('wholeNumber: megabytes y píxeles son enteros mayores que cero', () => {
  for (const [value, expected] of [
    [2048, 2048],
    ['2048', 2048],
    [' 4096 ', 4096],
    [1.08e3, 1080],
    ['0x10', 16],
    [1280.5, 1280],
    ['6144.9', 6144],
    [3000.5, 3000],
    [5000000000, 0xffffffff],
    [1e300, 0xffffffff],
  ]) {
    assert.equal(wholeNumber(value), expected, JSON.stringify(value));
  }
});

test('wholeNumber: lo que no es un número mayor que cero cuenta como sin dato', () => {
  for (const value of [0, 0.9, -2048, '-5', 'mucho', '', '  ', 'Infinity', NaN, null, undefined, true, false, [2048], { mb: 2048 }]) {
    assert.equal(wholeNumber(value), 0, JSON.stringify(value));
  }
});

test('splitArgs: respeta comillas y separa por el \\s de JavaScript', () => {
  assert.deepEqual(splitArgs(''), []);
  assert.deepEqual(splitArgs('-Xss4M  -Dfoo=bar'), ['-Xss4M', '-Dfoo=bar']);
  assert.deepEqual(splitArgs('\'-Da=b c\' "" fin'), ['-Da=b c', '', 'fin']);
  assert.deepEqual(splitArgs('-Da="b c"'), ['-Da="b', 'c"']);
  // Un BOM pegado al copiar se descarta; U+0085 no separa.
  assert.deepEqual(splitArgs('\ufeff-Dx'), ['-Dx']);
  assert.deepEqual(splitArgs('-Da\u0085-Db'), ['-Da\u0085-Db']);
});
