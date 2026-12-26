# Contrato: msa-auth

AUTENTICACION MSA -> MINECRAFT (solo RENOVAR). Fuente: src/main/core/accounts.js (unico modulo con el flujo; skins/api.js y svcstatus solo consumen el token o chequean estado).

1) ARCHIVO data/accounts.json (accounts.js:69-82; confirmado en la carpeta real)
{ selected: "<id>", clientId: "<uuid aleatorio del launcher>", accounts: [...] }
- offline: { id:"offline-<uuid32>", type:"offline", name, uuid(32 hex sin guiones), addedAt(ms) }
- msa: { id:"msa-<uuid32>", msClient:"<client id>", type:"msa", name, uuid(32 hex sin guiones), addedAt, refresh:"enc:<b64>", token:"enc:<b64>", expiresAt(ms epoch), xuid:"<16 digitos>"|null, entitled:bool|null, needsLogin:bool } (accounts.js:303-318)
- Cuenta activa: selected si existe, si no accounts[0] (:104, :424). No hay cache en memoria: Electron relee el archivo en cada operacion (:71, :371, :423), asi que ve lo que escriba Rust.

2) CIFRADO (BLOQUEANTE) src/main/core/cipher.js:19-33, main.js:184,205
refresh y token van como "enc:"+base64(safeStorage.encryptString). Otros prefijos: "mem:<id>" (solo en memoria de Electron: ilegible para Rust), "raw:"+base64 (legado sin cifrar), sin prefijo = texto plano.
En la PC de desarrollo el binario empieza con "v11" y (len-3)%16==0 => formato OSCrypt Linux con clave del llavero: AES-128-CBC, PKCS7, IV = 16 espacios, clave = PBKDF2-HMAC-SHA1(password del llavero, sal "saltysalt", 1 iteracion, 16 bytes). "v10" = misma receta con password fija "peanuts". Escritorio KDE con kwalletd6 activo => la password esta en KWallet (no en archivo: "Local State" de ~/.config/Venus Launcher no tiene os_crypt). Windows: v10 + nonce 12 + AES-256-GCM con clave DPAPI en Local State/os_crypt.encrypted_key. macOS: Keychain. Rust debe descifrar Y volver a cifrar en el mismo formato.

3) CLIENTE OAUTH (accounts.js:16-31)
client = acc.msClient ausente o "00000000402b5328" -> LEGACY; otro -> Azure. Publico, sin client_secret (app-config.js:23-25 "No es secreto"; msClientId vacio hoy => todas las cuentas son LEGACY, confirmado en la real).
- LEGACY: token https://login.live.com/oauth20_token.srf, redirect https://login.live.com/oauth20_desktop.srf, scope "service::user.auth.xboxlive.com::MBI_SSL".
- Azure: token https://login.microsoftonline.com/consumers/oauth2/v2.0/token, redirect https://login.microsoftonline.com/common/oauth2/nativeclient, scope "XboxLive.signin offline_access".
El refresh token solo vale con el cliente que lo emitio (:12-15): usar siempre acc.msClient.

4) CUANDO RENOVAR (getLaunchAccount :422-451)
offline -> { type:"offline", name, uuid, accessToken:"0", clientId:data.clientId, xuid:"0" } sin red (:426).
msa: left = expiresAt - now; usable = token descifra && left > 60 s (:39,:430). Si left < 10 min o token ilegible (:38,:431):
- needsLogin==true: no renovar; si !usable -> sessionExpired; si usable se usa el viejo.
- si no: renovar. Si falla y usable -> seguir con el token viejo (aviso). Si falla y !usable: error de red -> refreshFailed; otro -> se propaga.
Resultado: { type:"msa", name, uuid, accessToken, clientId:data.clientId, xuid: acc.xuid || claim xuid del JWT || "0" } (:447-450).

5) PASOS DE RENOVACION (refreshAccount :368-410; timeout 25 s por pedido :40,:145)
a) POST tokenUrl, Content-Type application/x-www-form-urlencoded, Accept application/json; cuerpo: client_id, redirect_uri, scope, grant_type=refresh_token, refresh_token (:180-193). Exito = 2xx && sin "error" && access_token. Puede traer refresh_token nuevo.
b) POST https://user.auth.xboxlive.com/user/authenticate (JSON, Accept json): { Properties:{ AuthMethod:"RPS", SiteName:"user.auth.xboxlive.com", RpsTicket:T }, RelyingParty:"http://auth.xboxlive.com", TokenType:"JWT" }. Probar T = access_token y despues T = "d="+access_token; vale el primero con 2xx y Token (:266-283).
c) POST https://xsts.auth.xboxlive.com/xsts/authorize: { Properties:{ SandboxId:"RETAIL", UserTokens:[xbl.Token] }, RelyingParty:"rp://api.minecraftservices.com/", TokenType:"JWT" } (:285-290). uhs = xsts.DisplayClaims.xui[0].uhs, o el de XBL (:291).
d) POST https://api.minecraftservices.com/authentication/login_with_xbox { identityToken:"XBL3.0 x=<uhs>;<xsts.Token>" } -> access_token, expires_in (:293-295).
e) GET https://api.minecraftservices.com/minecraft/profile con Authorization: Bearer -> { id (32 hex), name } (:234-242). Electron ademas consulta en paralelo /entitlements/mcstore (items[].name en {product_minecraft, game_minecraft}) solo para el campo entitled; con perfil presente se permite jugar aunque entitled sea null o false (:245-251). Para Rust alcanza el perfil; conservar el entitled anterior.
f) expiresAt = claim exp del JWT *1000; si no hay, now + (expires_in||86400)*1000. xuid = claim xuid del JWT (payload base64url, sin validar firma) (:207-215, :298-300).
g) Validar profile.id == acc.uuid ignorando guiones; si difiere -> sessionExpired (:385).

6) QUE SE PERSISTE (:386-391, :303-318)
Releer el archivo, ubicar la cuenta por id y actualizar: name (puede cambiar), uuid, msClient, refresh = cifrar(refresh_token nuevo, o el anterior si no vino), token = cifrar(access token MC), expiresAt, xuid (nuevo || anterior), entitled, needsLogin=false; addedAt se conserva. No tocar selected ni las demas cuentas. Escritura como util.js:88-98: archivo tmp en la misma carpeta, fsync, rename; JSON con sangria de 2. Electron no usa bloqueo de archivo: leer-modificar-escribir justo antes de renombrar.

7) ERRORES (codigos internos; textos en src/main/i18n/es/accounts.js)
- Sin refresh token o ilegible -> sessionExpired (:381).
- Token endpoint con grant refresh: error en {invalid_grant, interaction_required, consent_required, invalid_client} -> sessionExpired; temporarily_unavailable o HTTP>=500 -> msUnavailable; resto -> msRejected (:169-178).
- sessionExpired SIEMPRE persiste needsLogin=true y pide iniciar sesion de nuevo (:393-400): en Rust = boton "Abrir modo Calidad".
- XBL/XSTS con XErr en {2148916227, 2148916229, 2148916233, 2148916234, 2148916235, 2148916236, 2148916237, 2148916238} -> xerr_<codigo> (mensaje propio); otro -> xstsFailed; XBL sin Token ni XErr -> xblFailed (:44, :196-204, :280-283).
- login_with_xbox o profile 429 -> mcRateLimited; otro no-2xx -> mcLoginFailed / profileFailed (:294-295, :237-238). Con app Azure sin aprobar, login_with_xbox da 403 (docs/login-microsoft.md:13).
- Perfil 404 o sin id/name -> noGame / noProfile / noProfileOrGame segun licencias, incluida /entitlements/license?requestId=<uuid> (:252-259).
- Fallo de red o timeout -> network {service: Microsoft | Xbox Live | Minecraft} (:61-65, :143-149).
- Sin cuentas -> noAccount (:425).
Una sola renovacion a la vez por cuenta dentro del proceso (:366-369).

8) VALORES PARA EL JUEGO (src/main/core/launch.js:160-174)
auth_player_name=name; auth_uuid=uuid (sin guiones, tal cual); auth_access_token=accessToken||"0"; auth_session = msa ? "token:<accessToken>:<uuid>" : "-"; clientid=data.clientId||"0"; auth_xuid=xuid||"0"; user_type = msa ? "msa" : "legacy"; user_properties="{}"; version_type="Venus Launcher". clientId sale de accounts.json raiz; si falta, Electron genera un UUID al cargar y lo guarda en la siguiente escritura (:75).

9) NO HACE FALTA EN RUST: login interactivo, PKCE, authorize (:321-362); alta de cuenta offline (uuid = md5 "OfflinePlayer:<name>" version 3, util.js:153-158).

## Riesgos
- **Descifrar safeStorage desde Rust es el punto critico**: refresh y token estan cifrados con safeStorage de Electron (cipher.js:21,28). En la PC de desarrollo el formato es v11 (clave en KWallet, KDE con kwalletd6). Rust necesita leer la password del llavero: el nombre exacto de la entrada (carpeta '<app> Keys' / clave '<app> Safe Storage', o los genericos 'Chromium Keys' / 'Chromium Safe Storage'; en libsecret el atributo application) depende de Electron 44.7.0 y NO lo verifique, porque implica leer un secreto del llavero. Hay que confirmarlo en la implementacion con permiso del usuario. Sin esa clave el modo Rendimiento solo puede jugar con cuentas offline.
- **Tres backends distintos por sistema operativo**: Linux: v10 (password fija) / v11 (libsecret o KWallet, segun escritorio) con AES-128-CBC; Windows: clave AES-256-GCM protegida con DPAPI en 'Local State' de la carpeta userData de Electron; macOS: Keychain con PBKDF2 de 1003 iteraciones. Las recetas de Windows y macOS las cito de memoria de Chromium OSCrypt, no del codigo de ROOT: hay que validarlas contra un valor real antes de darlas por buenas. El MVP deberia cubrir primero Linux y degradar con mensaje claro en el resto.
- **Valores 'mem:' o backend basic_text**: Si Electron no tenia llavero usable (o el backend era basic_text en Linux), guarda 'mem:<id>' y el secreto vive solo en la memoria de ese proceso (cipher.js:14-24). Rust no puede leerlo nunca: debe tratarlo como sesion ausente y mandar al modo Calidad.
- **Rotacion del refresh token entre dos programas**: Si Rust renueva y recibe un refresh_token nuevo pero no logra guardarlo en formato legible por Electron, el modo Calidad puede quedar con uno viejo y terminar marcando needsLogin. Rust debe cifrar con la misma clave y formato (mismo prefijo v10/v11 que tenia el valor original) y, si no puede cifrar, no escribir el archivo y usar el token solo en memoria.
- **Carrera de escritura sobre accounts.json**: Electron no bloquea el archivo: lee, modifica y renombra (accounts.js:87-96, util.js:88-98). Si los dos modos estan abiertos y escriben a la vez, gana el ultimo y se puede perder un cambio (por ejemplo una cuenta recien agregada). Mitigar releyendo justo antes de escribir y cambiando solo los campos de la cuenta renovada; idealmente no renovar si el modo Calidad esta abierto.
- **Dependencia del client id del launcher oficial**: Todas las cuentas actuales usan 00000000402b5328 (accounts.js:16-22; docs/login-microsoft.md:3). Si Microsoft lo restringe, la renovacion devuelve invalid_client y la cuenta queda con needsLogin=true (accounts.js:171). No es un problema nuevo del modo Rendimiento, pero lo hereda.
- **Ubicacion de la carpeta de datos no es fija**: main.js:37-48: VENUS_DATA_DIR, luego PORTABLE_EXECUTABLE_DIR/VenusData, luego dataDir de venus-location.json en userData de Electron, y recien despues <appData>/.venuslauncher. Rust debe repetir ese orden o leera otro accounts.json.

## Dudas abiertas
- Nombre exacto de la entrada del llavero que usa Electron 44.7.0 para safeStorage en la PC de desarrollo (KWallet: carpeta y clave; libsecret: atributo application). Hay que confirmarlo leyendo el llavero con permiso del usuario; no lo hice por ser un secreto.
- Alternativa si no se quiere tocar el llavero desde Rust: que el modo Calidad (Electron) escriba una copia de la sesion para el modo Rendimiento con un esquema de cifrado propio y documentado, o que Rust invoque a Electron solo para renovar. Requiere cambiar la app Electron: decidir cual de los dos caminos se prefiere.
- Si el modo Rendimiento debe poder renovar cuando el modo Calidad esta abierto al mismo tiempo, o si alcanza con delegarle la renovacion en ese caso.
- Alcance por sistema operativo del MVP: solo Linux (lo confirmado aca) o tambien Windows y macOS desde el inicio, lo que obliga a implementar y probar DPAPI y Keychain.
- Si Rust debe consultar /entitlements/mcstore para mantener el campo entitled igual que Electron, o si alcanza con conservar el valor anterior (hoy solo se guarda en accounts.js:315 y no encontre otro lector de ese campo de cuenta).
- Los textos de error: reutilizar los diccionarios de src/main/i18n/<idioma>/accounts.js (mismas claves) o escribir un juego reducido propio para Rust.
