# Contrato: lanzamiento

Abrev.: L=src/main/core/launch.js, G=src/main/core/game.js, P=src/main/core/platform.js, M=src/main/core/minecraft.js, I=src/main/core/instances.js, R=src/main/core/rules.js. Solo lectura; nada se ejecutó.

## 0. Entrada
ipc.js:322-326: `accounts.getLaunchAccount()` → guarda `selectedInstance` → `game.start(id,{account,settings,quickPlay,launcherVersion})`. account={type:"msa"|"offline",name,uuid,accessToken,clientId,xuid} (accounts.js:426,450).

## 1. game.start (G:146-281)
1. Rechaza si ya corre (mapa en memoria, G:15,147-152).
2. `instances.prepare` → {instance,resolved,javaPath} (G:168-172; I:465-524): instala el loader si falta; arranque rápido si `<inst>/.venus/prepared.json` {v,versionId,hash,verifiedAt,javaPath,…} tiene <7 días, el hash coincide y `quickVerify` pasa (I:405-426; M:186-205,394-410); si no, `installVersion` descarga jar, librerías, log config y assets (M:352-390). Java: `instance.java.path` si existe; si no el cacheado o el runtime oficial (I:449-461).
3. Hooks `beforeLaunch` (G:174-195): bloquean, avisan o dan memoria.
4. Memoria: `instance.memory` si `override`; si no la del hook; si no `settings.memory` (G:198). Ventana: `instance.window` si `override`, si no `settings.window` (G:199). Args de usuario: `settings.jvmArgs+" "+instance.java.args` (G:200). Preset: `instance.java.preset||settings.jvmPreset` (G:213).
5. `java -version` → major (G:205; java.js:140-150).

## 2. `resolved` (M:117-170)
Cadena hijo→raíz recorrida raíz→hijo: `mainClass` y `minecraftArguments` del hijo ganan; `arguments.jvm`/`.game` se concatenan (raíz primero); `arguments["default-user-jvm"]` → `defaultUserJvm`. Librerías: hijo primero, sin duplicados por group:artifact:classifier, filtradas por `rules` y `clientreq` (M:154-166). Si un hijo trae `arguments.game` con `${auth_player_name}` y ningún hijo tiene `minecraftArguments`, se anula el del padre (M:108-114,153).

## 3. buildCommand (L:132-220)
a) Nativos: `<root>/natives/<resolved.id>` (paths.js:38). `extractNatives` solo descomprime librerías de formato viejo `natives[os]` (excluye `extract.exclude` o `META-INF/`; marcador `.extracted`) (M:237-259,413-433). Crea subcarpetas `java jna lwjgl netty` (L:136), el gameDir y los recursos pre-1.6 (L:137-138).
b) Classpath: archivos `classpath:true` en el orden de `resolved.libraries` (dedup por ruta en minúsculas, M:264-276) y AL FINAL el jar: `versions/<id>/<id>.jar` si existe, si no `versions/<rootId>/<rootId>.jar` (L:140-145). Separador `:` (`;` en Windows) (util.js:8).
c) features (L:150-157): is_demo_user=false; has_custom_resolution=ancho&&alto.
d) Variables (L:160-188): las de Mojang, con version_name=resolved.id; auth_access_token/clientid/auth_xuid="0" si faltan; auth_session=`token:<tok>:<uuid>` (msa) o `-`; user_type "msa"|"legacy"; version_type="Venus Launcher"; user_properties="{}"; resolución 854/480; launcher_name="venus-launcher"; classpath_separator; library_directory; quickPlay*; game_assets (M:338-343); path=`assets/log_configs/<file.id>` (M:345-349). `${x}` desconocida queda literal (R:62-64).
e) JVM: `flattenArgs(arguments.jvm)` con reglas os/arch/versión/features (R:18-60). Si ningún arg contiene `${classpath}` (JSON viejos) se ANTEPONE `legacyJvmArgs` (L:190-191,106-122); en Linux: `-Djava.library.path=${natives_directory}`, los dos `-Dminecraft.launcher.*`, `-cp`, `${classpath}`. Después se sustituye.
f) Extra, en orden (L:194-204): `-Xms<min>M -Xmx<max>M` con min=max(256,min(mem.min||1024,mem.max||4096)) y max=max(min,mem.max||4096); GC del preset; 5 flags UTF-8 (L:37); args de usuario partidos respetando comillas (L:49-55); `logging.client.argument` solo si el archivo existe.
Presets (L:89-102): aikar (L:14-33); zgc (`+ZGenerational` solo Java 21-22; Java<15 → G1); g1=VANILLA_G1 (L:39-46); none=[]; auto (L:80-87): sin `defaultUserJvm` → VANILLA_G1; con él: se aplana, se quitan `-Xms/-Xmx`, se filtra por Java (CompactObjectHeaders≥25, ZGC≥15; L:67-76), se quita ZGC si max<3072 MB o ≤4 hilos, se añade VANILLA_G1 si no queda selector de GC.
g) Juego (L:206-212): `minecraftArguments.split(/\s+/)` (si existe) + `flattenArgs(arguments.game)`; se parte ANTES de sustituir. Añade `--width/--height` si hay resolución y faltan, `--fullscreen`, y `--server/--port` sin quick play.
h) argv=[...jvm, ...extra, mainClass, ...game]; cwd=carpeta de la instancia (L:214-219).

En disco: `26.2.json` trae `default-user-jvm`; el hijo Fabric añade un arg JVM con espacios (`-DFabricMcEmu= …`): argv sin shell.

## 4. Proceso (L:272-303)
`spawn(java,args,{cwd,detached:true,stdio:["ignore","pipe","pipe"],env:{...process.env}})`: grupo propio, entorno heredado sin cambios, sin `unref`. Prioridad opcional (G:271-277). Parar: SIGTERM al grupo `-pid`, SIGKILL a los 4 s, marca `killed` (P:95-130; G:285-304).

## 5. Log
stdout/stderr UTF-8; `LogParser` lee XML `<log4j:Event>` y texto plano (L:223-270); stderr INFO→WARN (L:291-293). Búfer en memoria de 5000 líneas (G:35,74-79), a la UI cada 120 ms (ipc.js:455-465).

## 6. Salida
crash = `code!==0 && code!==null && !killed` (G:234); error de spawn → código -1 (L:295-301). Se registra (salvo `quiet`): `venus-instance.json` lastPlayed, playtime+=ms, launches+=1 (G:242-247); `data/stats.json` sessions[] {instanceId,name,mcVersion,loader=preset||loader,start,end,duration,crashed} (G:248-256; stats.js:84-101,222-235).

## 7. Ventana del launcher
main.js:285-303: `afterLaunch` "minimize" (por defecto, settings.js:31) minimiza, "hide" oculta, otro valor nada; al terminar se muestra si estaba oculta o hubo crash. Cerrar la ventana cierra la app (main.js:345-347); `before-quit` no para el juego (main.js:323-338).

## 8. Añadidos de Venus (opcionales en el MVP)
- `version_type`/`launcher_name` (L:173,178): conservar.
- modules/ingame.js:140-172: paquete `resourcepacks/venus-launcher` (activo por defecto; ingame/pack.js:15-26); mod `mods/venus-badge.jar` solo si `settings.ingame.badge===true` (ingame.js:19-24; ingame/badgemod.js:17-24); marca de ventana solo Windows (ingame/window.js:1-5; P:14-23).
- Overlay: solo Windows (P:15); su hook solo prepara contadores (modules/overlay.js:572-591).
- Otros hooks: perf (memoria automática si `memoryMode!=="manual"`, modules/perf.js:126-140); crash, cloudsync, share (bloqueos); mixins, capture, snapshots, security, sharedoptions, family (solo vi su registro).

MVP mínimo: §1.2, §2, §3, §4, §6. No leídos: http.js, `java.ensureRuntime`, fórmula de `perf/memory.js`.

## Riesgos
- **Orden de fusión y de classpath**: Los args JVM/juego van raíz primero y luego hijo, pero las librerías van hijo primero y el jar del cliente al final (M:138-166; L:140-145). Invertir cualquiera de los dos rompe Fabric/Forge/NeoForge. El jar preferido es versions/<id>/<id>.jar (copia del vanilla con el nombre del loader, M:380-388); si falta se usa el de rootId.
- **Argumentos con espacios**: El JSON de Fabric instalado en la PC de desarrollo trae un arg JVM con espacios internos. En Rust hay que pasar cada elemento como un argv (Command::arg), nunca unir y volver a partir. Solo los args del usuario se parten, y con la regla de comillas de L:49-55. minecraftArguments se parte por espacios ANTES de sustituir (L:207-209); hacerlo al revés rompe rutas con espacios.
- **Flags de GC incompatibles con el Java real**: El preset auto toma default-user-jvm del JSON (en 26.2 incluye -XX:+UseCompactObjectHeaders, solo Java>=25). El filtro depende de conocer el major; si `java -version` no se puede leer, javaMajor queda vacío y NO se filtra nada (L:68), con lo que la JVM puede no arrancar. El modo Rust necesita detectar el major de forma fiable (o leer el archivo release del runtime).
- **Memoria distinta entre los dos modos**: Con memoryMode auto (valor real en la PC de desarrollo) el modo Calidad no usa settings.memory tal cual: el hook de perf lo recalcula por instancia según RAM total/libre y cantidad de mods (modules/perf.js:126-140; modules/perf/memory.js, fórmula `compute` no leída). Si el MVP usa settings.memory directo, la misma instancia arrancará con otro -Xmx que en Calidad.
- **Chequeos previos que el MVP se saltaría**: security.js, family.js (control parental), snapshots.js, sharedoptions.js, mixins.js y capture.js registran hooks que pueden bloquear o modificar el arranque (G:174-195). Solo vi dónde se registran, no qué hacen. Saltarlos puede eludir el control parental o la copia previa al juego que el usuario espera.
- **Escrituras concurrentes sobre los mismos archivos**: venus-instance.json se serializa con un cerrojo en memoria del proceso Electron (I:100-113) y stats.json se guarda desde una caché en memoria (stats.js:203). Si ambos modos están abiertos, el que escriba último pisa al otro. Además 'ya está corriendo' es un mapa en memoria (G:15): un modo no sabe que el otro lanzó la instancia.
- **Registro al salir depende de que el launcher siga vivo**: playtime, launches, lastPlayed y la sesión de stats se escriben en el callback de salida dentro del proceso del launcher (G:230-260). Si el launcher Rust se cierra tras lanzar para liberar RAM, no se registra nada. Inferencia mía, no probada: el juego sobrevive al cierre porque va detached y before-quit no lo detiene (L:275; main.js:323-338).
- **Token de sesión en la línea de comandos**: auth_access_token y auth_session se sustituyen en argv (L:168-169), visibles para otros procesos del usuario; es igual en el launcher actual. El modo Rust no debe volcar argv a logs ni a la consola. Obtener el token exige descifrarlo y renovarlo (accounts.js:422-451), fuera de este mapa.
- **Marcador de arranque rápido compartido**: prepared.json lleva un sha1 de los JSON de toda la cadena con formato exacto `<id>\n<raw>\n` por eslabón, hijo→raíz (M:186-205), y caduca a los 7 días (I:33,405-416). Si Rust lo escribe con otro formato, Calidad lo descartará y reverificará (solo más lento); si Rust confía en uno viejo sin quickVerify, puede lanzar con archivos faltantes.
- **Reglas de os.version y heurística de equipo débil**: Las reglas usan `new RegExp(os.version)` contra os.release() y versionRange numérico (R:23-33); la sintaxis de regex de Rust difiere de la de JS. La heurística 'PC débil' usa os.cpus().length (L:83); otro conteo de hilos en Rust cambiaría la elección ZGC/G1 respecto de Calidad.

## Dudas abiertas
- ¿El modo Rendimiento debe respetar los bloqueos de control parental/seguridad (family.js, security.js)? Si no, sirve para saltárselos.
- ¿Se replica la memoria automática por instancia (modules/perf/memory.js) o se usa settings.memory / instance.memory tal cual?
- Tras pulsar Jugar, ¿el launcher Rust queda abierto (captura log, detecta crash, registra playtime y stats) o se cierra? Si se cierra, ¿se acepta perder ese registro?
- ¿Se permite tener los dos modos abiertos a la vez? Si sí, hace falta un cerrojo en disco para venus-instance.json, stats.json y para saber qué instancia está corriendo.
- ¿El MVP aplica el paquete de recursos de Venus y el mod de la insignia, o deja lo que haya dejado el último arranque desde Calidad?
- ¿Solo Linux por ahora? Windows y macOS suman javaw/taskkill, -XstartOnFirstThread, Rosetta y nativos distintos (L:106-122; P:59-62,95-107).
- ¿Hace falta quick play (entrar directo a un servidor o mundo) y la resolución/pantalla completa por instancia en el MVP?
- ¿El modo Rust debe mostrar el log en vivo (parser de XML log4j) o basta con detectar el código de salida y señalar logs/latest.log de la instancia?

## Decisiones tomadas en el modo Rendimiento
- **Control parental**: con `data/family.json` en `enabled` verdadero, ninguna instancia se lanza desde Rendimiento (`NeedsQuality(ParentalControl)`): los límites de horas y de horario solo los aplica Electron (family.js:173-176). El archivo se lee como lo hace family.js:143-150: ausente o ilegible = sin control, igual que en Calidad.
- **Memoria y ventana (regla única en los dos modos)**: megabytes y píxeles son `wholeNumber` de launch.js: un número o un texto numérico mayor que 0, sin su parte decimal (la interfaz puede guardar `1280.5`, y ni Java ni Minecraft aceptan `-Xmx4096.5M` o `--width 1280.5`) y con tope en 4294967295. Todo lo demás es "sin dato". `memory.override`, `window.override` y `window.fullscreen` valen por su veracidad de JavaScript, tanto en `settings.json` como en `venus-instance.json`.
- **Argumentos de JVM del usuario**: solo texto (`settings.jvmArgs`, `instance.java.args`); se parten con el `\s` de JavaScript (un U+FEFF pegado al copiar se descarta; U+0085 no separa).
- **`${launcher_version}`**: `quality.version` de `launchmode.json`; si falta, la versión del launcher con el que se compiló el binario (`version` de package.json, vía `build.rs`); nunca la versión del crate.
- **Token en el log del juego**: Minecraft 1.7 a 1.8.9 escribe `(Session ID is token:<token>:<uuid>)`. Rendimiento tacha el token (`<oculto>`) en cada línea antes de guardarla, mostrarla en la ventana o escribirla en la salida de `venus play`. Electron no lo tacha, pero ahí la línea solo vive en su consola en memoria.
- **`venus play --dry-run`**: muestra la orden que ejecutaría una partida de verdad. No escribe nada, así que da por hecho lo que esa partida deja en disco antes de armarla: la copia `versions/<id>/<id>.jar` de una versión con loader y el archivo de logging.
- **Cancelar**: se puede hasta el instante antes de ejecutar Java, incluida la espera del ayudante de cuentas. Si el pedido llega cuando Java ya arrancó, la ventana le pide al juego que cierre.
- **Diferencias que quedan con Electron en la orden**: (1) las instancias con un loader fuera del MVP (`babric`, `legacyfabric`, `optifine`) no se lanzan: `needsQuality`; (2) con un `accounts.json` sin `clientId` Electron inventa un UUID distinto en cada lectura (accounts.js:75) y Rendimiento pasa `0`, que es lo que launch.js:170 usa cuando no hay.

