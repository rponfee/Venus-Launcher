# Contrato: java

JAVA EN VENUS LAUNCHER 6.1.1 (base para el modo Performance en Rust)
Abreviaturas: J = src/main/core/java.js, I = src/main/core/instances.js, M = src/main/core/minecraft.js.

1) QUE JAVA PIDE UNA VERSION
- Al lanzar NO se deduce del numero de version: sale del JSON de version fusionado (cadena inheritsFrom), campo javaVersion {component, majorVersion}; gana el hijo (M:149). Si falta: {jre-legacy, 8} (M:168). Los loaders lo heredan del JSON vanilla.
- Componente -> major (J:18-26): jre-legacy=8, java-runtime-alpha=16, -beta=17, -gamma=17, -gamma-snapshot=17, -delta=21, -epsilon=25. Inversa en J:29.
- majorForMinecraft (J:81-101) es solo para avisos/UI sin JSON: >=26.x -> 25; 1.21+ y 1.20.5+ -> 21; 1.18-1.20.4 -> 17; 1.17 -> 16; resto 8 (snapshots NNwNN, J:85-92).
- Compatibilidad (J:75-78): si pide 16 vale 16 o 17; el resto, major exacto.

2) ORDEN AL PULSAR JUGAR (resolveJava, I:449-460)
a. Override por instancia: instances/<id>/venus-instance.json -> java.path (string; "" = automatico; default I:281). Si no esta vacio y el archivo existe se usa tal cual, SIN validar version (I:450-451); si no existe cae a automatico en silencio. No hay ruta global de Java: settings solo tiene jvmPreset/jvmArgs (src/main/core/settings.js:27-28). checkJavaFor (J:464-476) solo da avisos (src/main/modules/preflight.js:32).
b. Arranque rapido: instances/<id>/.venus/prepared.json {v:1, versionId, hash, verifiedAt, javaPath, javaComponent, javaArch}. Con marcador fresco (<7 dias, I:33, 406-416), mismo javaComponent y javaArch, y javaPath existente, se usa sin red ni ejecutar java (I:455-456, 499). javaPath es ruta ABSOLUTA.
c. ensureRuntime(component, majorVersion, task, {arch}) (I:459).
Luego game.js corre "java -version" para saber el major y elegir flags de GC (src/main/core/game.js:205-211; src/main/core/launch.js:59-73).

3) ensureRuntime (J:363-402)
- dir = runtime/<component> (o <component>-x64 si la arquitectura pedida difiere de la del launcher: solo Apple Silicon + Rosetta; J:54-56, 366-367).
- Existente = hay dir/.venus-runtime.json Y findJava(dir) da ejecutable (J:368-369). SIN marcador se trata como no instalado y se reinstala.
- Indice de Mojang (J:15-16, 243-249): https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json, cacheado en cache/java-runtimes.json 6 h (por mtime); sin red usa la copia vieja (src/main/core/http.js:541-577); si falla, index=null.
- Entrada: index[plataforma][component][0] (J:252-258). Plataformas (J:31-41, 46-50): windows-x64 | windows-x86 | windows-arm64 (respaldo windows-x64); mac-os | mac-os-arm64 (respaldo mac-os); linux (x64) | linux-i386 | linux-<arch>.
- Vigente si no hay indice, o no hay entrada, o marker.source == "mojang:"+entry.version.name, y ademas pasa verifyRuntime (J:378-381). Si el indice trae otra version.name, REINSTALA (actualizacion automatica).
- Si la instalacion falla (J:387-401): usa el anterior si funciona; si no, otro runtime de runtime/ con major compatible o un Java del sistema (J:273-285); si no, error.

4) DESCARGAS
- Primario Mojang (J:169-200): GET entry.manifest.url -> { files: { "<rel>": {type:'directory'} | {type:'file', executable, downloads:{raw:{url,sha1,size}}} | {type:'link', target} } }. Solo usa downloads.raw (ignora lzma), 12 en paralelo, verifica sha1 (J:187-192). Fuera de Windows: chmod 755 a los executable y crea los symlinks (J:193-199).
- Respaldo Adoptium (J:203-241) si no hay entrada o falla Mojang (J:296-314): GET https://api.adoptium.net/v3/assets/latest/<major>/hotspot?architecture=<x64|aarch64|x32|arm>&image_type=jre&os=<windows|mac|linux>&vendor=eclipse; usa binary.package {link, checksum sha256, size} (J:206-209); baja a cache/java/adoptium-<major>-<os>-<arch>.<zip|tar.gz> (J:217), extrae (zip en Windows, tar.gz en el resto) y borra el archivo. Para 16 prueba 16 y luego 17 (J:215).
- Instalacion atomica (J:289-348): todo va a <dir>.partial; se valida con "-version"; se escribe el marcador; dir -> <dir>.old-<ts>, .partial -> dir, se borra .old. *.partial y *.old-N se ignoran al listar (J:414).

5) LAYOUT EN DISCO
runtime/<component>[-x64]/
  .venus-runtime.json {source:"mojang:<version.name>"|"adoptium:<major>", component, major:int, arch:"x64"|"arm64"|"ia32", installed:epoch ms} (J:326)
  Mojang Linux/Windows: bin/ conf/ legal/ lib/ release en la raiz.
  Mojang macOS: jre.bundle/Contents/Home/bin/java.
  Adoptium: una subcarpeta (jdk-<ver>-jre/) con bin/; en macOS <sub>/Contents/Home/bin/java.

6) EJECUTABLE POR SO (findJava, J:103-130)
Candidatos en orden: bin/java, jre.bundle/Contents/Home/bin/java, Contents/Home/bin/java; primero en dir y luego en cada subcarpeta directa (un nivel). En Windows el nombre pasa a javaw.exe (juego) o java.exe con consoleExe=true (J:107-110). toConsoleJava cambia javaw.exe -> java.exe para "-version" e instaladores (J:132-135; src/main/core/loaders/forge.js:225-226). El juego se lanza con javaw.exe en Windows, detached, stdout/stderr por pipe, env heredado (src/main/core/launch.js:272-279).

7) VALIDACION (J:140-166, 263-269)
"<java> -version" (timeout 15 s); busca version "X" en stdout+stderr; major = segundo numero si empieza con "1." (1.8.0_x -> 8), si no el primero. Cache en memoria por ruta+mtime; "verified" dura solo la sesion. No se re-verifican hashes del runtime al arrancar: solo marcador + ejecutable + "-version".
Java del sistema (J:426-460): JAVA_HOME, ~/.jdks, /usr/lib/jvm, /opt/java, JavaVirtualMachines en macOS, proveedores en Program Files.

8) CARPETA REAL (solo estructura)
runtime/ tiene un unico runtime: java-runtime-epsilon/ con bin/ conf/ legal/ lib/ release y .venus-runtime.json = {source:"mojang:25.0.5.1-1", component:"java-runtime-epsilon", major:25, arch:"x64", installed:<ms>}. bin/java ejecutable; 149 archivos + 205 symlinks, 112 MB. El source coincide con version.name de cache/java-runtimes.json. No existe cache/java/ (nunca se uso Adoptium). La unica instancia (fabric, MC 26.2) tiene java.path="" y su prepared.json apunta a <datos>/runtime/java-runtime-epsilon/bin/java, javaComponent "java-runtime-epsilon", javaArch null. Todo coincide con el codigo.

9) PROPUESTA RUST (MVP)
Mismo orden: java.path -> prepared.json -> runtime/<component> con marcador y ejecutable -> instalar desde Mojang (Adoptium despues). Si Rust instala: misma carpeta, .partial + rename y el mismo .venus-runtime.json, o Electron lo reinstalara. El major puede leerse de marker.major o de JAVA_VERSION en release, sin lanzar un proceso (sugerencia; Electron no lo hace).

## Riesgos
- **Runtime sin marcador se reinstala**: Electron considera inexistente cualquier runtime/<component> sin .venus-runtime.json (src/main/core/java.js:368-369) y lo reemplaza. Si Rust instala un runtime debe escribir el marcador con el mismo formato (source "mojang:<version.name>", component, major, arch, installed; java.js:326), o el modo Calidad volvera a bajar ~110 MB.
- **Dos programas instalando a la vez**: La instalacion usa <dir>.partial y renombra dir -> <dir>.old-<ts> (java.js:292-346) sin ningun archivo de bloqueo entre procesos. Si Rust y Electron preparan el mismo runtime en paralelo pueden borrarse el .partial o dejar una carpeta a medias. Rust necesita un lock propio o no instalar mientras Electron este abierto.
- **Actualizacion automatica cambia el runtime bajo un juego abierto**: Cuando el indice de Mojang publica otra version.name, ensureRuntime reinstala (java.js:379-386). En Linux/macOS el rename funciona aunque un juego lanzado por el otro programa este usando ese Java; el .old se borra despues (java.js:346). Para el MVP conviene que Rust NO actualice: usar lo instalado si hay marcador y ejecutable.
- **Override de Java sin validar**: java.path de la instancia se usa si el archivo existe, sin comprobar version ni que sea un Java (src/main/core/instances.js:450-451); los chequeos son solo avisos (src/main/modules/preflight.js:32). Un Java incorrecto falla recien al lanzar. Rust deberia al menos mostrar un error claro de spawn.
- **javaPath absoluto en prepared.json**: prepared.json guarda la ruta absoluta del ejecutable (instances.js:506). Si la carpeta de datos se mueve o el runtime se reinstala con otra estructura (Mojang raiz vs. subcarpeta de Adoptium), la ruta deja de existir y hay que volver a resolver. Rust debe tratarlo como cache y comprobar existencia, igual que instances.js:455.
- **Plataformas sin runtime de Mojang**: En Linux no x64/ia32 el codigo arma la clave linux-<arch> con el nombre de Node (java.js:34), p. ej. linux-arm64, que no esta en el indice cacheado en la PC de desarrollo; ahi todo depende de Adoptium (java.js:306-309). Si el MVP de Rust omite Adoptium, ARM Linux queda sin Java automatico. En Apple Silicon ademas hay runtimes x64 con Rosetta y carpeta <component>-x64 (java.js:54-56, 67-72, 376-383).
- **Symlinks y permisos del manifest**: El manifest de Mojang trae entradas type 'link' y flag executable (java.js:177-185, 193-199); en el runtime real hay 205 symlinks. Si Rust no crea los links ni aplica chmod 755, Java no arranca en Linux/macOS. Electron ignora errores de chmod/symlink en silencio (.catch vacios), asi que un runtime roto solo se detecta por el "-version" posterior.
- **Costo de 'java -version' en cada sesion**: La cache de versiones y el conjunto verified viven solo en memoria (java.js:138, 261); game.js siempre pide el major (src/main/core/game.js:205) porque los flags de GC dependen de el (src/main/core/launch.js:59-73). Rust tendra que lanzar el proceso o leer el major del marcador/archivo release; para un java.path personalizado no hay marcador y hace falta ejecutar "-version".

## Dudas abiertas
- Para el MVP, ¿Rust debe poder instalar runtimes (Mojang y/o Adoptium) o alcanza con usar los ya instalados y, si falta alguno, pedir al usuario que abra el modo Calidad una vez?
- ¿Rust debe aplicar la actualizacion automatica del runtime cuando cambia version.name en el indice, o solo Electron actualiza?
- ¿Se necesita soporte de Apple Silicon con Java x64/Rosetta (carpeta <component>-x64, javaArch en prepared.json) en la primera version, o el MVP es solo Linux/Windows x64?
- ¿Rust debe escribir/actualizar prepared.json (javaPath, javaComponent, javaArch) como hace Electron, o solo leerlo? Escribirlo exige calcular el mismo 'hash' de version que usa minecraft.resolveVersionLocal (fuera de este modulo).
- ¿Hace falta un mecanismo de bloqueo compartido entre los dos programas para instalaciones en runtime/ (hoy no existe ninguno)?
- No verifique en disco la estructura real de un runtime de Adoptium ni de macOS (en la PC de desarrollo solo hay uno de Mojang para Linux x64); lo descrito para esos casos sale del codigo (java.js:103, 212-231) y del comentario del test src/main/core/test/java-platform.test.js:3.
