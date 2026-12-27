# Protocolo entre el modo Calidad (Electron) y el modo Rendimiento (Rust)

Versión del protocolo: **1** (`PROTOCOL_VERSION` en `venus-core/src/model.rs`).

Este documento es la especificación de todo lo que los dos programas se dicen entre sí. Está escrito para que
quien toca el Electron y quien toca el Rust puedan trabajar por separado. Sale de `docs/contrato/cuentas.md`,
`msa-auth.md` y `cambio-de-modo.md`; donde este documento decide algo distinto, vale este.

Nombres:

- **Calidad**: el launcher de Electron (`venus-launcher`, `Venus Launcher.exe`, `Venus Launcher.app`).
- **Rendimiento**: los binarios de Rust, `venus-performance` (ventana) y `venus` (línea de comandos).
- **Raíz**: la carpeta de datos compartida (`resolveDataDir`, `src/main/main.js:37-48`).

Reglas generales:

1. Nunca los dos modos abiertos a la vez sobre la misma raíz. Cambiar de modo es "arrancar al otro y salir".
2. Rendimiento nunca descifra, nunca renueva y nunca escribe `data/accounts.json` ni `data/secure.json`.
3. Rendimiento nunca escribe `data/settings.json` (Electron lo guarda en memoria y lo reescribe entero).
4. Un token solo viaja por un pipe entre procesos y vive en memoria: nunca en argumentos, variables de entorno,
   archivos ni registros.
5. Todo JSON compartido se escribe atómico (temporal en la misma carpeta, `fsync`, `rename`), con sangría de 2
   espacios, releyendo el archivo justo antes de modificarlo y conservando las claves que no se conocen.

Resumen de argumentos nuevos:

| Programa | Argumento | Significado |
|---|---|---|
| Calidad | `--venus-auth[=<idCuenta>]` | Ayudante de cuentas sin ventana (§1) |
| Calidad | `--quality` | Abrir en modo Calidad aunque el preferido sea Rendimiento; deja `preferred = "quality"` |
| Calidad | `--wait-pid=<pid>` | Esperar a que termine ese proceso antes de leer o escribir datos |
| Calidad | `--perf-failed` | Rendimiento no pudo abrir su ventana: mostrar un aviso |
| Rendimiento | `--data-dir=<abs>` | Raíz ya resuelta por Calidad |
| Rendimiento | `--quality-exec=<abs>` | Ejecutable de Calidad |
| Rendimiento | `--quality-arg=<valor>` | Argumento previo de ese ejecutable (repetible; solo en desarrollo) |
| Rendimiento | `--wait-pid=<pid>` | Esperar a que termine ese proceso antes de leer o escribir datos |
| Rendimiento | `--lang=<código>` | Idioma de la interfaz |
| Rendimiento | `--selfcheck` | Comprobar que el binario arranca, sin ventana (§5.4) |

Los argumentos con valor usan siempre la forma `--clave=valor` (un solo elemento de `argv`).

---

## 1. Ayudante de cuentas: `--venus-auth`

Rendimiento obtiene una sesión de Microsoft pidiéndosela al propio ejecutable de Calidad, que ya sabe descifrar
(`safeStorage`) y renovar. Las cuentas sin conexión no usan el ayudante: Rendimiento arma la sesión solo con
`name`, `uuid` y `clientId` de `accounts.json` (`accessToken = "0"`, `xuid = "0"`).

### 1.1 Cuándo se puede invocar

Rendimiento invoca el ayudante solo si se cumple todo esto:

- `data/launchmode.json` existe, su `protocol` es 1 y `quality.capabilities` contiene `"authHelper"` (§4). Un
  Electron viejo no conoce el argumento y abriría su ventana completa: por eso sin la capacidad no se invoca y se
  informa `helperUnavailable` ("abrí una vez un modo Calidad que ya traiga el modo Rendimiento").
- Calidad no está abierto (§3.4) y Rendimiento tiene su candado tomado (§3.2).
- No hay otra llamada al ayudante en curso (una por vez).
- La cuenta no tiene `needsLogin`, tiene `refresh` y ningún secreto con prefijo `mem:`. En esos casos ni se
  intenta: el estado es "iniciá sesión en el modo Calidad".

La sesión devuelta se guarda en memoria y se reutiliza mientras `expiresAt - ahora > 10 min`: como mucho un
arranque del ayudante por día.

### 1.2 Invocación (lado Rust)

```
<exec> <args...> --venus-auth=<idCuenta>
```

- `<exec>` y `<args...>` salen de §2. En macOS se ejecuta el binario de adentro del `.app`
  (`Venus Launcher.app/Contents/MacOS/Venus Launcher`), no `open`, porque hace falta el pipe.
- `<idCuenta>` es el `id` de la cuenta activa en `accounts.json` (`msa-…`). Sin `=<id>` el ayudante usa la cuenta
  seleccionada.
- Entorno: el heredado, más `VENUS_DATA_DIR=<raíz absoluta>` (es el paso 1 de `resolveDataDir`: los dos usan la
  misma carpeta también en la versión portable) y sin los restos de un AppImage (`APPDIR`, `OWD`, `ARGV0` y las
  entradas del montaje en `PATH`, `LD_LIBRARY_PATH`, `XDG_DATA_DIRS`…; `APPIMAGE` se conserva).
- `stdin`: nulo. `stdout`: pipe. `stderr`: descartado.
- Grupo de procesos propio, para poder matarlo entero.
- Cancelable: si el usuario cancela (Ctrl+C en `venus play`, el botón de la ventana, cerrar la ventana) mientras
  se espera la respuesta, Rendimiento mata el grupo del ayudante y devuelve `cancelled` en menos de 100 ms. Lo que
  el ayudante haya llegado a escribir se descarta.

### 1.3 Respuesta (lado Electron)

El ayudante escribe en stdout **una sola línea**, en UTF-8, terminada en `\n`:

```
VENUS-AUTH <json en una línea>
```

Rendimiento lee stdout hasta el final, ignora toda línea que no empiece con `VENUS-AUTH ` (Chromium puede
escribir ruido) y, si hubiera más de una, usa la última.

Éxito:

```json
{"v":1,"ok":true,"account":{"id":"msa-…","type":"msa","name":"…","uuid":"<32 hex sin guiones>","accessToken":"…","clientId":"…","xuid":"…"},"expiresAt":1766800000000}
```

- `account` es exactamente lo que devuelve `accounts.getLaunchAccount(id)` (`accounts.js:422-451`) más el `id`.
- `expiresAt`: el `expiresAt` de esa cuenta en `accounts.json` después de la llamada (ms); `null` en una cuenta
  sin conexión.

Error:

```json
{"v":1,"ok":false,"code":"sessionExpired","message":"texto opcional para registros"}
```

- `code` es el `err.code` de `accounts.js` tal cual. Rendimiento ignora `message` y arma su propio texto.
- `message` nunca contiene tokens.

| `code` | Lo que hace Rendimiento |
|---|---|
| `sessionExpired`, `keyringUnavailable` | "Iniciá sesión de nuevo en el modo Calidad" (botón de traspaso) |
| `noAccount`, `notFound` | "No hay cuenta" / la cuenta ya no existe: releer `accounts.json` |
| `timeout` | Igual que el límite propio (§1.5) |
| `network`, `refreshFailed`, `msUnavailable`, `msRejected`, `xblFailed`, `xstsFailed`, `xerr_<n>`, `mcRateLimited`, `mcLoginFailed`, `profileFailed`, `noGame`, `noProfile`, `noProfileOrGame`, `internal`, cualquier otro | Error de inicio de sesión con el código a la vista; se puede reintentar |

Códigos propios del ayudante (no salen de `accounts.js`):

- `notFound`: se pidió un `id` que no está en `accounts.json` (el ayudante lo comprueba antes: `getLaunchAccount`
  caería en silencio a la cuenta seleccionada).
- `keyringUnavailable`: `safeStorage.isEncryptionAvailable()` es falso o, en Linux, el backend es `basic_text`.
- `timeout`: se cumplió el límite interno (§1.5).
- `internal`: una excepción sin `code`.

### 1.4 Código de salida

| Código | Significado |
|---|---|
| 0 | Se escribió la línea con `ok: true` |
| 1 | Se escribió la línea con `ok: false` |
| otro, o ninguna línea | Electron sin ayudante, o se cayó: Rendimiento informa `helperUnavailable` |

La línea manda: si hay una línea válida, el código de salida no cambia nada.

### 1.5 Tiempos

- Ayudante: límite interno de **80 s** desde que arranca. Al cumplirse escribe `{"v":1,"ok":false,"code":"timeout"}`
  y sale con 1. (Cada pedido de red tiene 25 s y la renovación son varios saltos: `accounts.js:40, 263-301`.)
- Rendimiento: a los **90 s** mata el grupo de procesos del ayudante e informa `helperTimeout`.
- Un fallo de la cuenta (sin cuenta, sesión vencida, ayudante no disponible, vencido o con error) no cuenta como
  arranque fallido en `stats.json`: Rendimiento pide la sesión antes de preparar la partida, igual que Calidad pide
  la cuenta antes de `game.start` (`ipc.js:323`).

### 1.6 Implementación en Electron

En `src/main/main.js`, antes de `modulesLoader.preReady({ app })` (hoy línea 186) y de
`app.requestSingleInstanceLock()` (188): si `process.argv` trae `--venus-auth` o `--venus-auth=<id>`, el arranque
normal no corre. La rama del ayudante:

1. No carga módulos, no pide el candado de instancia única, no crea ventanas ni bandeja, no registra el protocolo
   `venus://`, no escribe `launchmode.json` ni `settings.json`, no busca actualizaciones. En macOS,
   `app.dock?.hide()` de entrada.
2. Arma el límite de 80 s.
2b. Si la salida estándar no es un pipe (una terminal, `> archivo`, un dispositivo), responde
    `{"v":1,"ok":false,"code":"internal"}` y sale con 1 sin renovar ni descifrar nada: el token solo puede salir
    hacia el proceso que lo pidió (`authhelper.js`, `outputIsPipe`).
3. `await app.whenReady()` (`safeStorage` lo exige).
4. `paths.setRoot(resolveDataDir())`.
5. `const cipher = createCipher(safeStorage)`; si no hay almacén seguro → `keyringUnavailable`.
6. `accounts.configure({ ...cipher })` (sin `openLoginWindow`).
7. Si vino un id y no existe → `notFound`.
8. `const account = await accounts.getLaunchAccount(id)`. Renueva si hace falta y deja `accounts.json`
   actualizado, igual que al jugar desde Calidad.
9. Lee `expiresAt` de la cuenta en el archivo.
10. `process.stdout.write('VENUS-AUTH ' + JSON.stringify(payload) + '\n', () => app.exit(ok ? 0 : 1))`.

El ayudante no mira `performance.pid` ni el candado: corre mientras Rendimiento está abierto, como hijo suyo.

Al escribir la sección `quality` de `launchmode.json` (§4.2), Calidad declara `"authHelper"` solo en los paquetes
donde el pipe está comprobado. En la versión portable de Windows el ejecutable anotado es el lanzador que extrae
la app a una carpeta temporal: mientras no se compruebe que deja pasar stdout, ese paquete no declara la
capacidad.

---

## 2. Cómo encuentra Rendimiento el ejecutable de Calidad

En este orden; gana el primero que dé un archivo que existe (`modes::find_quality`):

1. **Argumentos del traspaso**: `--quality-exec=<abs>` y, si vinieron, los `--quality-arg=<valor>` en orden.
2. **`data/launchmode.json`**: `quality.exec` y `quality.args` (§4). En macOS este paso se salta: con App
   Translocation la ruta del `.app` cambia en cada arranque.
3. **Relativo al propio ejecutable**, cuando Rendimiento corre desde adentro de la app instalada
   (`<recursos>/perf/venus-performance`):
   - Linux: `<dir del exe>/../../venus-launcher`
   - Windows: `<dir del exe>\..\..\Venus Launcher.exe`
   - macOS: `<dir del exe>/../../MacOS/Venus Launcher` (el `.app` es `<dir del exe>/../../..`)
4. **Linux**: la variable de entorno `APPIMAGE`, si la heredó y el archivo existe.
5. Nada de lo anterior → `qualityNotFound`: se explica que hay que abrir el modo Calidad a mano.

Qué anota Calidad como `quality.exec` (y pasa como `--quality-exec`):

| Caso | `exec` | `args` |
|---|---|---|
| AppImage (Linux) | `process.env.APPIMAGE` (el archivo `.AppImage`, no la ruta dentro de `/tmp/.mount_*`) | `[]` |
| Portable de Windows | `process.env.PORTABLE_EXECUTABLE_FILE` | `[]` |
| Instalado (NSIS, `.app`, carpeta descomprimida) | `process.execPath` | `[]` |
| Desarrollo (`process.defaultApp`) | `process.execPath` (el binario de Electron) | `[app.getAppPath()]` |

Es el mismo criterio que `registerProtocol` de `src/main/modules/deeplink.js:20-27`.

---

## 3. Exclusión mutua y traspaso

### 3.1 Calidad → Rendimiento: línea de comandos

```
<binario de Rendimiento> --data-dir=<raíz abs> --quality-exec=<abs> [--quality-arg=<valor>]... --wait-pid=<pid de Electron> --lang=<código>
```

Electron lo lanza con `spawn(bin, args, { detached: true, stdio: 'ignore' })` + `unref()`, espera el evento
`spawn` y sale (`app.quit()` si ya estaba abierto; `app.exit(0)` si redirige en el arranque). El evento `error`
significa que no arrancó: Calidad sigue abierto.

### 3.2 Candado de Rendimiento: `data/performance.lock`

- Rendimiento abre (o crea) el archivo y toma un bloqueo exclusivo del sistema sin esperar (`File::try_lock`:
  `flock` en Unix, `LockFileEx` en Windows). Lo mantiene mientras viva el proceso; si el proceso muere, el
  sistema lo libera solo.
- Con el bloqueo tomado, reescribe el contenido: `{"pid": <pid>, "startedAt": <ms>}`.
- Si el bloqueo está tomado → `lockBusy`: ya hay otra copia de Rendimiento; la nueva sale sin escribir nada.
- El archivo no se borra nunca (borrarlo abre una carrera entre dos copias).
- Lo toman: `venus-performance` durante toda su vida y `venus play <id>` (sin `--dry-run`) durante la partida.
  `venus list`, `venus account`, `venus doctor` y `venus play --dry-run` solo leen: no toman el candado, no
  escriben nada y funcionan con Calidad abierto.
- Electron no puede tomar ese bloqueo sin un módulo nativo: se guía por `performance.pid` de `launchmode.json`
  (§3.6).

### 3.3 Arranque de Rendimiento (`Engine::enter_performance`)

1. `--selfcheck`: responde y sale (§5.4), sin nada de lo que sigue.
2. Resuelve la raíz: `--data-dir`; si no vino, `resolveDataDir` más la regla de §5.3.
3. Si vino `--wait-pid`, espera hasta **60 s** a que ese proceso termine (el cierre de Electron puede tardar:
   ganchos de salida hasta 4 s y servidores hasta 40 s, `main.js:323-338`). Si mientras tanto se cierra el
   programa (`Engine::shut_down`), la espera se corta y no se hace nada de lo que sigue.
4. Comprueba que Calidad no esté abierto (§3.4). Si lo está: `qualityRunning`. La ventana muestra "Cerrá el modo
   Calidad" con un botón Reintentar y no escribe nada; `venus play` sale con código 4.
5. Crea las carpetas de la raíz que falten y toma el candado (§3.2).
6. Escribe su sección en `launchmode.json` (§4.2).
6b. **Vuelve a comprobar** que Calidad no esté abierto. Si abrió mientras tanto: retira su PID, suelta el candado
    y devuelve `qualityRunning`. Calidad hace lo mismo del otro lado (§3.6 paso 7): cada uno publica su PID y
    después mira el del otro, así que si arrancan casi juntos al menos uno ve al otro y se retira. Con mirar una
    sola vez antes de anotarse podían quedar los dos abiertos.
7. La ventana, después de dibujar su primer cuadro, confirma el traspaso (§4.3).
8. Si la ventana no se puede crear: espera a que termine el proceso de `--wait-pid` (todavía tiene el candado de
   instancia única de Electron), arranca Calidad con `--quality --perf-failed --wait-pid=<pid propio>` y sale con
   código 3.

Antes de cada partida (`Engine::play`) se repite la comprobación del paso 4: Electron solo mira al arrancar, y con
los dos abiertos sus estadísticas en memoria pisarían la partida que registre Rendimiento.

Al salir: `performance.pid = null` en `launchmode.json` y se suelta el candado. En Unix la ventana también sale así
con SIGTERM, SIGHUP o SIGINT (cierre de sesión, `kill`, Ctrl+C). Ni la ventana ni `venus` dejan volcados de memoria
(`PR_SET_DUMPABLE = 0` en Linux): durante una partida tienen la sesión de la cuenta en memoria.

### 3.4 Cómo detecta Rendimiento que Calidad está abierto (`modes::quality_status`)

Calidad está abierto si se cumple cualquiera de estas:

a. `quality.pid` de `launchmode.json` es un proceso vivo.
b. En Linux y macOS: `<userData>/SingletonLock` es un enlace simbólico con destino `<host>-<pid>` y ese PID vive.
   `<userData>` es `<appData>/Venus Launcher`. Esto también detecta a un Electron anterior a este protocolo.
   Solo se mira cuando la raíz en uso es la que resolvería ese perfil sin variables de entorno (`dataDir` de
   `<userData>/venus-location.json` o `<appData>/.venuslauncher`): con una raíz dada por `VENUS_DATA_DIR` o
   `--data-dir` distinta, ese candado es de otra carpeta.

Nunca cuentan el PID propio ni el del ayudante de cuentas.

"Vivo" = el proceso existe (`kill(pid, 0)` da éxito o `EPERM`; en Windows, `OpenProcess` + `WaitForSingleObject`,
sin lanzar ningún programa).

**PID viejo.** Tras un cierre abrupto el PID anotado (o el del enlace) queda viejo y el sistema lo puede reutilizar.
En los dos casos (a y b), y en los dos programas, si se puede saber el nombre del proceso y no es el del otro modo,
el PID no cuenta. Nombre: `/proc/<pid>/comm` en Linux (cortado a 15 caracteres), el nombre del ejecutable en Windows
(`QueryFullProcessImageNameW` en Rust, `tasklist` en Electron) y en macOS (`ps -p <pid> -o comm=`). Sin distinguir
mayúsculas y sin `.exe`:

- Calidad: empieza con `venus` o con `electron` **y no** es un nombre de Rendimiento.
- Rendimiento: `venus`, `venus-perf…` (la ventana; `venus-performan` en Linux) o `venus-<dígito>…` (copias estables).

Si el nombre no se puede averiguar, alcanza con que el proceso viva.

### 3.5 Rendimiento → Calidad (`Engine::switch_to_quality`)

1. Si Rendimiento tiene una partida abierta o preparándose → `gameRunning`; no se cambia.
2. Ubica el ejecutable (§2).
3. Escribe `preferred = "quality"` (§4.1).
4. Lanza, desacoplado:
   ```
   <exec> <args...> --quality --wait-pid=<pid de Rendimiento>
   ```
   En macOS: `open -n "<…>/Venus Launcher.app" --args --quality --wait-pid=<pid>`.
   `VENUS_DATA_DIR=<raíz>` viaja solo si la raíz no es la que ese perfil de Electron resolvería por su cuenta
   (`dataDir` de `<userData>/venus-location.json` o `<appData>/.venuslauncher`): portable, `--data-dir` o
   `VENUS_DATA_DIR` propios. Si es la misma, la variable se quita del entorno del hijo: gana en `resolveDataDir`
   y `app.relaunch()` la hereda, así que con ella «Cambiar carpeta de datos» reiniciaría sobre la carpeta vieja.
   (Del lado Electron, `app:setDataDir` también la borra de su entorno y `app:relaunch` no repite `--wait-pid`
   ni `--perf-failed`.)
5. Si no arrancó: vuelve a dejar `preferred` **como estaba antes del paso 3** (no siempre era `"performance"`:
   quien abrió Rendimiento a mano no tiene que quedar redirigido sin haberlo elegido) y sigue abierto con el error
   a la vista.
6. Si arrancó: `performance.pid = null`, suelta el candado y termina el proceso enseguida.

### 3.6 Arranque de Calidad

Nuevo `src/main/modules/launchmode/boot.js`, llamado desde `main.js` antes de `modulesLoader.preReady` y del
candado de instancia única. Orden exacto:

1. `--venus-auth` → rama del ayudante (§1.6). Nada de lo que sigue.
2. Si vino `--wait-pid=<pid>`: espera hasta **15 s** a que termine (consulta `process.kill(pid, 0)` cada 100 ms).
3. Lee `data/launchmode.json`. Si `performance.pid` es un proceso vivo de Rendimiento (§3.4): Rendimiento está
   abierto y Calidad no continúa ni escribe nada.
   - Si `performance.capabilities` trae `"raise"` y esta copia no venía con un enlace ni con un acceso directo, le
     pide a la ventana de Rendimiento que se muestre (§3.7) y hace `app.exit(0)` sin avisar.
   - Si no: tras `app.whenReady()` muestra un cuadro nativo ("El modo Rendimiento está abierto. Cerralo, o usá su
     botón «Modo Calidad».") y hace `app.exit(0)`.
4. Anti-encierro (§4.3): si `handover` no es `null` y `performance.pid` no vive, el último traspaso falló. Deja
   `preferred = "quality"` y `handover = null`, sigue en Calidad y avisa. Antes, si `handover.fromPid` todavía es
   un proceso vivo de Calidad (la copia que hizo el traspaso se está cerrando), lo espera hasta **45 s**: mientras
   viva tiene el candado de instancia única, y esta copia saldría sin abrir nada (era lo que pasaba con dos
   aperturas seguidas y con la salida de emergencia `--quality --perf-failed`).
5. Si `argv` trae `--quality`: `preferred = "quality"`. Sigue en Calidad.
6. Si `preferred === "performance"` y `argv` no trae `--quality`, ni un enlace `venus://`, ni
   `--play-instance=…`, y no es una captura ni una prueba (`VENUS_DEVSHOT`, `VENUS_SMOKE_TEST`):
   - **Actualizaciones.** Quien se queda en Rendimiento no abre nunca el launcher que busca e instala las
     actualizaciones (también las del binario de Rendimiento). Si `privacy.autoUpdates` está activado y
     `quality.startedAt` tiene más de **7 días**, no se redirige: se abre Calidad con el aviso `updateCheck`, sin
     tocar `preferred` (la apertura siguiente vuelve a Rendimiento).
   - Si no: resuelve el binario (§5.2). Si está disponible: escribe
     `handover = { "to": "performance", "at": <ms>, "fromPid": <pid> }`, lo lanza (§3.1) y, con el evento `spawn`,
     `app.exit(0)`. Si falla: `handover = null` y sigue en Calidad.
   - **macOS.** Un enlace `venus://` no llega por `argv` sino con el evento `open-url`. Ahí el traspaso se posterga
     hasta `app.whenReady()` más un margen de 150 ms: si llegó un enlace, no se redirige y el launcher se vuelve a
     abrir con ese enlace como argumento (`modules/deeplink.js` los lee de `argv`); si no llegó, se hace el
     traspaso; si el binario no arranca, se vuelve a abrir con `--quality --perf-failed`.
7. Arranque normal. Primero la exclusión (§3.3 paso 6b, del otro lado): si no hay otra copia de Calidad abierta,
   `boot.js` anota `quality.pid` y `quality.startedAt` y **vuelve a leer** `performance.pid`; si Rendimiento abrió
   mientras tanto, retira la anotación y termina como en el paso 3. Después, con la app lista, el módulo
   `src/main/modules/launchmode.js` escribe la sección `quality` completa (§4.2). `quality.pid = null` se escribe
   en `will-quit`, al **final** del cierre: los ganchos de salida corren al principio y el launcher puede seguir
   vivo hasta 44 s guardando los servidores.

Cambio a Rendimiento con Calidad ya abierto (`handle('launchmode:switch')`):

- `code: 'busy'` si hay partidas que no son de prueba (`main.js:180-182`), servidores corriendo o tareas en curso.
- `code: 'unavailable'` si no hay binario (§5.2).
- Si no: `preferred = "performance"`, `handover = {…}`, lanza Rendimiento con `--wait-pid=<pid propio>`; si el
  lanzamiento falla revierte las dos claves y devuelve `code: 'spawnFailed'`; si no, `setImmediate(() => app.quit())`.

`handle('launchmode:status')` → `{ available, mode, reason }` para la fila de Ajustes.

### 3.7 Con una partida abierta

El juego se lanza desacoplado y solo lo conoce el launcher que lo lanzó; el registro de la partida (tiempo
jugado, estadísticas) se escribe cuando termina. Por eso:

- Ninguno de los dos modos permite cambiar de modo con una partida propia abierta.
- Rendimiento no se cierra mientras tiene una partida: cerrar la ventana la oculta (o la destruye para liberar
  memoria) y el proceso sigue hasta registrar la partida.
- **Volver a ver la ventana (`raise`).** Con la ventana oculta (`afterLaunch: "hide"`, o cerrada con el juego
  abierto) el candado sigue tomado y no hay nada que el usuario pueda tocar. En Unix la ventana atiende `SIGUSR1`:
  deja de estar oculta o "cerrada" y se muestra. Lo declara con la capacidad `"raise"` en
  `performance.capabilities`. Mandan esa señal una segunda copia de `venus-performance` (que después sale con
  código 0) y Calidad cuando encuentra a Rendimiento abierto (§3.6 paso 3). Solo se manda si el proceso que tiene
  el candado declaró `"raise"` y su nombre es el de la ventana (`venus-perf…`): por defecto esa señal termina al
  proceso que la recibe, así que nunca va a `venus play` ni a una versión que no la atiende. En Windows no hay
  pedido.
- Una segunda copia de `venus-performance` que no pudo pedir eso no sale muda: muestra "El modo Performance ya
  está abierto" con un botón Cerrar y sale con código 4.

---

### 3.8 Jugar liberando memoria (`--play` y `--return-quality`)

Es la opción «Al iniciar el juego: pasar al modo Performance» de Rendimiento (`settings.afterLaunch = "performance"`).
El modo preferido **no cambia**: sigue siendo Calidad.

1. En Calidad, al apretar Jugar sin servidor ni mundo al que entrar, la interfaz llama a `launchmode:playLight(id)`.
2. Electron responde `false`, sin tocar nada, si hay otra partida, un servidor o una descarga en curso, si el binario
   no está disponible o si `venus play <id> --dry-run` (la línea de comandos que viaja con el binario) no da código 0.
   En ese caso el juego se lanza en Calidad como siempre y la ventana se minimiza.
3. Si se puede, anota `handover = { to: "performance", at, fromPid, play: id }`, lanza el binario con los argumentos
   de §3.1 más `--play=<id> --return-quality` y sale.
4. Rendimiento entra al modo (§3.3) y, apenas entró, abre esa instancia una sola vez. La ventana se oculta al
   arrancar el juego aunque `afterLaunch` diga otra cosa.
5. Cuando la partida termina (bien o con error), Rendimiento hace el traspaso de §3.5 y sale: Calidad vuelve a abrirse.
6. Si la instancia ni siquiera arranca, o no se puede volver a Calidad, Rendimiento **no** sale: muestra su ventana con
   el motivo y el botón «Modo Calidad».

Durante esa partida no corre nada de lo que depende de Electron: Discord, historial de rendimiento, diagnóstico de
crashes ni overlay. La partida y el tiempo jugado sí quedan registrados (los anota Rendimiento).

En el modo Rendimiento, `afterLaunch = "performance"` equivale a `hide`.

---

## 4. `data/launchmode.json`

### 4.1 Forma

```json
{
  "protocol": 1,
  "preferred": "performance",
  "quality": {
    "exec": "/home/usuario/Aplicaciones/Venus-Launcher-6.2.0.AppImage",
    "args": [],
    "version": "6.2.0",
    "pid": null,
    "startedAt": 1766760000000,
    "capabilities": ["authHelper", "handover"]
  },
  "performance": {
    "exec": "/home/usuario/.config/.venuslauncher/bin/venus-performance-0.1.0",
    "version": "0.1.0",
    "pid": 23456,
    "startedAt": 1766760100000,
    "readyAt": 1766760100900,
    "capabilities": ["play", "handover"]
  },
  "handover": null
}
```

| Clave | Tipo | Quién la escribe | Significado |
|---|---|---|---|
| `protocol` | entero | ambos, en cada escritura | Versión de este documento que entiende quien escribió |
| `preferred` | `"quality"` \| `"performance"` | Calidad (§3.6) y Rendimiento (§3.5) | Último modo elegido; ausente = `"quality"` |
| `quality.exec`, `quality.args` | texto, lista de textos | Calidad | Cómo ejecutarlo (§2) |
| `quality.version` | texto | Calidad | `app.getVersion()`; Rendimiento lo usa como `${launcher_version}` del juego |
| `quality.pid` | entero \| null | Calidad | PID mientras está abierto (desde antes de cargar los módulos hasta el final del cierre); `null` al salir bien |
| `quality.startedAt` | ms | Calidad | Último arranque; también decide la apertura semanal para buscar actualizaciones (§3.6 paso 6) |
| `quality.capabilities` | lista de textos | Calidad | `"authHelper"` (§1), `"handover"` (entiende `--quality` y `--wait-pid`) |
| `performance.exec`, `performance.version` | texto | Calidad al preparar el binario (§5.2) y Rendimiento al arrancar | Binario que se usa |
| `performance.pid` | entero \| null | Rendimiento | PID mientras tiene el candado; `null` al salir bien |
| `performance.startedAt` | ms | Rendimiento | Último arranque |
| `performance.readyAt` | ms \| null | Rendimiento | Cuándo dibujó su primer cuadro en este arranque |
| `performance.capabilities` | lista de textos | Rendimiento | `"play"`, `"handover"` y, si es la ventana en Unix, `"raise"` (§3.7) |
| `handover` | objeto \| null | Calidad lo pone, Rendimiento lo borra | Traspaso a Rendimiento sin confirmar: `{ "to": "performance", "at": <ms>, "fromPid": <pid> }` |

Reglas:

- Archivo ausente = `{ "protocol": 0, "preferred": "quality" }` y secciones vacías.
- Archivo que no se puede interpretar = ausente; quien escriba después lo aparta como `.corrupt-<ms>` y lo
  reemplaza.
- Cada programa escribe solo sus claves, releyendo el archivo justo antes y conservando todo lo demás.
- Un `pid` puede quedar viejo tras un cierre abrupto: siempre se comprueba que el proceso viva (§3.4).
- Compatibilidad: las claves y capacidades nuevas se agregan sin subir `protocol`. `protocol` sube solo con un
  cambio incompatible; quien lee un `protocol` mayor que el suyo actúa como si el otro programa no existiera
  (Calidad no redirige; Rendimiento no invoca el ayudante ni ofrece el traspaso, y pide actualizar).

### 4.2 Qué escribe cada uno y cuándo

Calidad:

- En cada arranque normal (§3.6 paso 7): primero `quality.pid` y `quality.startedAt` (antes de cargar nada, para
  la exclusión) y, con la app lista, `protocol` y `quality = { exec, args, version, pid, startedAt, capabilities }`.
- Al terminar de cerrarse (`will-quit`): `quality.pid = null`.
- Al preparar el binario (§5.2): `performance.exec` y `performance.version`.
- En el traspaso: `preferred` y `handover`.

Rendimiento (`modes::announce_performance`, `retire_performance`, `mark_ready`, `set_preferred`):

- Al tomar el candado: `protocol`, y `performance = { exec: <ruta propia>, version, pid, startedAt, readyAt: null, capabilities }`.
  Si al volver a mirar Calidad está abierto (§3.3 paso 6b): `performance.pid = null` y no entra.
- Tras el primer cuadro de la ventana: `performance.readyAt = <ahora>` y `handover = null`.
- Al salir: `performance.pid = null`.
- En el traspaso a Calidad: `preferred = "quality"`; si Calidad no arranca, el valor que había antes.

### 4.3 Para no quedar encerrado en Rendimiento

- `--quality` siempre abre Calidad y deja `preferred = "quality"`. El instalador puede crear un acceso
  "Venus Launcher (Calidad)" con ese argumento.
- Calidad anota `handover` antes de redirigir; Rendimiento lo borra recién cuando su ventana ya se ve. Si en el
  arranque siguiente de Calidad `handover` sigue puesto y Rendimiento no está vivo, la redirección se desactiva
  sola (§3.6 paso 4).
- Si Rendimiento no puede crear su ventana, abre Calidad con `--quality --perf-failed` (§3.3 paso 8).
- Los enlaces `venus://` y los accesos `--play-instance=…` abren siempre Calidad.

---

## 5. Cómo viaja el binario de Rendimiento con la app

### 5.1 Empaquetado

- La compilación de release deja en `native/dist/<os>-<arch>/` (`os` = `linux` | `win` | `mac`; `arch` = `x64` |
  `arm64` | `universal`, los mismos nombres que las macros `${os}` y `${arch}` de electron-builder):
  - `venus-performance[.exe]` y `venus[.exe]` (en Linux y macOS con modo 0755);
  - `perf-manifest.json`: `{ "version": "0.1.0", "protocol": 1, "files": { "venus-performance": { "size": <bytes>, "sha1": "<hex>" }, "venus": { … } } }`.
    En macOS `size` y `sha1` describen el binario antes de firmar: la firma del `.app` (también la ad hoc) lo reescribe. Ahí no hace falta copia estable (§5.2), así que nadie los compara; `scripts/check-package.js` pide en su lugar que el binario sea universal.
- `package.json`, `build.extraResources`: se suma `{ "from": "native/dist/${os}-${arch}", "to": "perf" }`.
  Queda en `process.resourcesPath/perf/`, al lado de `app.asar`.
- macOS: binario universal (`lipo` de x86_64 y aarch64); la firma ad hoc tiene que cubrirlo.
- `scripts/check-package.js` falla si el paquete trae `perf/` y no coincide con su manifiesto. Si falta
  `perf/venus-performance[.exe]` avisa (el paquete sale sin el modo y en Ajustes no aparece) y solo falla con
  `VENUS_REQUIRE_PERF=1`. En `.github/workflows/build.yml` el job de Linux exige el binario dentro del paquete; los
  de Windows y macOS compilan el lado Rust con `continue-on-error` a propósito, para que un fallo ahí no corte la
  publicación del launcher.

### 5.2 Desde dónde se ejecuta (`resolveBinary()` en `launchmode/boot.js`)

| Paquete | Ruta que se ejecuta |
|---|---|
| Instalado en Linux y macOS (`.app`, carpeta descomprimida) | `<resourcesPath>/perf/venus-performance`, en el lugar |
| Instalado en Windows (NSIS) | copia estable |
| Desarrollo (`!app.isPackaged`) | `native/target/release/venus-performance[.exe]`, en el lugar |
| AppImage (`process.env.APPIMAGE`) | copia estable |
| Portable de Windows (`process.env.PORTABLE_EXECUTABLE_DIR`) | copia estable |

Copia estable: el montaje del AppImage (`/tmp/.mount_*`) desaparece cuando Electron sale, y la carpeta temporal
del portable se borra al terminar. En Windows instalado la carpeta perdura, pero el instalador de NSIS busca y
termina todo proceso cuya ruta empiece con la carpeta de instalación: una actualización ya descargada se instala
al cerrar el launcher (justo lo que pasa al cambiar de modo) y mataría al modo Rendimiento recién abierto. Antes
de lanzar, Electron copia los binarios a una carpeta que perdura:

1. Destino: `<raíz>/bin/` (la raíz ya ejecuta Java desde `runtime/`, así que admite ejecutables).
   Nombres: `venus-performance-<versión>[.exe]` y `venus-<versión>[.exe]`, con la versión de `perf-manifest.json`.
2. Si el destino ya existe con el tamaño y el sha1 del manifiesto, se usa tal cual.
3. Si no: se copia a `<destino>.<pid>.tmp`, `fsync`, `chmod 0755` (fuera de Windows) y `rename` sobre el destino.
4. Se borran las versiones anteriores (`venus-performance-*`, `venus-*`) de esa carpeta; los errores se ignoran
   (en Windows una puede estar en uso).
5. Se comprueba que arranca con `--selfcheck` (§5.4). Si falla en Linux (por ejemplo, carpeta montada `noexec`),
   se repite todo con destino `${XDG_DATA_HOME:-~/.local/share}/venus-launcher/bin/`. Si tampoco: no disponible.
6. Se anota `performance.exec` y `performance.version` en `launchmode.json`.

Si no hay binario o no arranca, `launchmode:status` devuelve `available: false` con el motivo (`missing`,
`noexec`, `selfcheck`) y la fila de Ajustes queda deshabilitada.

### 5.3 Rendimiento abierto directamente desde la copia

Sin `--data-dir` (por ejemplo, desde un acceso directo), la raíz se resuelve así (`paths::resolve_data_root`):

1. `VENUS_DATA_DIR`;
2. `PORTABLE_EXECUTABLE_DIR/VenusData`;
3. **si el ejecutable está en `<X>/bin/` y existe la carpeta `<X>/data` → la raíz es `X`** (cubre la copia
   estable, también la del portable, que no hereda `PORTABLE_EXECUTABLE_DIR`);
4. `dataDir` de `<userData>/venus-location.json`;
5. `<appData>/.venuslauncher`.

Los pasos 1, 2, 4 y 5 son los de `resolveDataDir` de Electron, en el mismo orden.

### 5.4 `--selfcheck`

`venus-performance --selfcheck` escribe en stdout una línea y sale con 0, sin abrir ninguna ventana, sin leer la
carpeta de datos y sin tomar el candado:

```
VENUS-PERF OK <versión> protocol=1
```

Electron lo ejecuta con un límite de 5 s. Cualquier otra salida, código o demora = no disponible.

### 5.5 Entorno de los procesos hijos

- Electron, al lanzar Rendimiento desde un AppImage, quita del entorno del hijo `APPDIR`, `OWD`, `ARGV0` y las
  entradas del montaje en las listas de rutas (`PATH`, `LD_LIBRARY_PATH`, `XDG_DATA_DIRS`,
  `GSETTINGS_SCHEMA_DIR`…). `APPIMAGE` se deja (§2 paso 4).
- Rendimiento hace la misma limpieza, por las dudas, en todo proceso que lanza: Java, el ayudante y Calidad
  (`osproc::clean_env`).

---

## 6. Qué tiene que hacer cada lado

Electron (versión que publique el modo Rendimiento):

- [ ] Rama `--venus-auth` en `main.js` (§1.6).
- [ ] `src/main/modules/launchmode/boot.js`: `--wait-pid`, chequeo de `performance.pid`, anti-encierro,
      redirección, `resolveBinary()` con la copia estable y `--selfcheck` (§3.6, §5.2).
- [ ] `src/main/modules/launchmode.js`: sección `quality`, `launchmode:status`, `launchmode:switch`, `onQuit`.
- [ ] Argumentos `--quality` y `--perf-failed`.
- [ ] Fila en Ajustes > General y textos en los 14 idiomas (`docs/contrato/cambio-de-modo.md` §3 E-F).
- [ ] `extraResources` y chequeo del paquete (§5.1).

Rust:

- [ ] `venus-core::modes`: `launchmode.json`, candado, detección de Calidad, ubicación del ejecutable, traspaso.
- [ ] `venus-core::accounts`: invocación del ayudante e interpretación de su línea.
- [ ] `venus-performance`: argumentos de §3.1, `--selfcheck`, confirmación tras el primer cuadro, salida de
      emergencia de §3.3 paso 8.
- [ ] Empaquetado a `native/dist/<os>-<arch>/` con `perf-manifest.json`.

---

## 7. Sin comprobar todavía

Nada de esto se ejecutó: son decisiones de diseño sobre el código leído. Hay que verificar en cada sistema:

- Que el stdout del ejecutable de Electron llegue por pipe: `Venus Launcher.exe` es de subsistema gráfico; el
  AppImage pasa por su `AppRun`; el portable de Windows pasa por un lanzador que extrae la app.
- Que el ayudante arranque sin sesión gráfica completa (en Linux `safeStorage` exige que la app haya emitido
  `ready`) y que en macOS no dispare un aviso del Llavero ni deje el ícono en el Dock.
- Cuánto tarda y cuánta memoria usa el ayudante (estimación: 1-3 s y 100-150 MB transitorios).
- Que `${os}` y `${arch}` se expandan en `extraResources.from` con la versión de electron-builder del proyecto,
  y qué pasa si la carpeta no existe.
- Que el nombre de proceso de Electron en Linux empiece con `venus` o `electron` en todos los paquetes (§3.4 a).
- Que `<raíz>/bin` no esté en un sistema de archivos `noexec` en instalaciones reales, y el comportamiento de
  SmartScreen y antivirus con un `.exe` sin firmar copiado a la carpeta de datos.
