'use strict';
// Arranque del modo Calidad según el cambio de modo (protocolo §3.6): ayudante, modo Performance abierto,
// traspaso sin confirmar, --quality y redirección al modo preferido. Sin Electron y sin ejecutar nada.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { EventEmitter } = require('events');
const boot = require('../boot');
const { tempDir, writeState, readState } = require('./helpers');

const PID = 1000; // este Electron
const NOW = 1_766_800_000_000;
const QUALITY = { exec: '/opt/venus/venus-launcher', args: [] };
const BIN = { available: true, path: '/datos/bin/venus-performance-0.1.0', version: '0.1.0', reason: null };

// Arma el contexto de decide(): PIDs vivos de mentira, reloj fijo y un spawn que anota lo que le piden.
function setup(t, { stateFile, alive = [], argv = [], bin = BIN, spawnPid = 4242, ...rest } = {}) {
  const dataDir = tempDir(t);
  if (stateFile !== undefined) writeState(dataDir, stateFile);
  const log = { spawned: [], resolved: 0, waits: [] };
  const live = new Set(alive);
  const ctx = {
    argv: ['/opt/venus/venus-launcher', ...argv],
    dataDir,
    pid: PID,
    now: () => NOW,
    env: { HOME: '/home/u' },
    quality: QUALITY,
    isProgram: (pid) => live.has(pid),
    waitSync: (done, ms) => {
      log.waits.push(ms);
      return done();
    },
    resolveBinary: () => {
      log.resolved++;
      return bin;
    },
    spawn: (file, args, options) => {
      const child = new EventEmitter();
      child.pid = spawnPid;
      child.unref = () => {};
      log.spawned.push({ file, args, options });
      return child;
    },
    ...rest,
  };
  return { ctx, dataDir, log, live };
}

const stateExists = (dataDir) => fs.existsSync(path.join(dataDir, 'data', 'launchmode.json'));
// Lo que anota un arranque normal antes de volver a mirar si el modo Performance abrió (exclusión, §3.4).
const OPEN = { pid: PID, startedAt: NOW };

test('--venus-auth: rama del ayudante y nada más (ni lee ni escribe el estado)', (t) => {
  const { ctx, dataDir, log } = setup(t, { argv: ['--venus-auth=msa-abc', '--quality'], stateFile: { protocol: 1, preferred: 'performance' } });
  assert.deepEqual(boot.decide(ctx), { mode: 'helper', authId: 'msa-abc' });
  assert.deepEqual(readState(dataDir), { protocol: 1, preferred: 'performance' });
  assert.equal(log.resolved, 0);
  assert.deepEqual(boot.decide({ ...ctx, argv: ['venus', '--venus-auth'] }), { mode: 'helper', authId: null });
});

test('capturas de desarrollo: arranque normal sin tocar el estado compartido', (t) => {
  const { ctx, dataDir, log } = setup(t, { disabled: true, stateFile: { protocol: 1, preferred: 'performance', performance: { pid: 77 } }, alive: [77] });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
  assert.equal(log.resolved, 0);
  assert.deepEqual(readState(dataDir), { protocol: 1, preferred: 'performance', performance: { pid: 77 } });
});

test('primer arranque, sin archivo: normal y se anota como abierto', (t) => {
  const { ctx, dataDir, log } = setup(t);
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
  assert.deepEqual(readState(dataDir), { quality: OPEN, protocol: 1 });
  assert.equal(log.resolved, 0);
});

test('exclusión: si el modo Performance abre mientras este se anota, este se retira y no continúa', (t) => {
  const file = { protocol: 1, preferred: 'quality', performance: { pid: 77 } };
  const { ctx, dataDir, live } = setup(t, { stateFile: file });
  // El modo Performance pasa su chequeo (todavía no hay quality.pid) y se anota justo después de que este mira.
  let looks = 0;
  ctx.isProgram = (pid) => {
    if (pid === 77 && ++looks === 2) live.add(77);
    return live.has(pid);
  };
  assert.deepEqual(boot.decide(ctx), { mode: 'blocked' });
  const st = readState(dataDir);
  assert.equal(st.quality.pid, null, 'no queda anotado como abierto');
  assert.deepEqual(st.performance, { pid: 77 });
});

test('el modo Performance está abierto y su ventana atiende el pedido de mostrarse: se la trae al frente y se sale sin avisar', (t) => {
  const file = { protocol: 1, preferred: 'performance', performance: { pid: 77, capabilities: ['play', 'handover', 'raise'] } };
  const raised = [];
  const { ctx, dataDir } = setup(t, { stateFile: file, alive: [77], raise: (pid) => raised.push(pid) > 0 });
  assert.deepEqual(boot.decide(ctx), { mode: 'exit' });
  assert.deepEqual(raised, [77]);
  assert.deepEqual(readState(dataDir), file, 'sin escribir nada');

  // Si el pedido no se pudo mandar, o esta copia traía un enlace que así se perdería, queda el cuadro del sistema.
  assert.deepEqual(boot.decide({ ...ctx, raise: () => false }), { mode: 'blocked' });
  assert.deepEqual(boot.decide({ ...ctx, argv: [...ctx.argv, 'venus://modpack/abc'] }), { mode: 'blocked' });
  assert.deepEqual(raised, [77], 'con un enlace no se pide nada');
  // Una versión del modo Performance que no declara "raise" no recibe la señal (la terminaría).
  writeState(dataDir, { ...file, performance: { pid: 77, capabilities: ['play', 'handover'] } });
  assert.deepEqual(boot.decide(ctx), { mode: 'blocked' });
  assert.deepEqual(raised, [77]);
});

test('el modo Performance está abierto: Calidad no continúa y no escribe nada', (t) => {
  const file = { protocol: 1, preferred: 'performance', performance: { pid: 77, startedAt: NOW - 5000 }, handover: null };
  const { ctx, dataDir, log } = setup(t, { stateFile: file, alive: [77], argv: ['--quality'] });
  assert.deepEqual(boot.decide(ctx), { mode: 'blocked' });
  assert.deepEqual(readState(dataDir), file);
  assert.equal(log.spawned.length, 0);
});

test('un performance.pid viejo (proceso muerto) no bloquea', (t) => {
  const { ctx } = setup(t, { stateFile: { protocol: 1, preferred: 'quality', performance: { pid: 77 } } });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
});

test('--wait-pid: espera hasta 15 s a que termine el modo Performance que nos abrió', (t) => {
  const { ctx, log, live } = setup(t, { argv: ['--quality', '--wait-pid=77'], stateFile: { protocol: 1, preferred: 'quality', performance: { pid: 77 } }, alive: [77] });
  ctx.waitSync = (done, ms) => {
    log.waits.push(ms);
    assert.equal(done(), false, 'todavía vive');
    live.delete(77); // termina mientras se espera
    return done();
  };
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
  assert.deepEqual(log.waits, [boot.WAIT_PID_MS]);
  assert.equal(boot.WAIT_PID_MS, 15000);
});

test('--wait-pid: si no termina a tiempo, el modo Performance sigue abierto', (t) => {
  const { ctx } = setup(t, { argv: ['--quality', '--wait-pid=77'], stateFile: { protocol: 1, performance: { pid: 77 } }, alive: [77] });
  assert.deepEqual(boot.decide(ctx), { mode: 'blocked' });
});

test('anti-encierro: traspaso sin confirmar y el modo Performance ya no está → vuelve a preferir Calidad y avisa', (t) => {
  const { ctx, dataDir, log } = setup(t, {
    stateFile: {
      protocol: 1,
      preferred: 'performance',
      performance: { exec: '/b/venus-performance', pid: 77, startedAt: NOW - 2000, readyAt: null },
      handover: { to: 'performance', at: NOW - 3000, fromPid: 900 },
    },
  });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: 'handoverFailed' });
  const st = readState(dataDir);
  assert.equal(st.preferred, 'quality');
  assert.equal(st.handover, null);
  assert.equal(st.performance.pid, 77, 'la sección del otro programa no se toca');
  assert.deepEqual(log.waits, [], 'llegó a anotarse y se fue: no hay nada que esperar');
  assert.equal(log.resolved, 0, 'no vuelve a redirigir');
});

test('anti-encierro: un traspaso viejo que nunca se anotó también se da por fallado', (t) => {
  const { ctx, dataDir, log } = setup(t, { stateFile: { protocol: 1, preferred: 'performance', handover: { to: 'performance', at: NOW - boot.HANDOVER_GRACE_MS - 1, fromPid: 900 } } });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: 'handoverFailed' });
  assert.deepEqual(log.waits, []);
  assert.equal(readState(dataDir).preferred, 'quality');
});

test('traspaso recién hecho por otra copia (doble clic): espera a que el modo Performance se anote y sale sin avisar', (t) => {
  const file = { protocol: 1, preferred: 'performance', performance: { pid: null, startedAt: NOW - 60000 }, handover: { to: 'performance', at: NOW - 400, fromPid: 900 } };
  const { ctx, dataDir, log, live } = setup(t, { stateFile: file });
  ctx.waitSync = (done, ms) => {
    log.waits.push(ms);
    writeState(dataDir, { ...file, performance: { pid: 77, startedAt: NOW - 100 } });
    live.add(77);
    return done();
  };
  assert.deepEqual(boot.decide(ctx), { mode: 'exit' });
  assert.deepEqual(log.waits, [boot.HANDOVER_GRACE_MS - 400], 'solo lo que queda del margen');
  assert.equal(readState(dataDir).preferred, 'performance', 'no se da por fallado');
  assert.equal(log.spawned.length, 0);
});

test('traspaso recién hecho y esta copia venía con un link: se avisa que el modo Performance está abierto', (t) => {
  const file = { protocol: 1, preferred: 'performance', handover: { to: 'performance', at: NOW - 400, fromPid: 900 } };
  const { ctx, dataDir, live } = setup(t, { stateFile: file, argv: ['venus://modpack/abc'] });
  ctx.waitSync = (done) => {
    writeState(dataDir, { ...file, performance: { pid: 77 } });
    live.add(77);
    return done();
  };
  assert.deepEqual(boot.decide(ctx), { mode: 'blocked' });
});

test('traspaso recién hecho que no llega a abrirse en el margen: fallado', (t) => {
  const { ctx, dataDir, log } = setup(t, { stateFile: { protocol: 1, preferred: 'performance', handover: { to: 'performance', at: NOW - 400, fromPid: 900 } } });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: 'handoverFailed' });
  assert.equal(log.waits.length, 1);
  assert.deepEqual(readState(dataDir), { protocol: 1, preferred: 'quality', handover: null, quality: OPEN });
});

test('la copia que hizo el traspaso todavía se está cerrando: ni se da por fallado ni se redirige otra vez', (t) => {
  const file = { protocol: 1, preferred: 'performance', quality: { pid: 900 }, handover: { to: 'performance', at: NOW - 30000, fromPid: 900 } };
  const { ctx, dataDir, log } = setup(t, { stateFile: file, alive: [900] });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
  assert.deepEqual(readState(dataDir), file);
  assert.equal(log.resolved, 0);
  assert.deepEqual(log.waits, [boot.HANDOVER_EXIT_MS], 'se la espera lo que puede tardar su cierre');
});

test('la copia que hizo el traspaso termina de cerrarse mientras se la espera: el modo Performance abre y esta sale', (t) => {
  const file = { protocol: 1, preferred: 'performance', quality: { pid: 900 }, handover: { to: 'performance', at: NOW - 400, fromPid: 900 } };
  const { ctx, dataDir, log, live } = setup(t, { stateFile: file, alive: [900] });
  ctx.waitSync = (done, ms) => {
    log.waits.push(ms);
    if (ms === boot.HANDOVER_EXIT_MS) live.delete(900); // la primera copia terminó de cerrarse
    else {
      writeState(dataDir, { ...file, performance: { pid: 77, startedAt: NOW - 100 } }); // y el modo Performance se anotó
      live.add(77);
    }
    return done();
  };
  assert.deepEqual(boot.decide(ctx), { mode: 'exit' });
  assert.deepEqual(log.waits, [boot.HANDOVER_EXIT_MS, boot.HANDOVER_GRACE_MS - 400]);
  assert.equal(readState(dataDir).preferred, 'performance', 'el traspaso en curso no se da por fallado');
  assert.equal(log.spawned.length, 0);
});

test('la salida de emergencia (--quality --perf-failed) espera a la copia que hizo el cambio de modo y muestra el aviso', (t) => {
  const file = { protocol: 1, preferred: 'performance', quality: { pid: 900 }, performance: { pid: null }, handover: { to: 'performance', at: NOW - 900, fromPid: 900 } };
  const { ctx, dataDir, log, live } = setup(t, { stateFile: file, alive: [900], argv: ['--quality', '--perf-failed', '--wait-pid=77'] });
  ctx.waitSync = (done, ms) => {
    log.waits.push(ms);
    if (ms === boot.HANDOVER_EXIT_MS) live.delete(900);
    return done();
  };
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: 'perfFailed' });
  assert.deepEqual(log.waits, [boot.WAIT_PID_MS, boot.HANDOVER_EXIT_MS]);
  const st = readState(dataDir);
  assert.equal(st.preferred, 'quality');
  assert.equal(st.handover, null);
  assert.deepEqual(st.quality, OPEN, 'la copia anterior ya no está: esta queda anotada');
});

test('--perf-failed: avisa que el modo Performance no pudo abrir su ventana y deja Calidad como preferido', (t) => {
  const { ctx, dataDir, log } = setup(t, {
    argv: ['--quality', '--perf-failed', '--wait-pid=77'],
    stateFile: { protocol: 1, preferred: 'performance', performance: { pid: null, startedAt: NOW - 50 }, handover: { to: 'performance', at: NOW - 900, fromPid: 900 } },
  });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: 'perfFailed' });
  assert.deepEqual(log.waits, [boot.WAIT_PID_MS], 'solo la espera de --wait-pid');
  const st = readState(dataDir);
  assert.equal(st.preferred, 'quality');
  assert.equal(st.handover, null);
});

test('--quality: abre Calidad y deja preferred = "quality"', (t) => {
  const { ctx, dataDir, log } = setup(t, { argv: ['--quality'], stateFile: { protocol: 1, preferred: 'performance', performance: { pid: null, readyAt: 5 } } });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
  assert.deepEqual(readState(dataDir), { protocol: 1, preferred: 'quality', performance: { pid: null, readyAt: 5 }, quality: OPEN });
  assert.equal(log.resolved, 0);
});

test('--quality con Calidad ya preferido no toca la preferencia', (t) => {
  const { ctx, dataDir } = setup(t, { argv: ['--quality'] });
  boot.decide(ctx);
  assert.deepEqual(readState(dataDir), { quality: OPEN, protocol: 1 });
});

test('capturas de desarrollo sin archivo: no se crea nada', (t) => {
  const { ctx, dataDir } = setup(t, { disabled: true });
  boot.decide(ctx);
  assert.equal(stateExists(dataDir), false);
});

test('modo preferido Performance: anota el traspaso, lanza el binario y sale cuando nació', async (t) => {
  const { ctx, dataDir, log } = setup(t, { stateFile: { protocol: 1, preferred: 'performance', performance: { pid: null, startedAt: 5, readyAt: 9 }, handover: null } });
  fs.writeFileSync(path.join(dataDir, 'data', 'settings.json'), JSON.stringify({ language: 'pt' }));
  const out = boot.decide(ctx);
  assert.equal(out.mode, 'handover');
  assert.equal(typeof out.started.then, 'function');
  assert.deepEqual(log.spawned, [
    {
      file: BIN.path,
      args: [`--data-dir=${path.resolve(dataDir)}`, '--quality-exec=/opt/venus/venus-launcher', `--wait-pid=${PID}`, '--lang=pt'],
      options: { detached: true, stdio: 'ignore', env: { HOME: '/home/u' }, cwd: dataDir },
    },
  ]);
  assert.deepEqual(readState(dataDir), {
    protocol: 1,
    preferred: 'performance',
    performance: { pid: null, startedAt: 5, readyAt: 9, exec: BIN.path, version: '0.1.0' },
    handover: { to: 'performance', at: NOW, fromPid: PID },
  });
});

test('modo preferido Performance en desarrollo: pasa la carpeta del proyecto como --quality-arg', (t) => {
  const { ctx, log } = setup(t, { stateFile: { protocol: 1, preferred: 'performance' }, quality: { exec: '/p/electron', args: ['/p'] } });
  assert.equal(boot.decide(ctx).mode, 'handover');
  assert.deepEqual(log.spawned[0].args.slice(1, 3), ['--quality-exec=/p/electron', '--quality-arg=/p']);
  assert.equal(log.spawned[0].args.at(-1), '--lang=es', 'sin ajustes guardados: español');
});

test('el binario no arrancó: se borra el traspaso y se sigue en Calidad', (t) => {
  const { ctx, dataDir, log } = setup(t, { stateFile: { protocol: 1, preferred: 'performance' }, spawnPid: null });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
  assert.equal(log.spawned.length, 1);
  const st = readState(dataDir);
  assert.equal(st.handover, null);
  assert.equal(st.preferred, 'performance', 'la preferencia queda: se prueba otra vez en el arranque siguiente');
});

test('spawn que lanza una excepción: también se sigue en Calidad', (t) => {
  const { ctx, dataDir } = setup(t, { stateFile: { protocol: 1, preferred: 'performance' } });
  ctx.spawn = () => {
    throw new Error('EACCES');
  };
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
  assert.equal(readState(dataDir).handover, null);
});

test('sin binario disponible: Calidad, sin anotar ningún traspaso', (t) => {
  const file = { protocol: 1, preferred: 'performance' };
  const { ctx, dataDir, log } = setup(t, { stateFile: file, bin: { available: false, path: null, version: null, reason: 'missing' } });
  assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null });
  assert.equal(log.resolved, 1);
  assert.equal(log.spawned.length, 0);
  assert.deepEqual(readState(dataDir), { ...file, quality: OPEN });
});

test('actualizaciones: quien prefiere el modo Performance y hace más de una semana que no abre este launcher lo abre una vez acá', (t) => {
  const week = boot.UPDATE_CHECK_MS;
  const file = (startedAt) => ({ protocol: 1, preferred: 'performance', quality: { pid: null, startedAt } });
  const old = setup(t, { stateFile: file(NOW - week - 1), autoUpdates: true });
  assert.deepEqual(boot.decide(old.ctx), { mode: 'normal', notice: 'updateCheck' });
  assert.equal(old.log.spawned.length, 0);
  const st = readState(old.dataDir);
  assert.equal(st.preferred, 'performance', 'la preferencia no cambia');
  assert.deepEqual(st.quality, OPEN);
  // Ya quedó anotada la apertura de hoy: la próxima vez vuelve al modo Performance.
  assert.equal(boot.decide({ ...old.ctx, isProgram: () => false }).mode, 'handover');

  const recent = setup(t, { stateFile: file(NOW - week + 1000), autoUpdates: true });
  assert.equal(boot.decide(recent.ctx).mode, 'handover', 'dentro de la semana se redirige como siempre');
  const off = setup(t, { stateFile: file(NOW - 5 * week), autoUpdates: false });
  assert.equal(boot.decide(off.ctx).mode, 'handover', 'con las actualizaciones automáticas desactivadas no hay nada que buscar');
  const unknown = setup(t, { stateFile: { protocol: 1, preferred: 'performance' }, autoUpdates: true });
  assert.equal(boot.decide(unknown.ctx).mode, 'handover', 'sin fecha anotada no se inventa un plazo');
  const preferred = setup(t, { stateFile: { protocol: 1, preferred: 'quality', quality: { pid: null, startedAt: 1 } }, autoUpdates: true });
  assert.deepEqual(boot.decide(preferred.ctx), { mode: 'normal', notice: null }, 'quien usa el modo Calidad no recibe ningún aviso');
});

test('readAutoUpdates: activado salvo que el usuario lo haya desactivado', (t) => {
  const dir = tempDir(t);
  assert.equal(boot.readAutoUpdates(dir), true, 'sin ajustes: el valor por defecto');
  fs.mkdirSync(path.join(dir, 'data'));
  const save = (data) => fs.writeFileSync(path.join(dir, 'data', 'settings.json'), JSON.stringify(data));
  save({ privacy: { decided: true } });
  assert.equal(boot.readAutoUpdates(dir), true);
  save({ privacy: { autoUpdates: true } });
  assert.equal(boot.readAutoUpdates(dir), true);
  save({ privacy: { autoUpdates: false } });
  assert.equal(boot.readAutoUpdates(dir), false);
  save({ privacy: { autoUpdates: null } });
  assert.equal(boot.readAutoUpdates(dir), false, 'como el actualizador: solo vale un true');
});

test('macOS (defer): el traspaso queda preparado y no se lanza hasta saber si vino un enlace', async (t) => {
  const file = { protocol: 1, preferred: 'performance', performance: { pid: null }, handover: null };
  const { ctx, dataDir, log } = setup(t, { stateFile: file, defer: true });
  const out = boot.decide(ctx);
  assert.equal(out.mode, 'deferred');
  assert.equal(log.resolved, 1, 'el binario ya se comprobó');
  assert.equal(log.spawned.length, 0, 'todavía no se lanzó nada');
  assert.deepEqual(readState(dataDir), file, 'ni se anotó el traspaso');

  assert.equal(typeof out.launch().then, 'function');
  assert.equal(log.spawned.length, 1);
  assert.deepEqual(readState(dataDir).handover, { to: 'performance', at: NOW, fromPid: PID });

  // Sin binario no hay nada que postergar: arranque normal.
  const none = setup(t, { stateFile: file, defer: true, bin: { available: false, path: null, version: null, reason: 'missing' } });
  assert.deepEqual(boot.decide(none.ctx), { mode: 'normal', notice: null });
});

test('macOS (runDeferred): con un enlace se vuelve a abrir en Calidad con ese enlace; sin enlace se hace el traspaso', async () => {
  const run = async ({ url = null, launch }) => {
    const log = [];
    await boot.runDeferred({
      whenReady: () => Promise.resolve(log.push('ready')),
      wait: () => Promise.resolve(log.push('wait')),
      getUrl: () => url,
      launch: () => {
        log.push('launch');
        return launch();
      },
      relaunch: (args) => log.push(`relaunch ${args.join(' ')}`),
      exit: () => log.push('exit'),
    });
    return log;
  };
  assert.deepEqual(await run({ url: 'venus://modpack/abc', launch: () => Promise.resolve() }), ['ready', 'wait', 'relaunch venus://modpack/abc'], 'el enlace no se pierde y no se redirige');
  assert.deepEqual(await run({ launch: () => Promise.resolve() }), ['ready', 'wait', 'launch', 'exit']);
  assert.deepEqual(await run({ launch: () => Promise.reject(new Error('ENOENT')) }), ['ready', 'wait', 'launch', 'exit'], 'como el traspaso de siempre: el arranque siguiente lo da por fallado');
  assert.deepEqual(await run({ launch: () => null }), ['ready', 'wait', 'launch', 'relaunch --quality --perf-failed'], 'no arrancó: Calidad con el aviso');
});

test('no se redirige con un link venus://, --play-instance, la prueba de humo, otra copia de Calidad abierta o un protocolo más nuevo', (t) => {
  const cases = [
    { argv: ['venus://server/play.example.org'] },
    { argv: ['--play-instance=fabric-1.21'] },
    { smoke: true },
    { stateFile: { protocol: 1, preferred: 'performance', quality: { pid: 900 } }, alive: [900] },
    { stateFile: { protocol: 2, preferred: 'performance' } },
  ];
  for (const c of cases) {
    const { ctx, dataDir, log } = setup(t, { stateFile: { protocol: 1, preferred: 'performance' }, ...c });
    const before = readState(dataDir);
    assert.deepEqual(boot.decide(ctx), { mode: 'normal', notice: null }, JSON.stringify(c));
    assert.equal(log.resolved, 0, JSON.stringify(c));
    // Lo único que cambia es la anotación de que este launcher abrió; con otra copia ya abierta, o con un protocolo
    // más nuevo, ni eso.
    const untouched = Boolean(c.alive) || before.protocol > 1;
    assert.deepEqual(readState(dataDir), untouched ? before : { ...before, quality: OPEN }, JSON.stringify(c));
  }
});

test('el quality.pid propio (anotado en un arranque anterior con el mismo PID) no cuenta como otra copia', (t) => {
  const { ctx } = setup(t, { stateFile: { protocol: 1, preferred: 'performance', quality: { pid: PID } }, alive: [PID] });
  assert.equal(boot.decide(ctx).mode, 'handover');
});

test('readLanguage: idioma de los ajustes o español', (t) => {
  const dir = tempDir(t);
  assert.equal(boot.readLanguage(dir), 'es');
  fs.mkdirSync(path.join(dir, 'data'));
  fs.writeFileSync(path.join(dir, 'data', 'settings.json'), JSON.stringify({ language: null }));
  assert.equal(boot.readLanguage(dir), 'es');
  fs.writeFileSync(path.join(dir, 'data', 'settings.json'), JSON.stringify({ language: 'ja' }));
  assert.equal(boot.readLanguage(dir), 'ja');
});
