//! Construcción de la línea de comandos de Java. Función pura sobre lo que ya está en disco: no crea carpetas, no
//! extrae nativos y no ejecuta nada (eso lo hacen `prepare` y `process`), así sirve igual para `--dry-run`.
//! Fuente: `buildCommand` y `legacyJvmArgs` de src/main/core/launch.js:106-220 y docs/contrato/lanzamiento.md §3,
//! msa-auth.md §8, loaders.md ("LANZAMIENTO").

use std::path::Path;

use crate::jvm;
use crate::model::{wipe, Error, ErrorCode, Features, LaunchPlan, LaunchRequest, Result, Variables, WindowSettings, LAUNCHER_NAME, VERSION_TYPE};
use crate::rules::{flatten_args, is_js_whitespace, substitute};
use crate::versions;

/// Ancho y alto de `${resolution_width}` / `${resolution_height}` cuando la ventana no los fija (launch.js:175-176).
const DEFAULT_RESOLUTION: (u32, u32) = (854, 480);

/// `${launcher_version}` cuando no se conoce la versión del launcher (launch.js:179).
const DEFAULT_LAUNCHER_VERSION: &str = "1.0.0";

/// Variables que llevan el token de la sesión: se ponen a cero cuando la línea de comandos ya está armada.
const TOKEN_VARIABLES: [&str; 2] = ["auth_access_token", "auth_session"];

/// Features con las que se evalúan las reglas de los argumentos (launch.js:150-157). El modo Rendimiento no usa
/// quick play: esas claves van en falso.
pub fn features(window: &WindowSettings) -> Features {
    [
        ("is_demo_user", false),
        ("has_custom_resolution", window.has_custom_resolution()),
        ("has_quick_plays_support", false),
        ("is_quick_play_singleplayer", false),
        ("is_quick_play_multiplayer", false),
        ("is_quick_play_realms", false),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// Classpath en orden (launch.js:140-145): las librerías de `req.resolved.libraries` con `classpath == true`, en
/// ese orden, y AL FINAL el jar (`versions::classpath_jar`). Rutas absolutas como texto.
///
/// Con `req.assume_prepared` (`--dry-run`) el jar de una versión con loader es su copia
/// `versions/<id>/<id>.jar` aunque todavía no exista: antes de armar la orden, una partida de verdad siempre la deja
/// hecha (`prepare::ensure_version`, igual que minecraft.js:379-388 en Electron).
pub fn classpath(req: &LaunchRequest<'_>) -> Result<Vec<String>> {
    let mut entries = req.resolved.libraries.iter().filter(|file| file.classpath).map(|file| path_text(&file.path)).collect::<Result<Vec<String>>>()?;
    let jar = if req.assume_prepared && req.resolved.is_child() { req.paths.version_jar(&req.resolved.id) } else { versions::classpath_jar(req.paths, req.resolved) };
    entries.push(path_text(&jar)?);
    Ok(entries)
}

/// Variables de sustitución (launch.js:160-188), con estas claves:
/// `auth_player_name`, `version_name` (= `resolved.id`), `game_directory` (carpeta de la instancia), `assets_root`,
/// `game_assets` (`versions::assets_game_dir`), `assets_index_name`, `auth_uuid`, `auth_access_token`
/// (`"0"` si está vacío), `auth_session` (`GameSession::auth_session`), `clientid`, `auth_xuid`, `user_type`,
/// `version_type` (`model::VERSION_TYPE`), `user_properties` (`{}`), `resolution_width` / `resolution_height`
/// (ancho/alto de la ventana, o 854 / 480 si son 0), `natives_directory` (`paths.natives(resolved.id)`),
/// `launcher_name` (`model::LAUNCHER_NAME`), `launcher_version`, `classpath` (unido con el separador del sistema),
/// `classpath_separator`, `library_directory`, `quickPlayPath` (`<instancia>/quickPlay/log.json`),
/// `quickPlaySingleplayer`, `quickPlayMultiplayer`, `quickPlayRealms` (vacías) y `path` (ruta del archivo de
/// logging, o vacía si la versión no tiene).
///
/// El resultado lleva el token de la sesión en `auth_access_token` y `auth_session`: no se imprime ni se registra.
pub fn variables(req: &LaunchRequest<'_>, classpath: &[String]) -> Result<Variables> {
    let resolved = req.resolved;
    let session = req.session;
    let game_dir = req.instance.dir.as_path();
    let separator = req.host.classpath_separator();
    let or_zero = |value: &str| if value.is_empty() { "0".to_string() } else { value.to_string() };
    let or_default = |value: u32, fallback: u32| (if value == 0 { fallback } else { value }).to_string();
    let launcher_version = if req.launcher_version.is_empty() { DEFAULT_LAUNCHER_VERSION } else { req.launcher_version };
    // Las rutas se convierten antes de copiar el token: si una falla, no queda ninguna copia suelta en memoria.
    let game_directory = path_text(game_dir)?;
    let assets_root = path_text(&req.paths.assets())?;
    let game_assets = path_text(&versions::assets_game_dir(req.paths, resolved, game_dir))?;
    let natives_directory = path_text(&req.paths.natives(&resolved.id))?;
    let library_directory = path_text(&req.paths.libraries())?;
    let quick_play_path = path_text(&game_dir.join("quickPlay").join("log.json"))?;
    let logging_path = match &resolved.logging {
        Some(logging) => path_text(&logging.path)?,
        None => String::new(),
    };

    let table = [
        ("auth_player_name", session.name.clone()),
        ("version_name", resolved.id.clone()),
        ("game_directory", game_directory),
        ("assets_root", assets_root),
        ("game_assets", game_assets),
        ("assets_index_name", resolved.assets_index_name().to_string()),
        ("auth_uuid", session.uuid.clone()),
        ("auth_access_token", or_zero(session.access_token.expose())),
        ("auth_session", session.auth_session()),
        ("clientid", or_zero(&session.client_id)),
        ("auth_xuid", or_zero(&session.xuid)),
        ("user_type", session.kind.user_type().to_string()),
        ("version_type", VERSION_TYPE.to_string()),
        ("user_properties", "{}".to_string()),
        ("resolution_width", or_default(req.window.width, DEFAULT_RESOLUTION.0)),
        ("resolution_height", or_default(req.window.height, DEFAULT_RESOLUTION.1)),
        ("natives_directory", natives_directory),
        ("launcher_name", LAUNCHER_NAME.to_string()),
        ("launcher_version", launcher_version.to_string()),
        ("classpath", classpath.join(separator)),
        ("classpath_separator", separator.to_string()),
        ("library_directory", library_directory),
        ("quickPlayPath", quick_play_path),
        ("quickPlaySingleplayer", String::new()),
        ("quickPlayMultiplayer", String::new()),
        ("quickPlayRealms", String::new()),
        ("path", logging_path),
    ];
    Ok(table.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
}

/// Argumentos JVM para los JSON viejos que no traen `${classpath}` (`legacyJvmArgs`, launch.js:106-122), sin
/// sustituir: en Windows `-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump`;
/// en macOS `-XstartOnFirstThread` solo si alguna librería es `org.lwjgl:lwjgl:3.*`, y `-Xdock:name=Minecraft`;
/// en ia32 `-Xss1M`; y siempre `-Djava.library.path=${natives_directory}`,
/// `-Dminecraft.launcher.brand=${launcher_name}`, `-Dminecraft.launcher.version=${launcher_version}`, `-cp`,
/// `${classpath}`.
pub fn legacy_jvm_args(req: &LaunchRequest<'_>) -> Result<Vec<String>> {
    let mut args: Vec<&str> = Vec::new();
    match req.host.os_name.as_str() {
        "windows" => args.push("-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump"),
        "osx" => {
            // Con LWJGL 2 (1.12.2 y anteriores) `-XstartOnFirstThread` cuelga la ventana del juego (platform.js:53-56).
            if req.resolved.libraries.iter().any(|file| file.name.starts_with("org.lwjgl:lwjgl:3.")) {
                args.push("-XstartOnFirstThread");
            }
            args.push("-Xdock:name=Minecraft");
        }
        _ => {}
    }
    if req.host.arch == "ia32" {
        args.push("-Xss1M");
    }
    args.extend([
        "-Djava.library.path=${natives_directory}",
        "-Dminecraft.launcher.brand=${launcher_name}",
        "-Dminecraft.launcher.version=${launcher_version}",
        "-cp",
        "${classpath}",
    ]);
    Ok(args.into_iter().map(str::to_string).collect())
}

/// Arma la línea de comandos como `buildCommand`:
/// 1. `features(req.window)`, [`classpath`] y [`variables`].
/// 2. JVM: `rules::flatten_args(resolved.jvm_arguments)`; si ningún argumento contiene `${classpath}` se ANTEPONE
///    [`legacy_jvm_args`]; después se sustituye cada uno con `rules::substitute`.
/// 3. Extra: `jvm::extra_args(req, &features)`; y, si la versión tiene logging y su archivo existe en disco (o
///    `req.assume_prepared`), `substitute(logging.argument)`.
/// 4. Juego: `minecraft_arguments` partido por espacios en blanco (descartando vacíos) ANTES de sustituir, más
///    `flatten_args(resolved.game_arguments)`; se sustituye cada uno. Si hay resolución propia y no está `--width`:
///    se agregan `--width <ancho> --height <alto>`. Si `fullscreen` y no está `--fullscreen`: se agrega.
/// 5. `args = [...jvm, ...extra, main_class, ...game]`; `cwd` = carpeta de la instancia; `java` = `req.java.path`;
///    `heap` = `jvm::final_heap(req.memory)`; `natives_dir` = `paths.natives(resolved.id)`;
///    `secrets` = el token de la sesión si `is_sensitive()`.
///
/// Cada elemento de `args` es un argumento completo: nunca se unen ni se vuelven a partir (el perfil de Fabric trae
/// un argumento JVM con espacios).
pub fn build_plan(req: &LaunchRequest<'_>) -> Result<LaunchPlan> {
    let features = features(&req.window);
    let classpath = classpath(req)?;
    let mut vars = variables(req, &classpath)?;
    let plan = jvm::extra_args(req, &features).and_then(|extra| assemble(req, &features, &vars, extra));
    for key in TOKEN_VARIABLES {
        if let Some(value) = vars.get_mut(key) {
            wipe(value);
        }
    }
    plan
}

/// Pasos 2 a 5 de [`build_plan`] con el bloque extra ya calculado (`-Xms`/`-Xmx`, recolector, UTF-8 y argumentos
/// del usuario, sin el de logging). El bloque extra no se sustituye, igual que en launch.js:197-203.
fn assemble(req: &LaunchRequest<'_>, features: &Features, vars: &Variables, extra: Vec<String>) -> Result<LaunchPlan> {
    let resolved = req.resolved;

    let mut jvm_args = flatten_args(&resolved.jvm_arguments, features, req.host);
    if !jvm_args.iter().any(|arg| arg.contains("${classpath}")) {
        let mut legacy = legacy_jvm_args(req)?;
        legacy.append(&mut jvm_args);
        jvm_args = legacy;
    }

    let mut args: Vec<String> = jvm_args.iter().map(|arg| substitute(arg, vars)).collect();
    args.extend(extra);
    // Con `assume_prepared` el archivo de logging se da por bajado: una partida de verdad lo repone antes o falla.
    if let Some(logging) = resolved.logging.as_ref().filter(|logging| req.assume_prepared || logging.path.exists()) {
        args.push(substitute(&logging.argument, vars));
    }
    args.push(resolved.main_class.clone());

    // Se parte ANTES de sustituir: una ruta con espacios (la carpeta de la instancia) queda en un solo argumento.
    let legacy_game = resolved.minecraft_arguments.as_deref().unwrap_or_default();
    let mut game: Vec<String> = legacy_game.split(is_js_whitespace).filter(|part| !part.is_empty()).map(|part| substitute(part, vars)).collect();
    game.extend(flatten_args(&resolved.game_arguments, features, req.host).iter().map(|arg| substitute(arg, vars)));
    let custom_resolution = features.get("has_custom_resolution").copied().unwrap_or(false);
    if custom_resolution && !game.iter().any(|arg| arg == "--width") {
        game.extend(["--width".to_string(), req.window.width.to_string(), "--height".to_string(), req.window.height.to_string()]);
    }
    if req.window.fullscreen && !game.iter().any(|arg| arg == "--fullscreen") {
        game.push("--fullscreen".to_string());
    }
    args.extend(game);

    let token = &req.session.access_token;
    Ok(LaunchPlan {
        java: req.java.path.clone(),
        java_major: req.java.major,
        args,
        cwd: req.instance.dir.clone(),
        heap: jvm::final_heap(req.memory),
        natives_dir: req.paths.natives(&resolved.id),
        secrets: if token.is_sensitive() { vec![token.clone()] } else { Vec::new() },
    })
}

/// Una ruta como elemento de `argv`. Los argumentos son texto (como en Electron), así que una ruta que no es
/// UTF-8 no se puede pasar sin alterarla: se rechaza en vez de lanzar el juego con una ruta rota.
fn path_text(path: &Path) -> Result<String> {
    match path.to_str() {
        Some(text) => Ok(text.to_string()),
        None => Err(Error::new(ErrorCode::InvalidData, "Una ruta de la carpeta de datos no es texto UTF-8 válido y no se puede pasar a Java").with_detail(path.to_string_lossy())),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::model::{AccountKind, Argument, AssetIndexRef, GameSession, Host, Instance, JavaRequirement, JavaRuntime, JavaSource, LibraryFile, LoggingConfig};
    use crate::model::{MemoryMb, ResolvedVersion, Rule, Secret, SystemInfo, REDACTED};
    use crate::paths::Paths;
    use crate::testutil::TempDir;

    /// Token inventado para las pruebas (no es de ninguna cuenta).
    const FAKE_TOKEN: &str = "token-de-prueba-0123456789";
    const FAKE_UUID: &str = "0123456789abcdef0123456789abcdef";

    /// Datos de una partida de prueba sobre una carpeta temporal; `request()` presta todo a un `LaunchRequest`.
    struct Fixture {
        _tmp: TempDir,
        paths: Paths,
        host: Host,
        instance: Instance,
        resolved: ResolvedVersion,
        session: GameSession,
        java: JavaRuntime,
        memory: MemoryMb,
        window: WindowSettings,
        launcher_version: String,
    }

    impl Fixture {
        /// Versión `fabric-loader-0.20.1-26.2` que hereda de `26.2`, con una carpeta de instancia con espacios.
        fn new() -> Self {
            let tmp = TempDir::new("launch");
            let paths = Paths::new(tmp.path().join("datos"));
            let instance = Instance { id: "mi-mundo".to_string(), dir: paths.instances().join("Mi mundo"), name: "Mi mundo".to_string(), ..Instance::default() };
            let libraries =
                vec![library(&paths, "net.fabricmc:fabric-loader:0.20.1", true), library(&paths, "org.lwjgl:lwjgl:3.4.1", true), library(&paths, "org.ow2.asm:asm:9.9", true)];
            let resolved = ResolvedVersion {
                id: "fabric-loader-0.20.1-26.2".to_string(),
                root_id: "26.2".to_string(),
                chain: vec!["fabric-loader-0.20.1-26.2".to_string(), "26.2".to_string()],
                version_type: Some("release".to_string()),
                main_class: "net.fabricmc.loader.impl.launch.knot.KnotClient".to_string(),
                minecraft_arguments: None,
                jvm_arguments: Vec::new(),
                game_arguments: Vec::new(),
                default_user_jvm: None,
                libraries,
                asset_index: Some(AssetIndexRef { id: "32".to_string(), url: String::new(), sha1: None, size: None }),
                assets: Some("32".to_string()),
                java: JavaRequirement { component: "java-runtime-epsilon".to_string(), major: 25 },
                logging: None,
                client_download: None,
                hash: String::new(),
                has_arm64_mac_natives: false,
            };
            Fixture {
                _tmp: tmp,
                paths,
                host: host("linux", "x64"),
                instance,
                resolved,
                session: GameSession {
                    kind: AccountKind::Msa,
                    account_id: "msa-prueba".to_string(),
                    name: "Jugadora".to_string(),
                    uuid: FAKE_UUID.to_string(),
                    access_token: Secret::new(FAKE_TOKEN),
                    client_id: "cliente-de-prueba".to_string(),
                    xuid: "2535400000000000".to_string(),
                    expires_at: None,
                },
                java: JavaRuntime { path: PathBuf::from("/opt/java/bin/java"), major: Some(25), version: None, source: JavaSource::Fallback, component: None },
                memory: MemoryMb { min: 1024, max: 4096 },
                window: WindowSettings::default(),
                launcher_version: "2.5.0".to_string(),
            }
        }

        fn request(&self) -> LaunchRequest<'_> {
            LaunchRequest {
                paths: &self.paths,
                host: &self.host,
                system: SystemInfo { total_bytes: 16 << 30, free_bytes: Some(8 << 30), cpus: 8 },
                instance: &self.instance,
                resolved: &self.resolved,
                session: &self.session,
                java: &self.java,
                memory: self.memory,
                jvm_preset: "none",
                user_jvm_args: "",
                window: self.window,
                launcher_version: &self.launcher_version,
                assume_prepared: false,
            }
        }

        /// Argumentos JVM de un JSON moderno: los de la raíz (26.2) y después el de Fabric, con espacios.
        fn with_modern_arguments(mut self) -> Self {
            self.resolved.jvm_arguments = vec![
                Argument::plain("-Djava.library.path=${natives_directory}"),
                Argument::plain("-Dminecraft.launcher.brand=${launcher_name}"),
                Argument::plain("-Dminecraft.launcher.version=${launcher_version}"),
                Argument::plain("-cp"),
                Argument::plain("${classpath}"),
                Argument::plain("-DFabricMcEmu= net.minecraft.client.main.Main "),
            ];
            self.resolved.game_arguments = vec![
                Argument::plain("--username"),
                Argument::plain("${auth_player_name}"),
                Argument::plain("--gameDir"),
                Argument::plain("${game_directory}"),
                Argument::plain("--accessToken"),
                Argument::plain("${auth_access_token}"),
                Argument::plain("--versionType"),
                Argument::plain("${version_type}"),
                Argument { rules: vec![feature_rule("is_demo_user")], values: vec!["--demo".to_string()] },
                Argument {
                    rules: vec![feature_rule("has_custom_resolution")],
                    values: vec!["--width".to_string(), "${resolution_width}".to_string(), "--height".to_string(), "${resolution_height}".to_string()],
                },
            ];
            self
        }

        /// JSON viejo (1.12.2 con Forge): `minecraftArguments` y ningún argumento JVM.
        fn with_legacy_arguments(mut self) -> Self {
            self.resolved.main_class = "net.minecraft.launchwrapper.Launch".to_string();
            self.resolved.minecraft_arguments =
                Some("--username ${auth_player_name}  --gameDir ${game_directory}\t--assetsDir ${assets_root} --session ${auth_session}\n--tweakClass net.minecraftforge.fml.common.launcher.FMLTweaker ".to_string());
            self
        }

        fn with_logging(mut self, create_file: bool) -> Self {
            let path = self.paths.log_config("client-1.21.2.xml");
            if create_file {
                touch(&path);
            }
            self.resolved.logging = Some(LoggingConfig {
                argument: "-Dlog4j.configurationFile=${path}".to_string(),
                id: "client-1.21.2.xml".to_string(),
                url: String::new(),
                sha1: None,
                size: None,
                path,
            });
            self
        }
    }

    fn host(os_name: &str, arch: &str) -> Host {
        Host { os_name: os_name.to_string(), arch: arch.to_string(), os_version: "6.18.2".to_string() }
    }

    /// Librería con solo el nombre del archivo como ruta relativa (alcanza para el classpath).
    fn library(paths: &Paths, name: &str, classpath: bool) -> LibraryFile {
        let rel = format!("{}.jar", name.replace(':', "-"));
        LibraryFile { name: name.to_string(), path: paths.library(&rel), rel, urls: Vec::new(), sha1: None, size: None, classpath, natives: !classpath, exclude: Vec::new(), optional: false }
    }

    fn feature_rule(name: &str) -> Rule {
        Rule { allow: true, os: None, features: vec![(name.to_string(), true)] }
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().expect("la ruta de prueba tiene carpeta")).expect("crear la carpeta de prueba");
        fs::write(path, b"x").expect("crear el archivo de prueba");
    }

    fn text(path: PathBuf) -> String {
        path.to_str().expect("las rutas de prueba son UTF-8").to_string()
    }

    /// `assemble` con las features, el classpath y las variables que calcularía `build_plan`.
    fn assemble_with(fixture: &Fixture, extra: &[&str]) -> LaunchPlan {
        let req = fixture.request();
        let features = features(&req.window);
        let classpath = classpath(&req).expect("classpath");
        let vars = variables(&req, &classpath).expect("variables");
        assemble(&req, &features, &vars, extra.iter().map(|arg| arg.to_string()).collect()).expect("assemble")
    }

    #[test]
    fn features_follow_the_window() {
        let none = features(&WindowSettings::default());
        assert_eq!(none.len(), 6);
        assert!(none.values().all(|v| !v));
        let custom = features(&WindowSettings { width: 1280, height: 720, fullscreen: false });
        assert_eq!(custom.get("has_custom_resolution"), Some(&true));
        let half = features(&WindowSettings { width: 1280, height: 0, fullscreen: true });
        assert_eq!(half.get("has_custom_resolution"), Some(&false));
    }

    #[test]
    fn classpath_keeps_library_order_and_puts_the_jar_last() {
        let mut fixture = Fixture::new();
        fixture.resolved.libraries.insert(1, library(&fixture.paths, "org.lwjgl.lwjgl:lwjgl-platform:2.9.4:natives-linux", false));
        let libraries: Vec<String> =
            ["net.fabricmc-fabric-loader-0.20.1.jar", "org.lwjgl-lwjgl-3.4.1.jar", "org.ow2.asm-asm-9.9.jar"].iter().map(|rel| text(fixture.paths.library(rel))).collect();

        // Sin la copia con el nombre del loader se usa el jar de la raíz (launch.js:144-145).
        let entries = classpath(&fixture.request()).unwrap();
        assert_eq!(entries[..3], libraries[..], "solo las librerías de classpath, en el orden de la versión");
        assert_eq!(entries[3], text(fixture.paths.version_jar("26.2")));
        assert_eq!(entries.len(), 4);

        // `--dry-run`: la partida de verdad deja hecha esa copia antes de armar la orden, así que se da por presente.
        let dry_run = LaunchRequest { assume_prepared: true, ..fixture.request() };
        assert_eq!(classpath(&dry_run).unwrap()[3], text(fixture.paths.version_jar("fabric-loader-0.20.1-26.2")));
        let mut vanilla = Fixture::new();
        vanilla.resolved.id = "26.2".to_string();
        assert_eq!(classpath(&LaunchRequest { assume_prepared: true, ..vanilla.request() }).unwrap()[3], text(vanilla.paths.version_jar("26.2")), "una versión sin loader no tiene copia");

        touch(&fixture.paths.version_jar("fabric-loader-0.20.1-26.2"));
        let entries = classpath(&fixture.request()).unwrap();
        assert_eq!(entries[..3], libraries[..]);
        assert_eq!(entries[3], text(fixture.paths.version_jar("fabric-loader-0.20.1-26.2")));
    }

    #[cfg(unix)]
    #[test]
    fn classpath_rejects_paths_that_are_not_utf8() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let mut fixture = Fixture::new();
        fixture.resolved.libraries[0].path = PathBuf::from(OsString::from_vec(b"/datos/libraries/\xff.jar".to_vec()));
        let error = classpath(&fixture.request()).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidData);
    }

    #[test]
    fn variables_for_a_microsoft_account() {
        let mut fixture = Fixture::new().with_logging(false);
        fixture.window = WindowSettings { width: 1280, height: 720, fullscreen: false };
        let req = fixture.request();
        let classpath = vec!["/a/uno.jar".to_string(), "/b/dos.jar".to_string()];
        let vars = variables(&req, &classpath).unwrap();
        let game_dir = fixture.instance.dir.clone();

        let expected: Vec<(&str, String)> = vec![
            ("auth_player_name", "Jugadora".to_string()),
            ("version_name", "fabric-loader-0.20.1-26.2".to_string()),
            ("game_directory", text(game_dir.clone())),
            ("assets_root", text(fixture.paths.assets())),
            ("game_assets", text(fixture.paths.assets())),
            ("assets_index_name", "32".to_string()),
            ("auth_uuid", FAKE_UUID.to_string()),
            ("auth_access_token", FAKE_TOKEN.to_string()),
            ("auth_session", format!("token:{FAKE_TOKEN}:{FAKE_UUID}")),
            ("clientid", "cliente-de-prueba".to_string()),
            ("auth_xuid", "2535400000000000".to_string()),
            ("user_type", "msa".to_string()),
            ("version_type", "Venus Launcher".to_string()),
            ("user_properties", "{}".to_string()),
            ("resolution_width", "1280".to_string()),
            ("resolution_height", "720".to_string()),
            ("natives_directory", text(fixture.paths.natives("fabric-loader-0.20.1-26.2"))),
            ("launcher_name", "venus-launcher".to_string()),
            ("launcher_version", "2.5.0".to_string()),
            ("classpath", "/a/uno.jar:/b/dos.jar".to_string()),
            ("classpath_separator", ":".to_string()),
            ("library_directory", text(fixture.paths.libraries())),
            ("quickPlayPath", text(game_dir.join("quickPlay").join("log.json"))),
            ("quickPlaySingleplayer", String::new()),
            ("quickPlayMultiplayer", String::new()),
            ("quickPlayRealms", String::new()),
            ("path", text(fixture.paths.log_config("client-1.21.2.xml"))),
        ];
        assert_eq!(vars.len(), expected.len(), "ni una variable de más ni de menos");
        for (key, value) in expected {
            assert_eq!(vars.get(key), Some(&value), "variable {key}");
        }
    }

    #[test]
    fn variables_defaults_for_an_offline_account() {
        let mut fixture = Fixture::new();
        fixture.session = GameSession::offline("offline-prueba", "Invitado", FAKE_UUID, None);
        fixture.session.xuid = String::new();
        fixture.session.client_id = String::new();
        fixture.session.access_token = Secret::new("");
        fixture.window = WindowSettings { width: 1600, height: 0, fullscreen: false };
        fixture.launcher_version = String::new();
        fixture.host = host("windows", "x64");
        let vars = variables(&fixture.request(), &["C:\\a.jar".to_string(), "C:\\b.jar".to_string()]).unwrap();

        assert_eq!(vars["auth_access_token"], "0");
        assert_eq!(vars["auth_session"], "-");
        assert_eq!(vars["clientid"], "0");
        assert_eq!(vars["auth_xuid"], "0");
        assert_eq!(vars["user_type"], "legacy");
        assert_eq!(vars["resolution_width"], "1600", "cada medida cae a su valor por defecto por separado");
        assert_eq!(vars["resolution_height"], "480");
        assert_eq!(vars["launcher_version"], "1.0.0");
        assert_eq!(vars["classpath"], "C:\\a.jar;C:\\b.jar");
        assert_eq!(vars["classpath_separator"], ";");
        assert_eq!(vars["path"], "", "sin logging la variable existe y queda vacía");
    }

    #[test]
    fn variables_follow_the_asset_index_kind() {
        let mut fixture = Fixture::new();
        fixture.resolved.asset_index = Some(AssetIndexRef { id: "pre-1.6".to_string(), url: String::new(), sha1: None, size: None });
        let vars = variables(&fixture.request(), &[]).unwrap();
        assert_eq!(vars["game_assets"], text(fixture.instance.dir.join("resources")));
        assert_eq!(vars["assets_index_name"], "pre-1.6");

        fixture.resolved.asset_index = None;
        fixture.resolved.assets = Some("legacy".to_string());
        let vars = variables(&fixture.request(), &[]).unwrap();
        assert_eq!(vars["game_assets"], text(fixture.paths.assets().join("virtual").join("legacy")));
        assert_eq!(vars["assets_index_name"], "legacy");

        fixture.resolved.assets = None;
        let vars = variables(&fixture.request(), &[]).unwrap();
        assert_eq!(vars["game_assets"], text(fixture.paths.assets()));
        assert_eq!(vars["assets_index_name"], "legacy", "sin índice ni `assets` el nombre es `legacy`");
        assert_eq!(vars["classpath"], "");
    }

    #[test]
    fn legacy_jvm_args_per_system() {
        const COMMON: [&str; 5] =
            ["-Djava.library.path=${natives_directory}", "-Dminecraft.launcher.brand=${launcher_name}", "-Dminecraft.launcher.version=${launcher_version}", "-cp", "${classpath}"];
        let with_common = |first: &[&str]| first.iter().chain(COMMON.iter()).map(|arg| arg.to_string()).collect::<Vec<String>>();
        let mut fixture = Fixture::new();

        assert_eq!(legacy_jvm_args(&fixture.request()).unwrap(), with_common(&[]));

        fixture.host = host("windows", "ia32");
        assert_eq!(
            legacy_jvm_args(&fixture.request()).unwrap(),
            with_common(&["-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump", "-Xss1M"])
        );

        fixture.host = host("osx", "arm64");
        assert_eq!(legacy_jvm_args(&fixture.request()).unwrap(), with_common(&["-XstartOnFirstThread", "-Xdock:name=Minecraft"]));

        // LWJGL 2: otro grupo maven y otra versión mayor; sin `-XstartOnFirstThread`.
        fixture.resolved.libraries =
            vec![library(&fixture.paths, "org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209", true), library(&fixture.paths, "org.lwjgl:lwjgl-glfw:3.4.1", true)];
        assert_eq!(legacy_jvm_args(&fixture.request()).unwrap(), with_common(&["-Xdock:name=Minecraft"]));
    }

    #[test]
    fn modern_version_keeps_every_argument_whole() {
        let fixture = Fixture::new().with_modern_arguments();
        let plan = assemble_with(&fixture, &["-Xms1024M", "-Xmx4096M", "-Dusuario=${version_name}"]);
        let req = fixture.request();
        let expected_classpath = classpath(&req).unwrap().join(":");
        let game_dir = text(fixture.instance.dir.clone());

        let expected: Vec<String> = [
            format!("-Djava.library.path={}", text(fixture.paths.natives("fabric-loader-0.20.1-26.2"))),
            "-Dminecraft.launcher.brand=venus-launcher".to_string(),
            "-Dminecraft.launcher.version=2.5.0".to_string(),
            "-cp".to_string(),
            expected_classpath,
            "-DFabricMcEmu= net.minecraft.client.main.Main ".to_string(),
            "-Xms1024M".to_string(),
            "-Xmx4096M".to_string(),
            "-Dusuario=${version_name}".to_string(),
            "net.fabricmc.loader.impl.launch.knot.KnotClient".to_string(),
            "--username".to_string(),
            "Jugadora".to_string(),
            "--gameDir".to_string(),
            game_dir.clone(),
            "--accessToken".to_string(),
            FAKE_TOKEN.to_string(),
            "--versionType".to_string(),
            "Venus Launcher".to_string(),
        ]
        .into_iter()
        .collect();
        assert_eq!(plan.args, expected, "jvm del JSON, bloque extra sin sustituir, clase principal y juego");
        assert!(game_dir.contains(' '), "la carpeta de la instancia de prueba tiene espacios");

        assert_eq!(plan.java, PathBuf::from("/opt/java/bin/java"));
        assert_eq!(plan.java_major, Some(25));
        assert_eq!(plan.cwd, fixture.instance.dir);
        assert_eq!(plan.heap, MemoryMb { min: 1024, max: 4096 });
        assert_eq!(plan.natives_dir, fixture.paths.natives("fabric-loader-0.20.1-26.2"));
    }

    #[test]
    fn legacy_version_prepends_jvm_args_and_splits_before_substituting() {
        let fixture = Fixture::new().with_legacy_arguments();
        let plan = assemble_with(&fixture, &["-Xmx2048M"]);
        let req = fixture.request();
        let game_dir = text(fixture.instance.dir.clone());

        let expected: Vec<String> = [
            format!("-Djava.library.path={}", text(fixture.paths.natives("fabric-loader-0.20.1-26.2"))),
            "-Dminecraft.launcher.brand=venus-launcher".to_string(),
            "-Dminecraft.launcher.version=2.5.0".to_string(),
            "-cp".to_string(),
            classpath(&req).unwrap().join(":"),
            "-Xmx2048M".to_string(),
            "net.minecraft.launchwrapper.Launch".to_string(),
            "--username".to_string(),
            "Jugadora".to_string(),
            "--gameDir".to_string(),
            game_dir,
            "--assetsDir".to_string(),
            text(fixture.paths.assets()),
            "--session".to_string(),
            format!("token:{FAKE_TOKEN}:{FAKE_UUID}"),
            "--tweakClass".to_string(),
            "net.minecraftforge.fml.common.launcher.FMLTweaker".to_string(),
        ]
        .into_iter()
        .collect();
        assert_eq!(plan.args, expected);
    }

    #[test]
    fn legacy_args_go_before_jvm_args_without_classpath() {
        let mut fixture = Fixture::new();
        fixture.resolved.jvm_arguments = vec![Argument::plain("-Dforge.propio=${library_directory}"), Argument::plain("-Ddesconocida=${no_existe}")];
        let plan = assemble_with(&fixture, &[]);
        assert_eq!(plan.args[3], "-cp");
        assert_eq!(plan.args[5], format!("-Dforge.propio={}", text(fixture.paths.libraries())));
        assert_eq!(plan.args[6], "-Ddesconocida=${no_existe}", "una variable desconocida queda literal");
        assert_eq!(plan.args[7], "net.fabricmc.loader.impl.launch.knot.KnotClient");
        assert_eq!(plan.args.len(), 8);
    }

    #[test]
    fn minecraft_arguments_and_game_arguments_are_concatenated() {
        let mut fixture = Fixture::new();
        fixture.resolved.minecraft_arguments = Some("--username\u{00A0}${auth_player_name}\u{FEFF}--version\u{0085}${version_name}".to_string());
        fixture.resolved.game_arguments = vec![Argument::plain("--tweakClass"), Argument::plain("optifine.OptiFineTweaker")];
        let plan = assemble_with(&fixture, &[]);
        let main = plan.args.iter().position(|arg| arg == "net.fabricmc.loader.impl.launch.knot.KnotClient").unwrap();
        // U+00A0 y U+FEFF separan como en `\s` de JavaScript; U+0085 no.
        assert_eq!(plan.args[main + 1..], ["--username", "Jugadora", "--version\u{0085}fabric-loader-0.20.1-26.2", "--tweakClass", "optifine.OptiFineTweaker"]);
    }

    #[test]
    fn logging_argument_only_when_the_file_exists() {
        let missing = Fixture::new().with_modern_arguments().with_logging(false);
        let plan = assemble_with(&missing, &["-Xmx4096M"]);
        assert!(!plan.args.iter().any(|arg| arg.starts_with("-Dlog4j")), "sin el archivo no se agrega el argumento");
        // `--dry-run`: el archivo se da por bajado (una partida de verdad lo repone antes de armar la orden).
        let dry_run = LaunchRequest { assume_prepared: true, ..missing.request() };
        let plan = build_plan(&dry_run).unwrap();
        assert!(plan.args.iter().any(|arg| arg.starts_with("-Dlog4j.configurationFile=")));

        let present = Fixture::new().with_modern_arguments().with_logging(true);
        let plan = assemble_with(&present, &["-Xmx4096M", "-Dultimo.del.usuario=1"]);
        let logging = format!("-Dlog4j.configurationFile={}", text(present.paths.log_config("client-1.21.2.xml")));
        let position = plan.args.iter().position(|arg| *arg == logging).expect("el argumento de logging");
        assert_eq!(plan.args[position - 1], "-Dultimo.del.usuario=1", "va al final del bloque extra");
        assert_eq!(plan.args[position + 1], "net.fabricmc.loader.impl.launch.knot.KnotClient");
    }

    #[test]
    fn resolution_and_fullscreen_are_added_once() {
        // JSON moderno: la regla `has_custom_resolution` ya trae `--width`; no se repite.
        let mut modern = Fixture::new().with_modern_arguments();
        modern.window = WindowSettings { width: 1280, height: 720, fullscreen: true };
        let plan = assemble_with(&modern, &[]);
        assert_eq!(plan.args[plan.args.len() - 5..], ["--width", "1280", "--height", "720", "--fullscreen"]);
        assert_eq!(plan.args.iter().filter(|arg| *arg == "--width").count(), 1);
        assert!(!plan.args.iter().any(|arg| arg == "--demo"));

        // JSON viejo: no trae la regla, se agregan a mano.
        let mut legacy = Fixture::new().with_legacy_arguments();
        legacy.window = WindowSettings { width: 1920, height: 1080, fullscreen: false };
        let plan = assemble_with(&legacy, &[]);
        assert_eq!(plan.args[plan.args.len() - 4..], ["--width", "1920", "--height", "1080"]);

        // Solo una medida: no hay resolución propia. `--fullscreen` que ya viene en el JSON no se repite.
        legacy.window = WindowSettings { width: 1920, height: 0, fullscreen: true };
        legacy.resolved.game_arguments = vec![Argument::plain("--fullscreen")];
        let plan = assemble_with(&legacy, &[]);
        assert!(!plan.args.iter().any(|arg| arg == "--width" || arg == "--height"));
        assert_eq!(plan.args.iter().filter(|arg| *arg == "--fullscreen").count(), 1);
    }

    #[test]
    fn token_is_listed_as_secret_and_redacted() {
        let fixture = Fixture::new().with_legacy_arguments();
        let plan = assemble_with(&fixture, &[]);
        assert_eq!(plan.secrets, vec![Secret::new(FAKE_TOKEN)]);
        assert!(plan.args.iter().any(|arg| arg.contains(FAKE_TOKEN)), "el argv real lleva el token");
        let shown = plan.redacted_args();
        assert!(!shown.iter().any(|arg| arg.contains(FAKE_TOKEN)));
        assert!(shown.contains(&format!("token:{REDACTED}:{FAKE_UUID}")));
        assert!(!format!("{plan:?}").contains(FAKE_TOKEN));

        let mut offline = Fixture::new().with_modern_arguments();
        offline.session = GameSession::offline("offline-prueba", "Invitado", FAKE_UUID, None);
        let plan = assemble_with(&offline, &[]);
        assert!(plan.secrets.is_empty(), "el token de relleno no es un secreto");
        let token = plan.args.iter().position(|arg| arg == "--accessToken").unwrap();
        assert_eq!(plan.args[token + 1], "0");
    }

    #[test]
    fn build_plan_wraps_the_extra_block_between_jvm_and_main_class() {
        let mut fixture = Fixture::new().with_modern_arguments().with_logging(true);
        fixture.memory = MemoryMb { min: 512, max: 2048 };
        let mut req = fixture.request();
        req.user_jvm_args = "-Dusuario=1 \"-Dcon espacios=a b\"";
        let plan = build_plan(&req).unwrap();

        let expected_extra = [
            "-Xms512M",
            "-Xmx2048M",
            "-Dfile.encoding=UTF-8",
            "-Dsun.stdout.encoding=UTF-8",
            "-Dsun.stderr.encoding=UTF-8",
            "-Dstdout.encoding=UTF-8",
            "-Dstderr.encoding=UTF-8",
            "-Dusuario=1",
            "-Dcon espacios=a b",
        ];
        assert_eq!(plan.args[5], "-DFabricMcEmu= net.minecraft.client.main.Main ");
        assert_eq!(plan.args[6..15], expected_extra, "preset `none`: memoria, UTF-8 y argumentos del usuario");
        assert_eq!(plan.args[15], format!("-Dlog4j.configurationFile={}", text(fixture.paths.log_config("client-1.21.2.xml"))));
        assert_eq!(plan.args[16], "net.fabricmc.loader.impl.launch.knot.KnotClient");
        assert_eq!(plan.args[17], "--username");
        assert_eq!(plan.heap, MemoryMb { min: 512, max: 2048 });
        assert_eq!(plan.secrets, vec![Secret::new(FAKE_TOKEN)]);
        assert_eq!(plan.cwd, fixture.instance.dir);
    }
}
