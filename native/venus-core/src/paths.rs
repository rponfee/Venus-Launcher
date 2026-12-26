//! Carpeta de datos compartida con el launcher de Electron y rutas dentro de ella.
//! Fuente: `resolveDataDir` de src/main/main.js:37-48 y src/main/core/paths.js.

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::model::{Error, Result};

/// Nombre de la carpeta `userData` de Electron (`productName` de package.json).
pub const PRODUCT_NAME: &str = "Venus Launcher";

/// Las 10 carpetas que `paths.setRoot` crea al iniciar (paths.js:11).
pub const DATA_DIRS: [&str; 10] = ["versions", "libraries", "assets", "runtime", "instances", "servers", "cache", "data", "natives", "logs"];

/// Nombre del archivo de metadatos de una instancia (instances.js:29).
pub const INSTANCE_META: &str = "venus-instance.json";

/// Entorno del que depende la raíz de datos; las pruebas lo reemplazan para no tocar el del proceso.
struct RootEnv<'a> {
    var: &'a dyn Fn(&str) -> Option<String>,
    exe: Option<PathBuf>,
    cwd: PathBuf,
}

impl RootEnv<'_> {
    /// Variable presente y no vacía (lo mismo que un valor truthy de `process.env`).
    fn get(&self, name: &str) -> Option<String> {
        (self.var)(name).filter(|v| !v.is_empty())
    }
}

fn process_var(name: &str) -> Option<String> {
    env::var(name).ok()
}

fn process_env(var: &dyn Fn(&str) -> Option<String>) -> RootEnv<'_> {
    RootEnv { var, exe: env::current_exe().ok(), cwd: env::current_dir().unwrap_or_else(|_| PathBuf::from(".")) }
}

/// `app.getPath('appData')` de Electron en cada sistema.
pub fn app_data_dir() -> PathBuf {
    app_data_with(&process_env(&process_var))
}

/// `app.getPath('userData')`: `<appData>/Venus Launcher`. Ahí viven `venus-location.json` y `SingletonLock`.
pub fn user_data_dir() -> PathBuf {
    app_data_dir().join(PRODUCT_NAME)
}

fn app_data_with(env: &RootEnv<'_>) -> PathBuf {
    if cfg!(target_os = "windows") {
        if let Some(dir) = env.get("APPDATA") {
            return PathBuf::from(dir);
        }
    }
    let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).unwrap_or_else(|| ".".into());
    if cfg!(target_os = "macos") {
        return Path::new(&home).join("Library").join("Application Support");
    }
    match env.get("XDG_CONFIG_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(&home).join(".config"),
    }
}

/// Raíz de datos sin argumentos de línea de comandos. Ver [`resolve_data_root`].
pub fn data_root() -> PathBuf {
    resolve_data_root(None)
}

/// Raíz de datos, con el mismo orden que `resolveDataDir` de main.js:
/// 1. `VENUS_DATA_DIR`; 2. `PORTABLE_EXECUTABLE_DIR/VenusData`; 3. `dataDir` de `<userData>/venus-location.json`;
/// 4. `<appData>/.venuslauncher`.
///
/// Dos agregados propios del modo Rendimiento (docs/protocolo-modos.md, sección 5):
/// - `explicit` (`--data-dir=<ruta>`) gana sobre todo: es la raíz que Electron ya resolvió;
/// - entre los pasos 2 y 3: si este ejecutable está en `<X>/bin/` y existe `<X>/data`, la raíz es `X`
///   (la copia estable que Electron deja dentro de la carpeta de datos cuando corre como AppImage o portable).
///
/// El resultado es absoluto (como `path.resolve`), sin tocar el disco.
pub fn resolve_data_root(explicit: Option<&Path>) -> PathBuf {
    resolve_with(explicit, &process_env(&process_var))
}

fn resolve_with(explicit: Option<&Path>, env: &RootEnv<'_>) -> PathBuf {
    let chosen = explicit
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| env.get("VENUS_DATA_DIR").map(PathBuf::from))
        .or_else(|| env.get("PORTABLE_EXECUTABLE_DIR").map(|dir| Path::new(&dir).join("VenusData")))
        .or_else(|| root_from_exe(env.exe.as_deref()))
        .or_else(|| location_file_root(&app_data_with(env).join(PRODUCT_NAME).join("venus-location.json")))
        .unwrap_or_else(|| app_data_with(env).join(".venuslauncher"));
    lexical_absolute(&chosen, &env.cwd)
}

/// `<X>/bin/<ejecutable>` con `<X>/data` presente → `X`.
fn root_from_exe(exe: Option<&Path>) -> Option<PathBuf> {
    let bin = exe?.parent()?;
    if bin.file_name()? != "bin" {
        return None;
    }
    let root = bin.parent()?;
    root.join("data").is_dir().then(|| root.to_path_buf())
}

/// `dataDir` de venus-location.json. Falta el archivo, JSON roto o valor vacío → se ignora (main.js:41-46).
fn location_file_root(file: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(file).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    json.get("dataDir").and_then(Value::as_str).filter(|d| !d.is_empty()).map(PathBuf::from)
}

/// `path.resolve`: absoluta respecto de `cwd` y sin `.` ni `..`, sin consultar el disco.
fn lexical_absolute(path: &Path, cwd: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Segmentos de una ruta relativa a `libraries/`. En Windows la barra invertida también separa: si quedara dentro
/// de un segmento, `\Windows\x.jar` o `\\servidor\recurso\x.jar` serían un componente con raíz y `PathBuf::join`
/// reemplazaría la carpeta de librerías por esa ruta.
fn library_segments(rel: &str, windows: bool) -> impl Iterator<Item = &str> {
    rel.split(move |c| c == '/' || (windows && c == '\\')).filter(|segment| !segment.is_empty())
}

/// Un id de instancia es un solo segmento de ruta seguro (`validSegment`, instances.js:80-90).
pub fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 255
        && s != "."
        && s != ".."
        && s.trim() == s
        && !s.chars().any(|c| matches!(c, '\\' | '/' | '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 0x20)
}

/// Un id de versión es un solo segmento: `/^[\w .+-]{1,100}$/` sin espacios en los bordes (minecraft.js:28-30).
pub fn valid_version_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | '.' | '+' | '-'))
        && id.trim() == id
        && id != "."
        && id != ".."
}

/// Rutas dentro de la raíz de datos (equivalente a src/main/core/paths.js).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    root: PathBuf,
}

impl Paths {
    /// Usa `root` tal cual; para pruebas y para una raíz ya resuelta.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Paths { root: root.into() }
    }

    /// Resuelve la raíz con [`resolve_data_root`].
    pub fn discover(explicit: Option<&Path>) -> Self {
        Paths::new(resolve_data_root(explicit))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Crea las 10 carpetas (paths.js:9-13). Solo se llama cuando el modo Rendimiento va a escribir.
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in DATA_DIRS {
            let path = self.root.join(dir);
            fs::create_dir_all(&path).map_err(|e| Error::io(format!("crear {}", path.display()), &e))?;
        }
        Ok(())
    }

    pub fn versions(&self) -> PathBuf {
        self.root.join("versions")
    }

    pub fn version_dir(&self, id: &str) -> PathBuf {
        self.versions().join(id)
    }

    /// `versions/<id>/<id>.json`.
    pub fn version_json(&self, id: &str) -> PathBuf {
        self.version_dir(id).join(format!("{id}.json"))
    }

    /// `versions/<id>/<id>.jar`.
    pub fn version_jar(&self, id: &str) -> PathBuf {
        self.version_dir(id).join(format!("{id}.jar"))
    }

    pub fn libraries(&self) -> PathBuf {
        self.root.join("libraries")
    }

    /// `libraries/<rel>`; `rel` usa `/` como separador (en Windows también vale `\`, como en `path.join` de Node).
    /// El resultado queda siempre dentro de `libraries/` si ningún segmento es `..` ni nombra una unidad de disco
    /// (lo comprueba `versions`).
    pub fn library(&self, rel: &str) -> PathBuf {
        library_segments(rel, cfg!(windows)).fold(self.libraries(), |path, part| path.join(part))
    }

    pub fn assets(&self) -> PathBuf {
        self.root.join("assets")
    }

    /// `assets/indexes/<id>.json`.
    pub fn asset_index(&self, id: &str) -> PathBuf {
        self.assets().join("indexes").join(format!("{id}.json"))
    }

    /// `assets/objects/<2 hex>/<hash>`.
    pub fn asset_object(&self, hash: &str) -> PathBuf {
        self.assets().join("objects").join(hash.get(..2).unwrap_or(hash)).join(hash)
    }

    /// `assets/log_configs/<id>`.
    pub fn log_config(&self, id: &str) -> PathBuf {
        self.assets().join("log_configs").join(id)
    }

    pub fn runtime(&self) -> PathBuf {
        self.root.join("runtime")
    }

    pub fn instances(&self) -> PathBuf {
        self.root.join("instances")
    }

    /// Carpeta de una instancia (es su `gameDir`).
    pub fn instance(&self, id: &str) -> PathBuf {
        self.instances().join(id)
    }

    /// `instances/<id>/venus-instance.json`.
    pub fn instance_meta(&self, id: &str) -> PathBuf {
        self.instance(id).join(INSTANCE_META)
    }

    /// `instances/<id>/.venus/prepared.json` (marcador de arranque rápido de Electron; solo lectura).
    pub fn prepared_marker(&self, id: &str) -> PathBuf {
        self.instance(id).join(".venus").join("prepared.json")
    }

    pub fn servers(&self) -> PathBuf {
        self.root.join("servers")
    }

    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// `data/<name>` (settings.json, accounts.json, stats.json, launchmode.json...).
    pub fn data(&self, name: &str) -> PathBuf {
        self.root.join("data").join(name)
    }

    /// `natives/<id>`: nativos de una versión (launch.js:134).
    pub fn natives(&self, id: &str) -> PathBuf {
        self.root.join("natives").join(id)
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// `bin/`: copia estable de los ejecutables del modo Rendimiento (protocolo, sección 5).
    pub fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }
}

// Las rutas de ejemplo son de Unix; en Windows estas pruebas no aplican tal cual.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::collections::HashMap;

    fn env_from<'a>(vars: &'a HashMap<&'static str, String>) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| vars.get(name).cloned()
    }

    fn resolve(explicit: Option<&Path>, vars: &HashMap<&'static str, String>, exe: Option<PathBuf>) -> PathBuf {
        let var = env_from(vars);
        resolve_with(explicit, &RootEnv { var: &var, exe, cwd: PathBuf::from("/trabajo") })
    }

    fn home_vars(home: &Path) -> HashMap<&'static str, String> {
        HashMap::from([("HOME", home.to_string_lossy().into_owned())])
    }

    #[test]
    fn env_variable_wins_over_everything_but_the_argument() {
        let tmp = TempDir::new("paths-env");
        let mut vars = home_vars(tmp.path());
        vars.insert("VENUS_DATA_DIR", "/datos/venus".into());
        vars.insert("PORTABLE_EXECUTABLE_DIR", "/portable".into());
        assert_eq!(resolve(None, &vars, None), PathBuf::from("/datos/venus"));
        assert_eq!(resolve(Some(Path::new("/explicita")), &vars, None), PathBuf::from("/explicita"));
    }

    #[test]
    fn portable_dir_gets_venus_data_suffix() {
        let tmp = TempDir::new("paths-portable");
        let mut vars = home_vars(tmp.path());
        vars.insert("PORTABLE_EXECUTABLE_DIR", "/portable".into());
        assert_eq!(resolve(None, &vars, None), PathBuf::from("/portable/VenusData"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn location_file_then_default() {
        let tmp = TempDir::new("paths-location");
        let vars = home_vars(tmp.path());
        let default = tmp.path().join(".config").join(".venuslauncher");
        assert_eq!(resolve(None, &vars, None), default);

        let user_data = tmp.path().join(".config").join(PRODUCT_NAME);
        fs::create_dir_all(&user_data).unwrap();
        let location = user_data.join("venus-location.json");
        fs::write(&location, "{ roto").unwrap();
        assert_eq!(resolve(None, &vars, None), default, "un JSON roto se ignora");
        fs::write(&location, r#"{"dataDir": null}"#).unwrap();
        assert_eq!(resolve(None, &vars, None), default, "dataDir nulo se ignora");
        fs::write(&location, r#"{"dataDir": "/otro/disco/venus"}"#).unwrap();
        assert_eq!(resolve(None, &vars, None), PathBuf::from("/otro/disco/venus"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn xdg_config_home_moves_app_data() {
        let tmp = TempDir::new("paths-xdg");
        let mut vars = home_vars(tmp.path());
        vars.insert("XDG_CONFIG_HOME", "/xdg".into());
        assert_eq!(resolve(None, &vars, None), PathBuf::from("/xdg/.venuslauncher"));
        vars.insert("XDG_CONFIG_HOME", String::new());
        assert_eq!(resolve(None, &vars, None), tmp.path().join(".config").join(".venuslauncher"), "vacía = ausente");
    }

    #[test]
    fn binary_inside_the_data_folder_points_at_it() {
        let tmp = TempDir::new("paths-bin");
        let root = tmp.path().join("raiz");
        fs::create_dir_all(root.join("bin")).unwrap();
        let exe = root.join("bin").join("venus-performance-0.1.0");
        let vars = home_vars(tmp.path());
        assert_ne!(resolve(None, &vars, Some(exe.clone())), root, "sin data/ no es una raíz de datos");
        fs::create_dir_all(root.join("data")).unwrap();
        assert_eq!(resolve(None, &vars, Some(exe.clone())), root);
        let mut with_env = vars.clone();
        with_env.insert("VENUS_DATA_DIR", "/datos/venus".into());
        assert_eq!(resolve(None, &with_env, Some(exe)), PathBuf::from("/datos/venus"), "la variable gana");
    }

    #[test]
    fn relative_paths_resolve_like_path_resolve() {
        let tmp = TempDir::new("paths-rel");
        let mut vars = home_vars(tmp.path());
        vars.insert("VENUS_DATA_DIR", "datos/../otros/./venus".into());
        assert_eq!(resolve(None, &vars, None), PathBuf::from("/trabajo/otros/venus"));
    }

    #[test]
    fn path_helpers_match_paths_js() {
        let p = Paths::new("/r");
        assert_eq!(p.version_json("fabric-loader-0.20.1-26.2"), PathBuf::from("/r/versions/fabric-loader-0.20.1-26.2/fabric-loader-0.20.1-26.2.json"));
        assert_eq!(p.version_jar("26.2"), PathBuf::from("/r/versions/26.2/26.2.jar"));
        assert_eq!(p.library("org/ow2/asm/asm/9.9/asm-9.9.jar"), PathBuf::from("/r/libraries/org/ow2/asm/asm/9.9/asm-9.9.jar"));
        assert_eq!(p.library("/con/barra//doble.jar"), PathBuf::from("/r/libraries/con/barra/doble.jar"), "como path.join de Node: queda adentro");
        assert_eq!(p.asset_index("32"), PathBuf::from("/r/assets/indexes/32.json"));
        assert_eq!(p.asset_object("ab12cd"), PathBuf::from("/r/assets/objects/ab/ab12cd"));
        assert_eq!(p.log_config("client-1.21.2.xml"), PathBuf::from("/r/assets/log_configs/client-1.21.2.xml"));
        assert_eq!(p.instance_meta("mi-instancia"), PathBuf::from("/r/instances/mi-instancia/venus-instance.json"));
        assert_eq!(p.prepared_marker("x"), PathBuf::from("/r/instances/x/.venus/prepared.json"));
        assert_eq!(p.data("settings.json"), PathBuf::from("/r/data/settings.json"));
        assert_eq!(p.natives("26.2"), PathBuf::from("/r/natives/26.2"));
        assert_eq!(p.bin(), PathBuf::from("/r/bin"));
    }

    #[test]
    fn ensure_dirs_creates_the_ten_folders() {
        let tmp = TempDir::new("paths-dirs");
        let p = Paths::new(tmp.path().join("raiz"));
        p.ensure_dirs().unwrap();
        for dir in DATA_DIRS {
            assert!(p.root().join(dir).is_dir(), "{dir}");
        }
        p.ensure_dirs().unwrap();
    }

    #[test]
    fn segment_and_version_id_rules() {
        assert!(valid_segment("fabric-26.2"));
        assert!(valid_segment("Mi instancia (2)"));
        for bad in ["", ".", "..", " borde", "borde ", "a/b", "a\\b", "a:b", "a*b", "a\u{1}b", "a?b", "a|b", "a<b", "a\"b"] {
            assert!(!valid_segment(bad), "{bad:?}");
        }
        assert!(!valid_segment(&"x".repeat(256)));
        assert!(valid_segment(&"x".repeat(255)));

        assert!(valid_version_id("1.20.1"));
        assert!(valid_version_id("3D Shareware v1.34"));
        assert!(valid_version_id("fabric-loader-0.16.0-1.21"));
        assert!(valid_version_id("1.14.4-forge+28"));
        for bad in ["", ".", "..", " 1.20", "1.20 ", "a/b", "a\\b", "ñ", "a:b"] {
            assert!(!valid_version_id(bad), "{bad:?}");
        }
        assert!(!valid_version_id(&"1".repeat(101)));
    }

    /// En Windows `\` separa: ningún segmento puede llevar raíz (ni de la unidad actual ni de un recurso de red).
    #[test]
    fn library_segments_never_keep_a_separator() {
        fn split(rel: &str, windows: bool) -> Vec<&str> {
            library_segments(rel, windows).collect()
        }
        assert_eq!(split("a/b/c.jar", false), ["a", "b", "c.jar"]);
        assert_eq!(split("\\Windows\\Temp\\x.jar", true), ["Windows", "Temp", "x.jar"]);
        assert_eq!(split("\\\\servidor\\recurso\\x.jar", true), ["servidor", "recurso", "x.jar"]);
        assert_eq!(split("a\\b/c.jar", true), ["a", "b", "c.jar"]);
        // Fuera de Windows la barra invertida es un carácter más del nombre.
        assert_eq!(split("\\Windows\\x.jar", false), ["\\Windows\\x.jar"]);
    }
}
