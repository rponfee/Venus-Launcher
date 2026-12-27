# Contrato: instancias

Rutas relativas a ROOT; `I` = src/main/core/instances.js, `M` = src/main/modules.

## 1. Ubicación
- Raíz de datos: `VENUS_DATA_DIR` > `PORTABLE_EXECUTABLE_DIR/VenusData` > `dataDir` de `<userData>/venus-location.json` > `<appData>/.venuslauncher` (src/main/main.js:37-47).
- Instancia = carpeta `<raíz>/instances/<id>/` (src/main/core/paths.js:32-33). `id` = nombre de carpeta: un segmento ≤255, sin `\ / < > : " | ? *` ni control (I:80-90). Nace como slug del nombre (`[a-z0-9.-]`, ≤40) y, si ya existe, con sufijo `-<4 chars>` (I:241-254, 265-267).
- Metadatos: `<id>/venus-instance.json` (I:29, 97-99). JSON con sangría 2, escritura atómica: `.tmp` + fsync + rename (src/main/core/util.js:88-99).

## 2. Esquema de venus-instance.json
Claves de `create()` (I:269-294), en orden:
- `id` string (al leer manda el nombre de carpeta, I:128)
- `name` string ≤60 (I:147-153)
- `mcVersion` string
- `loader`: `vanilla|fabric|quilt|forge|neoforge|optifine|legacyfabric|babric` (I:35)
- `loaderVersion` string: `"latest"` hasta instalar, luego la concreta (I:274, 478)
- `preset` string|null (`"iris"` = Fabric + Iris, I:263-264, 517)
- `versionId` string|null: id de `<raíz>/versions/<versionId>/<versionId>.json`; en vanilla = `mcVersion` (I:430, 473; paths.js:26)
- `installed` bool
- `icon` string|null: solo URL http(s) (I:278); sin icono la UI dibuja la inicial del nombre (src/renderer/js/ui.js:530-542)
- `group` string ≤40|null: un solo grupo (I:279); la UI solo lo usa al buscar (src/renderer/js/pages/versions/catalog.js:162); el agrupado visible es por loader (catalog.js:240-249)
- `memory` `{override, min, max}` en MB, defecto 1024/4096 (I:280)
- `java` `{path, args, preset?}`: `path` vacío = Java automático (I:281, 450-451); `preset` lo agrega perf (M/perf.js:97)
- `window` `{override, width, height, fullscreen}` (I:282)
- `created`, `lastPlayed` epoch ms (0 = nunca); `playtime` ms acumulados; `launches` entero (I:283-286)
- `modrinth` `{projects:{<id>:registro}, pack|null}` (I:287)
- `cover` `"cover.png"`|null, `coverAt` ms|null: imagen 640x360 en la carpeta de la instancia (M/instancemeta.js:20-23, 81-92)
- `tags` string[] (≤10), `favorite` bool, `notes` `{text, tasks:[{id,text,done}]}` (M/instancemeta/meta.js:36-79)
Opcionales de otros módulos: `look`, `sharedOptions` (ausente = activo; meta.js:14, 149; M/sharedoptions.js:177), `curseforge` (M/curseforge/install.js:142), `share` (M/share.js:169), `mcimport` (M/mcimport.js:208), `serverlist` (M/serverlist/builder.js:317). `update()` mezcla `{...actual, ...parche}` y `memory/java/window` campo a campo (I:216-219): Rust debe conservar toda clave que no conozca.

## 3. Carpeta de juego
- gameDir = la carpeta de la instancia, también `cwd` del proceso (src/main/core/game.js:208; src/main/core/launch.js:137, 163, 218).
- Contenido: `mods resourcepacks shaderpacks screenshots saves logs crash-reports config` (I:48), más `options.txt`, `servers.dat`, `cover.png`, `quickPlay/log.json` (launch.js:183) y `resources/` en pre-1.6 (src/main/core/minecraft.js:323-343).
- `.venus/prepared.json` (arranque rápido): `{v:1, versionId, hash, verifiedAt, javaPath, javaComponent, javaArch}`; vale si coincide `versionId`, tiene menos de 7 días y el hash del JSON de versión no cambió (I:31-33, 386-425, 502-509).
- Fuera de la instancia: nativos en `<raíz>/natives/<resolved.id>` (launch.js:134); `versions libraries assets runtime` son comunes (paths.js:24-31).

## 4. Enumeración y orden
- `list()`: recorre `instances/`, toma directorios de nombre válido y lee su `venus-instance.json`; si falta o no se puede leer, la carpeta se omite (I:116-130).
- Orden del núcleo: `lastPlayed` desc, luego `created` desc (I:131). El IPC añade `running` (src/main/ipc.js:271-274).
- La UI reordena: `recent` (igual + nombre), `name`, `version`, `playtime` (catalog.js:224-237) y sube las favoritas (catalog.js:207-212; pages/versions/list.js:441).

## 5. Qué cambia al jugar
Antes de abrir el juego:
- `instances:launch` guarda `settings.selectedInstance = id` (ipc.js:322-327).
- `prepare()`: si `!installed`, `versionId` nulo o falta el JSON de versión, instala el loader y escribe `versionId`/`loaderVersion`; al final `installed:true`; reescribe `prepared.json` si no hubo arranque rápido (I:472-522).
- Memoria: la de la instancia si `override`; si no, la de un chequeo previo (perf) o `settings.memory`. Args JVM = `settings.jvmArgs` + `java.args` (game.js:198-200, 213).
- Chequeos previos de módulos (game.js:43-46, 174-195): sharedoptions copia `servers.dat` y reescribe `options.txt` (M/sharedoptions.js:176-190); también family (M/family.js:173), security, snapshots, mixins, capture, overlay, ingame.
Al cerrar el juego (game.js:230-259; no en partidas `quiet`):
- `venus-instance.json`: `lastPlayed = fin`, `playtime += fin - inicio`, `launches += 1`. Se escribe al salir, no al iniciar.
- `data/stats.json` (src/main/core/stats.js:11): se agrega a `sessions[]` `{instanceId, name, mcVersion, loader, start, end, duration, crashed}` (stats.js:84-101, 222-234); `loader` = `preset || loader` (game.js:252); `crashed` = código ≠ 0, no nulo y no detenido por el launcher (game.js:234). statsplus suma `code`, `killed`, `reason`, `reasonKind` (M/statsplus.js:262-268; stats.js:74-82). Arranque fallido antes de abrir: `counters.failedLaunches++` (statsplus.js:274-277).
- Raíz de stats.json: `{version:2, firstUse, sessions[], archived|null, milestones{}, milestonesSeen[], counters{failedLaunches}}` (stats.js:70-72); pasadas 10000 sesiones, las viejas se resumen en `archived` (stats.js:12, 205-212).

## 6. Carpeta real (solo estructura)
- 1 instancia, id con forma de slug `<loader>-<versión>`.
- `venus-instance.json`: exactamente las 23 claves de `create()`, en ese orden, ninguna opcional. `loader` fabric, `loaderVersion` concreta, `versionId` = `fabric-loader-<loaderVersion>-<mcVersion>`, `installed` true; `preset/icon/group/cover/coverAt` null; `memory.override` true con min/max en MB; `java` con `path` y `args` vacíos; `window.override` false; `modrinth` `{projects:{}, pack:null}`.
- Carpeta: `.fabric .venus downloads logs mods resourcepacks saves options.txt realms_persistence.json venus-instance.json`. `.venus/` solo trae `prepared.json` con sus 7 claves (`hash` de 40 caracteres, `javaPath` absoluto, `javaArch` null).
- `data/stats.json`: forma de `fresh()`; 1 sesión con las 8 claves base + `code`; `archived` null.

## Riesgos
- **stats.json se pisa si los dos modos corren a la vez**: Electron carga data/stats.json una sola vez y lo mantiene en memoria (src/main/core/stats.js:18, 169-195); cada guardado vuelca esa copia entera (stats.js:203). Si Rust agrega una sesion mientras Electron esta abierto, el proximo guardado de Electron la borra. Lo mismo al reves si Rust cachea. Hace falta exclusion entre modos (un solo proceso vivo) o que Rust no escriba stats cuando detecta a Electron activo.
- **Perdida de actualizaciones en venus-instance.json**: Los cerrojos de Electron son solo dentro del proceso (src/main/core/instances.js:104-114; src/main/core/util.js:104-113). No hay bloqueo entre procesos. Rust debe releer el archivo justo antes de escribir, parchear solo lastPlayed/playtime/launches y escribir con tmp + rename; aun asi queda una ventana de carrera si Electron escribe en el mismo instante.
- **Claves desconocidas y archivo ilegible**: Otros modulos agregan claves (look, sharedOptions, curseforge, share, mcimport, serverlist, java.preset). Un modelo Rust con campos fijos las borraria al reescribir. Ademas, si Rust deja un JSON a medias, list() omite la instancia (instances.js:127-130) y la proxima escritura de Electron lo renombra a .corrupt-<fecha> (util.js:79-87).
- **Chequeos previos que el modo Rendimiento no ejecuta**: game.start corre ganchos de modulos antes de lanzar (src/main/core/game.js:174-195): control parental family (src/main/modules/family.js:173), analisis de seguridad (modules/security.js:712), copia previa de snapshots (modules/snapshots.js:89), ajustes compartidos que reescriben options.txt y servers.dat (modules/sharedoptions.js:176-190) y memoria automatica de perf (modules/perf.js:180). Lanzar desde Rust los saltea todos: el control parental se podria esquivar y las instancias sin memoria propia usarian settings.memory en vez de la calculada.
- **Instancias no instaladas o con loader fuera del MVP**: Con installed:false, versionId null o loaderVersion 'latest' Electron instala el loader antes de jugar (instances.js:472-479). El esquema admite ademas optifine, legacyfabric y babric y el preset iris (instances.js:35, 517), que el MVP no cubre. Rust debe detectar estos casos y derivar al modo Calidad en vez de lanzar.
- **prepared.json habilita saltear la verificacion**: Electron confia en .venus/prepared.json para el arranque rapido y para reutilizar javaPath (instances.js:406-425, 449-461). Si Rust lo escribe con un hash o una ruta de Java incorrectos, Electron saltea la verificacion completa hasta 7 dias. Lo seguro es que Rust solo lo lea (o no lo toque).
- **La sesion se registra al salir del juego**: lastPlayed, playtime, launches y la sesion de stats se escriben en el onExit del proceso (game.js:230-259). Si el programa Rust se cierra mientras Minecraft sigue abierto, esa partida no queda registrada y el orden por 'reciente' no cambia.
- **Muestra real muy chica**: La carpeta real tiene una sola instancia (Fabric, sin claves opcionales, sin cover, sin proyectos). Los formatos de registros modrinth/curseforge, look, share y de instancias Forge/NeoForge/Quilt se confirmaron solo en el codigo, no contra datos reales.

## Dudas abiertas
- ¿Pueden estar abiertos los dos modos a la vez? Si si, hay que definir quien escribe data/stats.json; si no, hace falta un cerrojo entre procesos al cambiar de modo.
- ¿El modo Rendimiento debe respetar el control parental (modulo family) y el analisis de seguridad antes de jugar, o se acepta que solo existan en el modo Calidad?
- ¿Debe aplicar los ajustes compartidos (options.txt y servers.dat) cuando sharedOptions no es false, o se deja la instancia como esta?
- Para instancias con installed:false, loaderVersion 'latest' o loader optifine/legacyfabric/babric: ¿se muestran deshabilitadas con un boton 'abrir en modo Calidad'?
- ¿Rust debe guardar settings.selectedInstance al jugar, como hace instances:launch (src/main/ipc.js:322-327)?
- ¿Que orden y que datos muestra la lista: el del nucleo (lastPlayed, created) o el de la UI con favoritas primero? ¿Se muestra cover.png o solo la inicial?
- ¿Con que algoritmo se calcula el hash de prepared.json? Sale de minecraft.resolveVersionLocal (src/main/core/minecraft.js), fuera de este relevamiento; en disco es una cadena de 40 caracteres.
- ¿Rust debe registrar code/killed/reason en la sesion y sumar counters.failedLaunches, o alcanza con las 8 claves base?
