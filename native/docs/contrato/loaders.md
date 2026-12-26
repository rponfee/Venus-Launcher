# Contrato: loaders

LOADERS EN ROOT/src/main/core/loaders: fabric.js, forge.js, optifine.js. No hay LiteLoader. Tipos válidos: vanilla, fabric, quilt, forge, neoforge, optifine, legacyfabric, babric (src/main/core/instances.js:35); despacho en instances.js:427-444.

1) FABRIC / QUILT / LEGACY FABRIC / BABRIC (fabric.js)
- Instalar = un GET, sin Java ni instalador: <meta>/versions/loader/<mc>/<loader>/profile/json (fabric.js:76; metas 10-15). "latest": lista /versions/loader/<mc>, orden semver desc, toma recomendada/estable (46-72).
- Valida id e inheritsFrom y guarda el perfil tal cual en versions/<id>/<id>.json (fabric.js:81-83; minecraft.js:451-455; paths.js:26).
- Las librerías las baja después installVersion (minecraft.js:361-367). Lib sin "downloads" = {name,url,sha1,size}: ruta maven de name (util.js:142-146), URL = url+ruta más mirrors (minecraft.js:231-235).

2) FORGE / NEOFORGE (forge.js:218-324)
- Instala vanilla completo y su Java (222-226); baja el instalador a cache/installers/<kind>-<full>-installer.jar verificado con el .sha1 del maven (198-216; URLs 115-119); lee install_profile.json del zip (230-233).
- Formato viejo (profile.versionInfo, 236-243): extrae el universal jar a libraries/<maven(install.path)> y guarda versionInfo como JSON de versión.
- Formato moderno (246-323): lee version.json del zip; copia maven/** del zip a libraries/ (248-255); baja libs de profile+version, saltando las de artifact.url vacío porque las trae o genera el instalador (257-274, 266); arma data = SIDE, MINECRAFT_JAR, MINECRAFT_VERSION, ROOT, INSTALLER, LIBRARY_DIR + profile.data.client ([maven] a ruta, literal entre comillas, o archivo del zip extraído a temp; 282-303); por cada processor de lado client corre java -cp <jar+classpath> <Main-Class del MANIFEST> <args con {TOKEN} y [maven] resueltos> (277, 123-129, 308-318), omitiendo los que ya tienen outputs con sha1 correcto (160-170, 312); al final guarda version.json (322).
- versionId = id que trae el instalador (242, 323).

3) OPTIFINE (optifine.js)
- Scrapea optifine.net y baja el jar (28-97), corre java -cp of.jar optifine.Patcher <vanilla.jar> <of.jar> <salida> (99-108, 135-139) hacia libraries/optifine/OptiFine/..., extrae launchwrapper-of del jar (141-164).
- Escribe un JSON propio: id <mc>-OptiFine_<edición>, inheritsFrom mc, mainClass net.minecraft.launchwrapper.Launch, --tweakClass optifine.OptiFineTweaker (166-181). Sus libs no tienen url ni hash: solo existen en disco.
- En instancias Forge va como mod en mods/ (184-193; src/main/ipc.js:320): no afecta al lanzamiento.

LANZAMIENTO: NO HAY CÓDIGO POR LOADER. launch.js y minecraft.js no ramifican por tipo; todo sale del JSON fusionado.
- Cadena inheritsFrom (máx 8) solo desde disco: minecraft.js:186-205. mergeChain (117-170): mainClass, minecraftArguments, assetIndex, javaVersion, logging: gana el hijo; arguments.jvm y .game: raíz primero, hijo después (138-152); libs: hijo primero, dedupe por group:artifact:classifier SIN versión (100-104, 155-166), filtra rules y clientreq===false (159-160); Java por defecto jre-legacy 8 (168).
- Classpath: libs en ese orden y al final versions/<id>/<id>.jar si existe, si no el jar vanilla (launch.js:140-145). Ese jar del hijo es una copia del vanilla que crea installVersion (minecraft.js:379-388) y que quickVerify exige (402).
- Module path, -DignoreList, etc. de Forge/NeoForge se resuelven solo con placeholders: library_directory, classpath_separator, version_name, classpath, natives_directory (launch.js:160-188; sustitución rules.js:62-64, los desconocidos quedan literales).
- argv final: jvm del JSON; luego -Xms/-Xmx, GC, UTF-8, args del usuario, logging; mainClass; game (launch.js:190-218). Si el jvm no trae ${classpath} (JSON viejos) se anteponen legacyJvmArgs (106-122, 191). game = minecraftArguments partido por espacios + arguments.game (206-209).
- Nativos en natives/<versionId>/{java,jna,lwjgl,netty} (launch.js:134-136); los de formato viejo se extraen ahí (minecraft.js:413-433).

DISCO REAL (solo estructura)
- versions/: 26.2/{26.2.json, 26.2.jar} y fabric-loader-0.20.1-26.2/{.json, .jar}; el .jar del loader pesa igual que el vanilla.
- JSON Fabric: id, inheritsFrom, time, releaseTime, type, mainClass, arguments{game:[], jvm:[3]}, libraries[7] con claves name,url,md5,sha1,sha256,sha512,size (sin downloads ni rules). Un jvm arg contiene espacios (-DFabricMcEmu= ... ): debe ir como UN solo argv.
- JSON vanilla 26.2: 131 libs, todas con downloads.artifact, 77 con rules, ninguna con natives.
- libraries/: árbol maven puro, 75 .jar; incluye net/fabricmc/* y org/ow2/asm/*.
- venus-instance.json trae loader, loaderVersion, mcVersion, versionId, installed; .venus/prepared.json trae v, versionId, hash, verifiedAt, javaPath, javaComponent, javaArch.
- No hay instancias Forge, NeoForge, Quilt ni OptiFine en la PC de desarrollo: esos JSON no se pudieron contrastar.

RUST CON INSTANCIA YA INSTALADA
Condición (la de instances.js:473): installed===true, versionId no nulo y existe versions/<versionId>/<versionId>.json. Usar siempre versionId; nunca deducir el id.
1. Leer la cadena local y replicar mergeChain al detalle.
2. Verificar existencia/tamaño como quickVerify (minecraft.js:394-410); bajar lo que falte y tenga URL (libs, client.jar, assets, log config) y rehacer la copia versions/<id>/<id>.jar.
3. Armar argv con las mismas reglas y placeholders. Vale igual para vanilla, familia Fabric, Forge, NeoForge y OptiFine.
Límite: lo que no tiene URL no se puede reponer: libs con artifact.url vacío (la app también falla ahí, minecraft.js:362-364), libs optifine:*, y salidas de processors que ni figuran en libraries. Ahí: avisar y ofrecer "Reparar en modo Calidad".
Opcional: leer prepared.json para arranque rápido y javaPath (hash = sha1 de "<id>\n<raw>\n" por cada JSON de la cadena, minecraft.js:188-204; vigencia 7 días, instances.js:406-416).

RUST INSTALANDO DESDE CERO
- Familia Fabric: barato (GET + escribir JSON + actualizar versionId, loaderVersion, installed en venus-instance.json; instances.js:476-478, 521).
- Forge/NeoForge: lector ZIP, dos formatos de install_profile, extracción de maven/, descargas con mirrors, resolución de tokens, lectura de MANIFEST, spawn de Java por processor, validación sha1 de outputs, y Java ya instalado.
- OptiFine: scraping HTML + patcher Java.
Recomendación MVP: no instalar en Rust; si installed es false o falta el JSON, delegar a modo Calidad. Familia Fabric como fase 2.

## Riesgos
- **Forge/NeoForge/Quilt/OptiFine sin verificar en disco**: En la carpeta de datos de la PC de desarrollo solo hay vanilla 26.2 y una instancia Fabric. Lo que digo del contenido de los JSON de Forge/NeoForge (module path con -p, --add-modules, -DignoreList con ${version_name}.jar) sale del comentario de src/main/core/minecraft.js:379 y de los placeholders de src/main/core/launch.js:160-188, no de un JSON real. Antes de declarar soporte hay que probar el lanzador Rust contra una instancia Forge y una NeoForge instaladas por el modo Calidad.
- **Archivos generados por processors no son verificables**: Las salidas de los processors de Forge/NeoForge (jars srg/extra/slim del cliente, etc.) solo se validan durante la instalación (src/main/core/loaders/forge.js:160-170, 312) y no figuran en libraries, así que quickVerify (src/main/core/minecraft.js:394-410) no las ve. Si faltan, ni Electron ni Rust lo detectan antes de lanzar: el juego falla con un error poco claro. Rust no puede regenerarlas sin implementar el instalador.
- **Paridad exacta de mergeChain**: El orden de librerías (hijo primero), el dedupe por group:artifact:classifier ignorando versión (minecraft.js:100-104, 155-166), el filtro clientreq===false y el orden de args (raíz y luego hijo, 138-152) determinan el classpath. Una diferencia mínima en Rust produce clases duplicadas o versiones equivocadas de ASM/log4j y crashes solo en instancias con loader, no en vanilla.
- **Argumentos con espacios**: El perfil Fabric real trae un argumento JVM con espacios internos y al final. Debe pasarse como un único elemento de argv (como hace spawn en launch.js:273). Cualquier paso por shell, o volver a partir por espacios, rompe el arranque de Fabric. Solo los args del usuario se parten (splitArgs, launch.js:49-55) y minecraftArguments (launch.js:207).
- **Librerías locales sin URL**: Las libs optifine:* no tienen url ni downloads (src/main/core/loaders/optifine.js:130-164); libraryFiles les inventa URLs de mirrors (minecraft.js:231-235) que darán 404. Las libs de Forge con artifact.url vacío hacen fallar a installVersion si faltan (minecraft.js:362-364). Rust debe tratarlas como solo locales y derivar a modo Calidad en vez de reintentar descargas.
- **Versiones antiguas con loader (pre 1.13)**: Forge viejo y OptiFine viejo usan minecraftArguments, launchwrapper, legacyJvmArgs (launch.js:106-122, 191), nativos LWJGL 2 extraídos de jars (minecraft.js:413-433), libs con url base http reescrita a https (minecraft.js:234) y sin hash. Es bastante más superficie que el caso moderno; si el MVP no lo cubre hay que detectarlo y derivar a modo Calidad.
- **Dos procesos sobre la misma carpeta**: Si Rust escribe venus-instance.json, prepared.json o la copia versions/<id>/<id>.jar mientras Electron está abierto, puede pisar escrituras. Electron escribe JSON con archivo temporal (src/main/core/util.js:76-92) y usa un bloqueo que parece ser solo dentro de su proceso (instances.js:302, no revisé su implementación). Rust debería escribir de forma atómica y tocar lo mínimo, o impedir que ambos modos estén abiertos a la vez.
- **JSON vanilla no revalidado**: El camino completo de Electron compara el sha1 del JSON vanilla contra el manifest de Mojang y lo vuelve a bajar si cambió (minecraft.js:71-98). Si Rust usa solo lo que hay en disco, puede lanzar con un JSON vanilla viejo. Impacto bajo, pero es una diferencia de comportamiento entre los dos modos.

## Dudas abiertas
- ¿El MVP de Rust instala la familia Fabric de forma nativa (es un GET más escribir el JSON) o deriva siempre al modo Calidad cuando installed es false o falta el JSON de versión?
- Cuando falta un archivo sin URL (Forge/NeoForge/OptiFine), ¿Rust abre solo el modo Calidad en la pantalla de reparar, o muestra un aviso y deja que el usuario cambie de modo?
- ¿Rust puede escribir .venus/prepared.json (marcador de arranque rápido compartido) y los campos lastPlayed/playtime/launches de venus-instance.json, o debe ser solo lectura sobre los datos de la instancia?
- ¿El MVP cubre instancias con loader anteriores a 1.13 (launchwrapper, minecraftArguments, nativos LWJGL 2) o las deriva al modo Calidad?
- No hay instancias Forge ni NeoForge en la PC de desarrollo: ¿se puede crear una de cada una con el modo Calidad para validar el lanzamiento desde Rust?
- ¿Se permite tener los dos modos abiertos a la vez, o el cambio de modo cierra siempre el otro programa?
