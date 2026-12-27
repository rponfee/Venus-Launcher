# Contrato: datos-raiz

## 1. Raíz de datos (orden exacto, src/main/main.js:37-48)
1. env `VENUS_DATA_DIR` no vacío → ese valor (main.js:38).
2. env `PORTABLE_EXECUTABLE_DIR` → `<dir>/VenusData` (main.js:40; solo el .exe portable de Windows).
3. `<userData>/venus-location.json` = `{"dataDir": string|null}`; si `dataDir` es truthy → ese (main.js:41-43; lo escribe src/main/ipc.js:122-125). Falta o JSON roto → se ignora (main.js:44-46).
4. Por defecto `<appData>/.venuslauncher` (main.js:47).

`appData` de Electron: Linux `$XDG_CONFIG_HOME` o `~/.config`; Windows `%APPDATA%` (Roaming); macOS `~/Library/Application Support`. `userData` = `<appData>/Venus Launcher` (productName, package.json:3). Verificado en la PC de desarrollo: existe `~/.config/Venus Launcher/` sin venus-location.json → raíz `~/.config/.venuslauncher`.
Después: `path.resolve(dir)` y `mkdir -p` de 10 carpetas (src/main/core/paths.js:9-13). `app-config.js` no interviene en rutas: solo claves de servicios (Discord, TURN, bore, CurseForge) con env `VENUS_*` válidas solo sin empaquetar (src/main/core/app-config.js:44-54, 83-102).

## 2. Subcarpetas (paths.js:24-39)
- `versions/<id>/<id>.json|.jar`: JSON de versión vanilla y de loader (acá: `26.2`, `fabric-loader-0.20.1-26.2`).
- `libraries/`: layout Maven `grupo/artefacto/version/archivo` (src/main/core/util.js:142-146).
- `assets/`: `indexes/`, `objects/`, `log_configs/`.
- `runtime/`: Java descargados por componente (acá `java-runtime-epsilon`).
- `instances/<id>/`: gameDir de cada instancia; metadatos en `venus-instance.json` (src/main/modules/storage/dedupe.js:38).
- `servers/<id>/`: servidores locales (`venus-server.json`).
- `cache/`: descartable (ipc.js:135-137): manifiestos JSON, `installers/`, `modpacks/`, `java/`.
- `data/`: estado JSON (`settings.json`, `accounts.json`, `secure.json`, `stats.json`, y uno por módulo).
- `natives/<versionId>/`: nativos extraídos + subcarpetas `java jna lwjgl netty` (src/main/core/launch.js:134-136).
- `logs/`: se crea pero ningún módulo usa `paths.logs()`.
- Fuera de paths.js, creadas por módulos: `snapshots/`, `store/<aa>/<sha1>` (enlaces duros de mods duplicados, dedupe.js:23-29), `backups/worlds`, `mcimport`, `soundboard`, `portability`.

## 3. `data/settings.json`
Objeto JSON, 2 espacios. Al leer: `deepMerge(defaults(), guardado)` (src/main/core/settings.js:62-72, 84): objetos se mezclan por clave, arrays y escalares se reemplazan. Cada módulo agrega claves propias (settings.js:18-20). **Rust: leer como `serde_json::Value`, tocar solo lo necesario y conservar lo desconocido.**

Defaults (settings.js:21-60):
| clave | tipo | default |
|---|---|---|
| language | string\|null | null (código de idioma; 14 carpetas en src/main/i18n) |
| onboarded | bool | false |
| memory | {min,max} MB | por RAM total: ≥15000→1024/6144; ≥7500→1024/4096; ≥5500→1024/3072; si no 512/2048 (settings.js:10-16) |
| memoryMode | 'auto'\|'manual' | 'auto' |
| jvmPreset | 'auto'\|'aikar'\|'zgc'\|'g1'\|'none' | 'auto' |
| jvmArgs | string | '' |
| priority | 'low'\|'normal'\|'above'\|'high' | 'normal' |
| window | {width:int,height:int,fullscreen:bool} | 0/0/false |
| afterLaunch | 'keep'\|'minimize'\|'hide' | 'minimize' |
| openConsoleOnLaunch | bool | false |
| selectedInstance | string\|null | null |
| ai | {enabled:bool} | true |
| voice | {inputDevice,outputDevice:string; echoCancellation,noiseSuppression,autoGainControl,levelVoices,pushToTalk:bool; voiceQuality:'low'\|'normal'\|'high'; muteShortcut,pttKey:string} | 'default','default',true,true,true,true,false,'normal','CommandOrControl+Shift+M','KeyV' |
| profile | {displayName:string} | '' |
| downloads | {maxKBps:int,concurrency:int,offline:bool} | 0/0/false (0 = sin límite / automático) |
| storage | {autoDedupe:bool} | false |
| privacy | {decided,autoUpdates,news,featuredServers,playerHeads:bool} | false,true,false,false,false |
| overlay | {enabled:bool} | false |

Claves extra vistas en el archivo real (de módulos, solo forma): `privacy.wiki:bool`, `appearance{background,wallpaperId,accent,customColor:string}`, `discord{enabled:bool}`, `whatsnew{seen:string,seenAt:int}`, `news{seenVersions{release,snapshot:string}}`, `a11y{colorblind:string,cvdStrength:int}`, `rewards{claimed{<id>:string[]}}`; además `perf.manualMax:int` (src/main/modules/perf.js:164).

## 4. Lo que importa para lanzar
- **Memoria**: precedencia `instance.memory` si `override` → memoria de chequeo previo → `settings.memory` (src/main/core/game.js:198). Con `memoryMode != 'manual'` y sin override, Electron NO usa `settings.memory`: la recalcula en cada partida con RAM total/libre y tamaño de la instancia (perf.js:131-135, src/main/modules/perf/memory.js:44-107). Final: `min = max(256, min(min||1024, max||4096))`, `max = max(min, max||4096)` → `-Xms{min}M -Xmx{max}M` (launch.js:194-199).
- **Java**: no hay ruta global en settings. Es por instancia: `java.path` si existe en disco; si no, el runtime cacheado en el marcador de preparado o el descargado en `runtime/` (src/main/core/instances.js:450-460).
- **JVM args**: `settings.jvmArgs + ' ' + instance.java.args` (game.js:200), partidos respetando comillas simples y dobles (launch.js:49-55); van después de Xms/Xmx, flags de GC y `-Dfile.encoding=UTF-8` y afines (launch.js:37, 197-203).
- **jvmPreset**: `instance.java.preset || settings.jvmPreset` (game.js:213); tabla de flags en launch.js:14-102 ('auto' depende del JSON de versión, la versión de Java, RAM y núcleos: launch.js:80-87).
- **Ventana**: `instance.window` si `override`, si no `settings.window` (game.js:199). 0/0 = sin resolución propia (variables 854x480, sin `--width/--height`); `fullscreen` agrega `--fullscreen` (launch.js:152, 175-176, 210-211).
- **priority**: se aplica al PID tras lanzar si no es 'normal' (game.js:67-72, 271-277).
- **language**: solo textos del launcher, `'es'` si es null (main.js:259); no se pasa al juego.
- **downloads**: límite de KB/s, concurrencia y modo sin conexión para lo que falte bajar (src/main/core/http.js:39-56, 456).
- Al lanzar, Electron guarda `selectedInstance` (ipc.js:322-326); al cerrar el juego actualiza la instancia (`lastPlayed`, `playtime`, `launches`) y `stats.json` (game.js:241-256).

## 5. Escritura y concurrencia (util.js)
- `writeJson` (util.js:76-103): `mkdir -p` del directorio; temporal `<archivo>.<pid>.<8 hex>.tmp` en la misma carpeta (88); contenido `JSON.stringify(data, null, 2)` sin salto final (92); `fsync` del archivo (94); `rename` sobre el destino (98) con hasta 4 reintentos ante EBUSY/EPERM/EACCES, espera 50·2^i ms (65-74). Si falla borra el temporal (99-102). No hace fsync del directorio.
- Lectura: hasta 3 reintentos con los mismos códigos, espera 60·2^i ms (33-42). Si el archivo existe pero no se pudo leer o parsear, queda marcado y la próxima escritura lo renombra a `<archivo>.corrupt-<ms>` antes de reemplazarlo (30, 44-55, 79-87).
- **No hay locks de archivo.** Solo orden dentro del proceso: cola de promesas por ruta (107-117) y cola de `settings.set` (settings.js:99-113).
- Electron lee `settings.json` una sola vez y lo guarda en memoria (settings.js:74-89); cada `set` reescribe el archivo completo desde esa copia (99-102). Lo mismo aplica al patrón general leer-modificar-escribir.
- Exclusión entre copias de Electron: `app.requestSingleInstanceLock()` (main.js:188), ligado a `userData`, no a la carpeta de datos.
- Descargas: escriben `<destino>.part` y renombran al terminar (http.js:289, 685-693); runtimes de Java en `<dir>.partial` y rename (src/main/core/java.js:292, 340).

## 6. Reglas para el programa Rust
1. Resolver la raíz con los 4 pasos y crear las 10 carpetas.
2. JSON: leer con reintentos; escribir temporal en la misma carpeta + fsync + rename con reintentos; no pisar un archivo que no se pudo parsear (apartarlo como `.corrupt-<ms>`).
3. Releer el archivo desde disco justo antes de cada modificación y conservar claves desconocidas.
4. Descargar a `.part` + rename, para no dejar archivos a medias que el otro modo tome por válidos.
5. No tener los dos modos abiertos a la vez sobre la misma raíz (ver riesgos).

## Riesgos
- **Electron pisa cambios externos de settings.json**: Electron lee settings.json una sola vez y lo cachea (src/main/core/settings.js:74-89); cada settings.set reescribe el archivo entero desde esa copia (settings.js:99-102). Si el modo Rust escribe mientras Electron sigue abierto, el próximo set de Electron (por ejemplo selectedInstance al lanzar, src/main/ipc.js:325) borra ese cambio. El mismo patrón leer-modificar-escribir sin lock aplica a venus-instance.json y stats.json (src/main/core/game.js:241-256).
- **No existe ningún lock entre procesos sobre la carpeta de datos**: util.js solo ordena escrituras dentro de un mismo proceso (src/main/core/util.js:107-117). El único candado es app.requestSingleInstanceLock (src/main/main.js:188), que está atado a userData y no a la raíz de datos, y un programa Rust no puede tomarlo. Hace falta un lock propio acordado entre los dos modos (requiere tocar el Electron) o garantizar que al cambiar de modo el otro proceso ya terminó.
- **Memoria en modo auto no sale de settings.json**: Con memoryMode distinto de 'manual' y sin override en la instancia, Electron ignora settings.memory y calcula la memoria en cada partida (src/main/modules/perf.js:131-135, src/main/modules/perf/memory.js:44-107). En el archivo real de la PC de desarrollo memoryMode es 'auto'. Si Rust usa settings.memory tal cual, lanzará con una memoria distinta a la del modo Calidad salvo que se porte ese cálculo.
- **PORTABLE_EXECUTABLE_DIR no llega al binario Rust**: En la versión portable de Windows la raíz es <dir del exe>/VenusData y depende de una variable que electron-builder pone solo al proceso Electron (src/main/main.js:40). Si el modo Rust se abre por su cuenta (no lanzado desde Electron) no la ve y caería en %APPDATA%\.venuslauncher, es decir, otra carpeta de datos.
- **dataDir sin validar en venus-location.json**: El valor se usa tal cual y pasa por path.resolve (src/main/main.js:42-43, src/main/core/paths.js:10): una ruta relativa se resuelve contra el directorio de trabajo de Electron, que puede no coincidir con el del programa Rust. También puede apuntar a un disco desconectado; Electron simplemente intenta crear las carpetas.
- **Nombre de userData depende de productName**: La ubicación de venus-location.json es <appData>/Venus Launcher porque Electron usa productName (package.json:3). Verificado solo en Linux en la PC de desarrollo (~/.config/Venus Launcher). En Windows y macOS es la regla documentada de Electron, no comprobada acá. Si se cambia productName o se empaqueta en sandbox (Flatpak/Snap; hoy el target Linux es AppImage, package.json:90-93) la ruta cambia.
- **Archivos temporales y .corrupt huérfanos**: Un cierre abrupto puede dejar <archivo>.<pid>.<hex>.tmp junto a los JSON, y una lectura fallida genera <archivo>.corrupt-<ms> (src/main/core/util.js:79-88). El programa Rust no debe tomarlos por datos válidos al listar data/ ni instances/.
- **Enlaces duros en mods (store/)**: Con storage.autoDedupe los .jar/.zip de mods, resourcepacks y shaderpacks de las instancias son enlaces duros a <raíz>/store/<aa>/<sha1> (src/main/modules/storage/dedupe.js:1-29). Si el modo Rust alguna vez modifica uno de esos archivos en el lugar (en vez de reemplazarlo con rename) altera todas las instancias que lo comparten.

## Dudas abiertas
- ¿Se puede modificar el Electron (modo Calidad) para acordar un lock compartido en la raíz de datos y para releer settings.json al volver, o el modo Rust debe convivir con el 6.1.1 sin tocarlo?
- Al pulsar 'cambiar a modo Calidad', ¿el programa Rust se cierra siempre antes de abrir Electron (y viceversa)? De eso depende si alcanza con exclusión por proceso o hace falta lock de archivos.
- En memoryMode 'auto', ¿el modo Rendimiento debe portar el cálculo de src/main/modules/perf/memory.js para dar la misma memoria que Electron, o alcanza con usar settings.memory / la recomendación por RAM total (src/main/core/settings.js:10-16)?
- ¿El modo Rust debe escribir en settings.json (por ejemplo selectedInstance, como hace src/main/ipc.js:325) y actualizar lastPlayed/playtime/launches y stats.json al cerrar el juego, o en el MVP es solo lectura sobre esos archivos?
- ¿Debe soportarse la versión portable de Windows? Si sí, hay que definir cómo el binario Rust encuentra VenusData (junto a su propio ejecutable, o recibiendo la ruta desde Electron por VENUS_DATA_DIR).
- ¿Cómo localiza el programa Rust el ejecutable de Electron para volver al modo Calidad en cada sistema (instalador NSIS, portable, AppImage, .app)? No está cubierto por los archivos de este encargo.
- No revisé el formato de venus-instance.json, accounts.json ni secure.json (cifrado con safeStorage, src/main/main.js:184 y 205-206): quedan para los otros encargos; la forma de la cuenta activa y el descifrado del token condicionan el botón Jugar.
