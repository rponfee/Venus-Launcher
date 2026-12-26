# Contrato: cuentas

## 0. Verificado
Linux confirmado en la PC de desarrollo (KDE 6, blobs `v11`, nombres del llavero presentes en `dist/linux-unpacked/venus-launcher`). Del perfil real solo miré formas; no leí el llavero ni descifré nada. Windows y macOS: formato conocido de Chromium os_crypt, sin verificar acá.

## 1. Archivos (raíz de datos: main.js:37-48; `data/`: core/paths.js:37)
**data/accounts.json** (accounts.js:69-82)
```
{ "selected": "<id>"|null, "clientId": "<uuid v4 del launcher>", "accounts": [
  { "id":"offline-<uuid>", "type":"offline", "name", "uuid":"<32 hex sin guiones>", "addedAt":<ms> },
  { "id":"msa-<uuid>", "type":"msa", "msClient":"<client_id OAuth>", "name", "uuid":"<32 hex>", "addedAt":<ms>,
    "refresh":"enc:…", "token":"enc:…", "expiresAt":<ms>, "xuid":"<str>"|null, "entitled":bool|null, "needsLogin":bool } ] }
```
- Cifrados solo `refresh` (refresh token de Microsoft) y `token` (access token de Minecraft, ~24 h); el resto en claro (accounts.js:303-318).
- Sin caché: cada operación relee el archivo y escribe atómico con tmp+rename (accounts.js:71-96; util.js:88-98). Un lector externo siempre ve un JSON completo.
- `clientId` se inventa si falta y se guarda recién en la próxima escritura (accounts.js:75).

**data/secure.json** (secure.js:14-45): objeto plano `{ "<clave>": "<cifrado de JSON.stringify(valor)>" }`. Claves: `ui:sb.venus-auth*` (sesión Supabase, ipc.js:153-159), `clipupload.<proveedor>`, `serverdiscord.webhook.<id>`. No tiene nada de las cuentas de Minecraft: el modo Rendimiento no lo necesita y no debe escribirlo (secure.js lo cachea en memoria, líneas 15-19).

## 2. Cifrado (cipher.js:12-34; cableado en main.js:184, 205-206)
No hay clave propia: todo pasa por `safeStorage` síncrono de Electron 44.7. Prefijos:
- `enc:`+base64(`safeStorage.encryptString`) (cipher.js:21, 28).
- `mem:<uuid>`: sin llavero el secreto vive solo en la RAM de Electron y se pierde al cerrar (cipher.js:22-24, 29). En Linux el backend `basic_text` cuenta como "sin llavero" (cipher.js:14-18).
- `raw:`+base64 en claro (legado, solo lectura; cipher.js:30). Sin prefijo = texto plano (cipher.js:31).

Blob dentro de `enc:`:
- **Linux**: `v11` + AES-128-CBC/PKCS7, IV = 16 espacios, clave = PBKDF2-HMAC-SHA1(pass, "saltysalt", 1 iteración, 16 bytes). `pass` está en el llavero: KWallet (D-Bus `org.kde.kwalletd6` o `kwalletd5`, carpeta `Chromium Keys`, entrada `Chromium Safe Storage`, compartida con todo Chromium/Electron) o Secret Service (esquema `chrome_libsecret_os_crypt_password_v2`, atributo `application`). El backend lo elige Chromium según el escritorio o `--password-store`.
- **Windows**: `v10` + nonce de 12 bytes + AES-256-GCM (tag de 16 al final). Clave de 32 bytes en `%APPDATA%\Venus Launcher\Local State`, campo `os_crypt.encrypted_key` (base64, prefijo `DPAPI`), protegida con DPAPI de usuario.
- **macOS**: `v10` + AES-128-CBC, igual con 1003 iteraciones; `pass` en el Llavero, servicio `Venus Launcher Safe Storage`.

## 3. ¿Puede un proceso Rust (mismo usuario) descifrar?
- **Windows: sí, en silencio.** `Local State` → `CryptUnprotectData` → AES-GCM.
- **Linux: sí.** Pedir `pass` por D-Bus (KWallet `open` + `readPassword`, o Secret Service) y derivar la clave. KWallet puede mostrar un diálogo de permiso a una app nueva.
- **macOS: sí, con aviso.** La ACL del ítem está ligada a la firma de quien lo creó: otro binario dispara el pedido de contraseña del llavero. La app se firma ad-hoc (`identity: "-"`, package.json:115), así que "Permitir siempre" no sobrevive a una actualización.
- **`mem:`: imposible** en cualquier SO, incluso para otro proceso de Electron.

Descifrar no alcanza: con menos de 10 min de vida hay que renovar (accounts.js:38, 429-446): Microsoft → Xbox Live → XSTS → Minecraft → licencia, y reescribir `refresh` y `token` cifrados (accounts.js:263-318, 368-410). En Rust eso duplica ~250 líneas más el cifrado de escritura en 3 SO, y dos renovaciones a la vez pueden invalidar el refresh token.

## 4. Cuentas sin conexión (sin secretos)
- Nombre: `^[A-Za-z0-9_]{3,16}$`, con trim (accounts.js:37, 133-135).
- UUID: MD5 de `"OfflinePlayer:"+nombre` (UTF-8), `b[6]=(b[6]&0x0f)|0x30`, `b[8]=(b[8]&0x3f)|0x80`, hex sin guiones (util.js:153-158). `id = "offline-"+uuid` (accounts.js:137).
- Al lanzar: `{type:"offline", name, uuid, accessToken:"0", clientId, xuid:"0"}` (accounts.js:426). Rust lee `name` y `uuid` del archivo, no recalcula.

## 5. Cuenta activa
`selected` = id. Si no coincide con ninguna vale `accounts[0]`; sin cuentas, error `noAccount` (accounts.js:104, 424-425). Se descartan entradas sin `id` (accounts.js:76).
Al lanzar, `auth_uuid` va sin guiones y `user_type` es `msa` o `legacy` (launch.js:161-172).

## 6. Recomendación
**MVP: Rust nunca descifra ni escribe accounts.json.**
1. Lee accounts.json para mostrar la cuenta activa (nombre, tipo, `needsLogin`, `expiresAt`).
2. Offline: arma la cuenta solo, sin Electron.
3. Microsoft: invoca un **ayudante dentro del binario de Electron**, `venus-launcher --venus-auth[=<id>]`. En main.js, antes de la línea 186: sin módulos, sin ventana y sin `requestSingleInstanceLock` (como DEVSHOT, main.js:188). Tras `app.whenReady`: `paths.setRoot(resolveDataDir())`, `accounts.configure(cipher)`, `accounts.getLaunchAccount(id)`, una línea JSON por stdout (`{ok:true,account:{type,name,uuid,accessToken,clientId,xuid}}` o `{ok:false,code,message}`) y `app.exit()`. Reusa toda la renovación y deja el archivo actualizado.
4. Rust guarda el token solo en RAM y lo reusa mientras `expiresAt - ahora > 10 min`: como mucho un arranque del ayudante por día.
5. `needsLogin`, `sessionExpired` o valores `mem:` → "Abrí el modo Calidad para iniciar sesión". El login de Microsoft necesita una ventana de Chromium (accounts.js:332-338; main.js:50-75): queda solo en modo Calidad.

Por qué:
- Los fuses obligan: `onlyLoadAppFromAsar: true` (package.json:60) impide correr un script externo con el binario, y con `ELECTRON_RUN_AS_NODE` (`runAsNode: true`, package.json:56) no existe `safeStorage`. El ayudante va dentro de main.js y se publica con el launcher.
- Un archivo de traspaso con el token en claro rompe la regla de cipher.js:5-6, vence en 24 h y accounts.json hoy tiene permisos 0644.

**Fase 2 (opcional, solo lectura):** descifrado nativo de `token` en Windows y Linux cuando no hace falta renovar, para no arrancar Electron; si falla, cae al ayudante. macOS siempre por ayudante.

## Riesgos
- **El ayudante todavía no existe y obliga a tocar y republicar la app Electron**: Hoy main.js no tiene ningún modo sin ventana: el único desvío del arranque es DEVSHOT (main.js:33-35, 188). Hay que agregar la rama `--venus-auth` antes de `modulesLoader.preReady` (main.js:186) y del candado de instancia única (main.js:188). Con `onlyLoadAppFromAsar: true` (package.json:60) no hay forma de inyectarlo desde afuera: Performance mode solo funciona con cuentas Microsoft contra una versión del launcher Electron que ya traiga el ayudante. Rust debe detectar un binario viejo (sin respuesta JSON) y avisar.
- **Costo y comportamiento del ayudante sin medir**: No ejecuté nada. Arrancar el proceso principal de Electron sin ventana debería tardar del orden de un segundo y usar memoria solo de forma transitoria, pero es una estimación. Además `safeStorage` en Linux exige que la app haya emitido `ready` (electron.d.ts:12194), lo que implica sesión gráfica; en macOS puede aparecer el ícono en el Dock un instante; en Windows hay que confirmar que stdout llega por pipe desde un .exe de subsistema GUI. La renovación puede tardar: cada pedido tiene 25 s de timeout y son varios saltos (accounts.js:40, 263-301), así que el timeout de Rust debe ser de ~60-90 s.
- **Dos procesos escribiendo accounts.json**: El ayudante salta el candado de instancia única, así que puede correr con el modo Calidad abierto. Las escrituras son atómicas y `mutate` relee antes de escribir (accounts.js:87-93), pero la cola `writeQueue` y el mapa `refreshing` son por proceso (accounts.js:86, 366): dos renovaciones simultáneas de la misma cuenta pueden rotar el refresh token dos veces y dejar guardado uno ya invalidado, lo que marcaría `needsLogin`. Mitigación: que solo un modo esté abierto a la vez o un archivo de candado en `data/`.
- **Token en claro saliendo por stdout**: El JSON del ayudante lleva el access token de Minecraft. Rust debe leerlo por pipe, no registrarlo en logs ni en reportes de error, no pasarlo por argv ni variables de entorno y no escribirlo a disco. El propio launcher ya lo pasa a Java por línea de comandos (launch.js:168-169), visible en la lista de procesos del usuario: no empeora, pero tampoco hay que ampliar la exposición.
- **Formatos de Windows y macOS no verificados**: Lo descrito para Windows (clave DPAPI en `Local State`, AES-256-GCM `v10`) y macOS (Llavero, PBKDF2 1003 iteraciones) es el comportamiento histórico de Chromium os_crypt; no lo pude comprobar con Electron 44.7 porque la PC de desarrollo es Linux. En Linux el `Local State` real solo tiene `uninstall_metrics`, coherente con que la clave vive en el llavero. Esto solo afecta a la Fase 2; el MVP con ayudante no depende de esos formatos.
- **Fase 2 depende de detalles internos de Chromium**: Descifrar desde Rust replica internals que Electron puede cambiar entre versiones (Electron 44 ya expone una API asíncrona con rotación de clave, `decryptStringAsync` con `shouldReEncrypt`, electron.d.ts:12140-12159; la app hoy usa la síncrona, cipher.js:21, 28). En KDE la clave es la entrada compartida `Chromium Safe Storage` de todo Chromium/Electron, y KWallet puede pedir permiso al usuario para un binario nuevo. Por eso tiene que ser siempre opcional y con caída al ayudante.
- **Cuentas con secretos `mem:` o `needsLogin` no se pueden usar desde Performance mode**: Si el sistema no tiene llavero (o Linux cae en `basic_text`), los tokens quedan solo en la memoria del Electron que inició sesión (cipher.js:14-24) y ni Rust ni el ayudante (otro proceso) los pueden recuperar. Lo mismo si la cuenta quedó con `needsLogin` (accounts.js:393-399, 432-433). En esos casos el único camino es abrir el modo Calidad; Rust debe mostrarlo como estado normal y no como error.
- **accounts.json es legible por otros usuarios del equipo**: En el perfil real el archivo tiene permisos 0644 (igual que secure.json). Los tokens están cifrados, pero nombre de jugador, UUID, xuid y `clientId` van en claro. No es un problema nuevo, pero es otra razón para no dejar ningún archivo de traspaso con secretos en esa carpeta.

## Dudas abiertas
- ¿Cómo encuentra el programa Rust el binario de Electron para invocar el ayudante (y para 'cambiar a modo Calidad')? En Linux se distribuye como AppImage (package.json:90-96), en Windows hay instalador NSIS y un .exe portable (package.json:68-89). Hace falta decidir si ambos se instalan juntos en rutas relativas conocidas o si Electron deja escrita su ruta en algún archivo.
- ¿Rust debe pasarle la carpeta de datos al ayudante con `VENUS_DATA_DIR` (main.js:38) o dejar que la resuelva solo? La resolución tiene 4 pasos (variable de entorno, portable `VenusData`, `venus-location.json` en userData, y por defecto `appData/.venuslauncher`; main.js:37-48, ipc.js:122-125) y ambos programas deben llegar a la misma carpeta, sobre todo en la versión portable de Windows.
- ¿Se permite que el modo Calidad y el modo Rendimiento estén abiertos a la vez? Si sí, conviene un candado entre procesos para la renovación de tokens; si no, alcanza con que cada uno cierre al otro al cambiar de modo.
- ¿El MVP debe soportar cuentas Microsoft en macOS desde el primer día? La app se firma ad-hoc (package.json:115) y solo el ayudante evita los avisos del Llavero; falta comprobar que el propio ayudante no dispare un aviso después de cada actualización.
- ¿Performance mode tiene que permitir cambiar de cuenta activa? Hoy implicaría escribir `selected` en accounts.json (accounts.js:108-114). Para el MVP propongo solo mostrarla y dejar el cambio en modo Calidad, o exponerlo por el ayudante (`--venus-auth=<id>` ya permite lanzar con otra cuenta sin escribir nada).
- Sin verificar: el nombre exacto de la cuenta del ítem en el Llavero de macOS y el valor del atributo `application` en Secret Service (GNOME) para esta app. Solo importan si se hace la Fase 2 de descifrado nativo.
- ¿En qué idioma debe volver `message` del ayudante? Los errores de accounts.js salen traducidos con `t()` (accounts.js:55-59) y el idioma se fija recién al leer settings (main.js:258-259). Alternativa más simple: que Rust ignore `message` y traduzca por `code` (`noAccount`, `sessionExpired`, `refreshFailed`, `network`, `mcRateLimited`, `noGame`, `noProfile`).
