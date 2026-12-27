//! Convivencia con el modo Calidad (Electron): archivo `data/launchmode.json`, candado del modo Rendimiento,
//! detección de Electron abierto, ubicación de su ejecutable y traspaso.
//! Fuente: docs/protocolo-modos.md (es la especificación completa de este módulo) y docs/contrato/cambio-de-modo.md.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::jsonio;
use crate::model::{
    now_ms, CancelFlag, Error, ErrorCode, HandoverArgs, LaunchModeFile, LauncherMode, ModeEndpoint, QualitySource, QualityStatus, QualityTarget, Result,
    CAP_AUTH_HELPER, CAP_HANDOVER, CAP_PLAY, PROTOCOL_VERSION,
};
use crate::osproc;
use crate::paths::{self, Paths};

/// Archivo compartido por los dos modos, dentro de `data/` (protocolo §4).
pub const LAUNCHMODE_FILE: &str = "launchmode.json";
/// Candado del modo Rendimiento, dentro de `data/` (protocolo §3.2).
pub const LOCK_FILE: &str = "performance.lock";
/// Cuánto se espera a que termine el Electron que hizo el traspaso (protocolo §3.3).
pub const WAIT_PID_TIMEOUT: Duration = Duration::from_secs(60);

/// Cada cuánto se consulta si un proceso sigue vivo (protocolo §3.6: el mismo paso que usa Electron).
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Candado de instancia única de Electron dentro de `<userData>`: enlace simbólico con destino `<host>-<pid>`.
const SINGLETON_LOCK: &str = "SingletonLock";
/// Archivo de `<userData>` con la carpeta de datos elegida por el usuario (main.js:41-43).
const LOCATION_FILE: &str = "venus-location.json";
/// Carpeta de datos por defecto dentro de `<appData>` (main.js:47).
const DEFAULT_ROOT_NAME: &str = ".venuslauncher";
/// Con qué empieza el nombre de proceso de Electron (sin distinguir mayúsculas): `venus-launcher` o
/// `Venus Launcher` instalado, `electron` en desarrollo.
const QUALITY_PROCESS_PREFIXES: [&str; 2] = ["venus", "electron"];
/// Capacidad del lado Rust: la ventana atiende el pedido de volver a mostrarse (SIGUSR1, protocolo §3.7).
pub const CAP_RAISE: &str = "raise";

/// Candado tomado; se suelta al soltar el valor (el sistema lo libera también si el proceso muere).
#[derive(Debug)]
pub struct ModeLock {
    _file: File,
}

/// Lo que este módulo le pregunta al sistema. Las pruebas lo reemplazan por valores fijos (PID inventados,
/// perfil de Electron en una carpeta temporal) para no depender de la máquina.
struct Host<'a> {
    own_pid: u32,
    alive: &'a dyn Fn(u32) -> bool,
    process_name: &'a dyn Fn(u32) -> Option<String>,
    /// `app.getPath('appData')` y `app.getPath('userData')` de Electron.
    app_data: PathBuf,
    user_data: PathBuf,
    /// Ejecutable de este proceso.
    exe: Option<PathBuf>,
    /// Variable `APPIMAGE` heredada.
    appimage: Option<String>,
    /// `std::env::consts::OS`: `linux`, `windows` o `macos`.
    os: &'static str,
}

impl Host<'static> {
    fn system() -> Self {
        Host {
            own_pid: std::process::id(),
            alive: &osproc::pid_alive,
            process_name: &osproc::process_name,
            app_data: paths::app_data_dir(),
            user_data: paths::user_data_dir(),
            exe: std::env::current_exe().ok(),
            appimage: std::env::var("APPIMAGE").ok(),
            os: std::env::consts::OS,
        }
    }
}

impl Host<'_> {
    /// Proceso vivo que no es este mismo.
    fn other_alive(&self, pid: u32) -> bool {
        pid != self.own_pid && (self.alive)(pid)
    }

    /// Verdadero si el sistema dice el nombre del proceso y no es el de Electron: el PID quedó viejo y ya es de
    /// otro programa (o de otra copia de este mismo). Si el nombre no se puede saber no se descarta.
    fn is_other_program(&self, pid: u32) -> bool {
        (self.process_name)(pid).is_some_and(|name| {
            let name = name.to_lowercase();
            is_performance_name(&name) || !QUALITY_PROCESS_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        })
    }
}

/// Nombre de proceso (en minúsculas) de este programa y no de Electron: la CLI `venus`, la ventana
/// `venus-performance` (`venus-performan` en `/proc/<pid>/comm`) o sus copias estables `…-<versión>`.
pub fn is_performance_name(name: &str) -> bool {
    let base = name.strip_suffix(".exe").unwrap_or(name);
    base == "venus" || base.starts_with("venus-perf") || base.strip_prefix("venus-").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

/// Verdadero si `pid` es una ventana del modo Rendimiento (no la CLI) que se puede identificar por su nombre: solo
/// a ese proceso se le manda el pedido de volver a mostrarse.
pub fn is_performance_window(pid: u32) -> bool {
    osproc::process_name(pid).is_some_and(|name| name.to_lowercase().starts_with("venus-perf"))
}

// ---------------------------------------------------------------------------------------------------------------
// launchmode.json
// ---------------------------------------------------------------------------------------------------------------

/// Lee `data/launchmode.json` (protocolo §4). `Ok(None)` si no existe; un archivo ilegible también da `Ok(None)`
/// (se trata como ausente; se reemplaza en la próxima escritura). Campos ausentes: `protocol` 0, `preferred`
/// quality, secciones vacías.
pub fn read_launch_mode(paths: &Paths) -> Result<Option<LaunchModeFile>> {
    match jsonio::read_opt(&paths.data(LAUNCHMODE_FILE)) {
        Ok(value) => Ok(value.as_ref().and_then(parse_launch_mode)),
        Err(err) if err.code == ErrorCode::CorruptFile => Ok(None),
        Err(err) => Err(err),
    }
}

/// Un JSON que no es un objeto tampoco se puede interpretar: `None`.
fn parse_launch_mode(value: &Value) -> Option<LaunchModeFile> {
    let root = value.as_object()?;
    Some(LaunchModeFile {
        protocol: root.get("protocol").and_then(whole_number).unwrap_or(0),
        preferred: LauncherMode::from_name(root.get("preferred").and_then(Value::as_str).unwrap_or_default()),
        quality: parse_endpoint(root.get("quality")),
        performance: parse_endpoint(root.get("performance")),
        handover_pending: root.get("handover").is_some_and(|handover| !handover.is_null()),
    })
}

fn parse_endpoint(section: Option<&Value>) -> ModeEndpoint {
    let Some(section) = section.and_then(Value::as_object) else {
        return ModeEndpoint::default();
    };
    let text = |key: &str| section.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
    let list = |key: &str| -> Vec<String> {
        let items = section.get(key).and_then(Value::as_array);
        items.map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    };
    ModeEndpoint {
        exec: text("exec").map(PathBuf::from),
        args: list("args"),
        version: text("version").map(str::to_string),
        pid: section.get("pid").and_then(whole_number).filter(|pid| *pid > 0),
        capabilities: list("capabilities"),
    }
}

/// Entero no negativo de un JSON que escribió JavaScript (acepta también `1.0`).
fn whole_number(value: &Value) -> Option<u32> {
    let number = value.as_u64().or_else(|| value.as_f64().filter(|f| *f >= 0.0 && f.fract() == 0.0).map(|f| f as u64))?;
    u32::try_from(number).ok()
}

/// Leer-modificar-escribir de launchmode.json (protocolo §4.1): relee el archivo justo antes, conserva las claves
/// de la otra sección y las desconocidas, y escribe atómico. `edit` devuelve `false` si no hay nada que escribir.
/// Un archivo que no se puede interpretar cuenta como ausente: `jsonio::patch_or_reset` lo aparta como
/// `.corrupt-<ms>` y lo reemplaza, en la misma operación.
fn update(paths: &Paths, edit: impl FnOnce(&mut Map<String, Value>) -> bool) -> Result<()> {
    let path = paths.data(LAUNCHMODE_FILE);
    jsonio::patch_or_reset(&path, |value| {
        let mut root = match value {
            Value::Object(root) => std::mem::take(root),
            _ => Map::new(),
        };
        stamp_protocol(&mut root);
        let changed = edit(&mut root);
        *value = Value::Object(root);
        Ok(changed)
    })
    .map(drop)
}

/// `protocol` acompaña a cada escritura. Nunca se baja: si el modo Calidad instalado anotó un protocolo más nuevo,
/// ese número tiene que seguir a la vista para que [`helper_available`] y [`find_quality`] lo sigan respetando
/// después de que este programa escriba su sección.
fn stamp_protocol(root: &mut Map<String, Value>) {
    if root.get("protocol").and_then(whole_number).unwrap_or(0) < PROTOCOL_VERSION {
        root.insert("protocol".to_string(), json!(PROTOCOL_VERSION));
    }
}

/// Modifica la sección `performance` en el lugar: conserva su posición y las claves que este programa no conoce.
fn edit_performance(root: &mut Map<String, Value>, edit: impl FnOnce(&mut Map<String, Value>)) {
    let mut section = match root.get_mut("performance") {
        Some(Value::Object(section)) => std::mem::take(section),
        _ => Map::new(),
    };
    edit(&mut section);
    root.insert("performance".to_string(), Value::Object(section));
}

/// Anota en la sección `performance` de launchmode.json que este proceso está abierto (protocolo §4.2):
/// `exec`, `version`, `pid`, `startedAt`, `readyAt: null` y `capabilities` (`play`, `handover` y, si `raise`,
/// también `raise`: la ventana atiende el pedido de volver a mostrarse), más `protocol`.
/// Conserva la sección `quality` y cualquier clave desconocida.
pub fn announce_performance(paths: &Paths, exec: &Path, version: &str, raise: bool) -> Result<()> {
    let started_at = now_ms();
    let capabilities: Vec<&str> = [CAP_PLAY, CAP_HANDOVER].into_iter().chain(raise.then_some(CAP_RAISE)).collect();
    update(paths, |root| {
        edit_performance(root, |section| {
            section.insert("exec".to_string(), json!(exec.to_string_lossy()));
            section.insert("version".to_string(), json!(version));
            section.insert("pid".to_string(), json!(std::process::id()));
            section.insert("startedAt".to_string(), json!(started_at));
            section.insert("readyAt".to_string(), Value::Null);
            section.insert("capabilities".to_string(), json!(capabilities));
        });
        true
    })
}

/// Confirma que el traspaso salió bien (protocolo §4.3): `performance.readyAt = <ahora>` y `handover = null`.
/// La ventana lo llama después de dibujar su primer cuadro.
pub fn mark_ready(paths: &Paths) -> Result<()> {
    let ready_at = now_ms();
    update(paths, |root| {
        edit_performance(root, |section| {
            section.insert("readyAt".to_string(), json!(ready_at));
        });
        root.insert("handover".to_string(), Value::Null);
        true
    })
}

/// Al salir: `performance.pid = null` (protocolo §4.2). No falla si el archivo no existe.
/// Si no hay un PID anotado no escribe nada (tampoco crea el archivo).
pub fn retire_performance(paths: &Paths) -> Result<()> {
    update(paths, |root| match root.get_mut("performance") {
        Some(Value::Object(section)) if section.get("pid").is_some_and(|pid| !pid.is_null()) => {
            section.insert("pid".to_string(), Value::Null);
            true
        }
        _ => false,
    })
}

/// Escribe `preferred` en launchmode.json (protocolo §4.1).
pub fn set_preferred(paths: &Paths, mode: LauncherMode) -> Result<()> {
    update(paths, |root| {
        root.insert("preferred".to_string(), json!(mode.as_str()));
        true
    })
}

/// Verdadero si el modo Calidad instalado declara la capacidad `authHelper` en launchmode.json (protocolo §1.1).
/// Sin archivo o sin la capacidad → `Ok(false)`: no se invoca el ayudante (un Electron viejo abriría su ventana).
/// Con un `protocol` distinto del propio tampoco: el formato del ayudante puede ser otro.
pub fn helper_available(paths: &Paths) -> Result<bool> {
    Ok(read_launch_mode(paths)?.is_some_and(|file| file.protocol == PROTOCOL_VERSION && file.quality.has_capability(CAP_AUTH_HELPER)))
}

// ---------------------------------------------------------------------------------------------------------------
// Candado del modo Rendimiento
// ---------------------------------------------------------------------------------------------------------------

/// Toma el candado `data/performance.lock` (protocolo §3.2): abre o crea el archivo, `File::try_lock` exclusivo y,
/// ya con el candado, lo reescribe con `{"pid": <pid>, "startedAt": <ms>}`. Si otro proceso lo tiene →
/// `Err(LockBusy)`.
pub fn acquire_lock(paths: &Paths) -> Result<ModeLock> {
    let path = paths.data(LOCK_FILE);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| Error::io(format!("crear {}", dir.display()), &e))?;
    }
    // Sin truncar al abrir: el contenido es de quien tenga el candado hasta que este proceso lo consiga.
    // El archivo no se borra nunca: borrarlo abre una carrera entre dos copias.
    let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(|e| Error::io(format!("abrir {}", path.display()), &e))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            let busy = Error::new(ErrorCode::LockBusy, "El modo Rendimiento ya está abierto en otra ventana o está corriendo una partida lanzada con «venus play».");
            return Err(match lock_holder(&mut file) {
                Some(pid) => busy.with_detail(pid.to_string()),
                None => busy,
            });
        }
        Err(TryLockError::Error(e)) => return Err(Error::io(format!("bloquear {}", path.display()), &e)),
    }
    let content = jsonio::stringify(&json!({ "pid": std::process::id(), "startedAt": now_ms() }));
    let written = file.set_len(0).and_then(|()| file.seek(SeekFrom::Start(0))).and_then(|_| file.write_all(content.as_bytes()));
    written.map_err(|e| Error::io(format!("escribir {}", path.display()), &e))?;
    // Si no se puede forzar a disco se sigue: lo que excluye a la otra copia es el bloqueo, no el contenido.
    let _ = file.sync_all();
    Ok(ModeLock { _file: file })
}

/// PID de quien tiene tomado el candado del modo Rendimiento, si hay alguien y se puede leer (en Windows el bloqueo
/// también impide leer). No toma el candado ni escribe nada.
pub fn lock_owner(paths: &Paths) -> Option<u32> {
    let mut file = File::open(paths.data(LOCK_FILE)).ok()?;
    match file.try_lock() {
        // Estaba libre: nadie lo tiene. Se suelta al cerrar el archivo.
        Ok(()) => None,
        Err(TryLockError::WouldBlock) => lock_holder(&mut file),
        Err(TryLockError::Error(_)) => None,
    }
}

/// Pide a la ventana del modo Rendimiento que tiene el candado que vuelva a mostrarse (protocolo §3.7): le manda
/// `osproc::RAISE_SIGNAL`. Solo si ese proceso es una ventana de este programa (por su nombre) y anotó la capacidad
/// `raise` en launchmode.json: por defecto esa señal termina al que la recibe, así que nunca va a la CLI ni a una
/// versión que no la atiende. Devuelve si el pedido se mandó. Fuera de Unix no existe: `false`.
pub fn request_raise(paths: &Paths) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = lock_owner(paths).filter(|pid| *pid != std::process::id()) else {
            return false;
        };
        let declared = read_launch_mode(paths).ok().flatten().is_some_and(|file| file.performance.pid == Some(pid) && file.performance.has_capability(CAP_RAISE));
        declared && is_performance_window(pid) && osproc::send_raise_signal(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        false
    }
}

/// PID que anotó quien tiene el candado, si se puede leer (en Windows el bloqueo también impide leer).
fn lock_holder(file: &mut File) -> Option<u32> {
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    serde_json::from_str::<Value>(&text).ok()?.get("pid").and_then(whole_number).filter(|pid| *pid > 0)
}

// ---------------------------------------------------------------------------------------------------------------
// ¿Está abierto el modo Calidad?
// ---------------------------------------------------------------------------------------------------------------

/// ¿Está abierto el modo Calidad sobre esta carpeta? (protocolo §3.4). `Running` si vive el PID de
/// `quality.pid` de launchmode.json o, en Linux y macOS, el PID del enlace `<userData>/SingletonLock` (destino
/// `<host>-<pid>`), que también delata a un Electron viejo que no escribe launchmode.json. En los dos casos, si el
/// sistema dice el nombre del proceso (`osproc::process_name`) y no es el de Electron, el PID quedó viejo y no
/// cuenta: el sistema lo reutilizó para otro programa. Ese enlace solo se mira
/// cuando la raíz en uso es la que resolvería ese perfil sin variables de entorno (`dataDir` de
/// `<userData>/venus-location.json` o `<appData>/.venuslauncher`): con otra raíz (pruebas, `--data-dir`) el candado
/// es de otra carpeta. El PID propio y el del ayudante de cuentas no cuentan.
pub fn quality_status(paths: &Paths) -> Result<QualityStatus> {
    quality_status_on(paths, &Host::system())
}

fn quality_status_on(paths: &Paths, host: &Host<'_>) -> Result<QualityStatus> {
    // El ayudante de cuentas no aparece en ninguna de las dos fuentes: no escribe launchmode.json ni pide el
    // candado de instancia única (protocolo §1.6). El PID propio sí puede aparecer si el sistema lo reutilizó.
    let announced = read_launch_mode(paths)?.and_then(|file| file.quality.pid);
    if let Some(pid) = announced.filter(|pid| host.other_alive(*pid) && !host.is_other_program(*pid)) {
        return Ok(QualityStatus::Running { pid });
    }
    if matches!(host.os, "linux" | "macos") && same_dir(paths.root(), &profile_root(host)) {
        if let Some(pid) = singleton_pid(&host.user_data.join(SINGLETON_LOCK)).filter(|pid| host.other_alive(*pid) && !host.is_other_program(*pid)) {
            return Ok(QualityStatus::Running { pid });
        }
    }
    Ok(QualityStatus::NotRunning)
}

/// Raíz de datos que usa ese perfil de Electron cuando se abre sin `VENUS_DATA_DIR` (main.js:41-47).
fn profile_root(host: &Host<'_>) -> PathBuf {
    let chosen = fs::read_to_string(host.user_data.join(LOCATION_FILE)).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let chosen = chosen.as_ref().and_then(|json| json.get("dataDir")).and_then(Value::as_str).filter(|dir| !dir.is_empty());
    chosen.map(PathBuf::from).unwrap_or_else(|| host.app_data.join(DEFAULT_ROOT_NAME))
}

/// Compara dos carpetas resolviendo enlaces; si alguna no existe, las compara como rutas absolutas.
fn same_dir(a: &Path, b: &Path) -> bool {
    let resolve = |path: &Path| fs::canonicalize(path).or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.to_path_buf());
    resolve(a) == resolve(b)
}

/// PID del candado de instancia única de Chromium: enlace simbólico con destino `<host>-<pid>`.
fn singleton_pid(link: &Path) -> Option<u32> {
    let target = fs::read_link(link).ok()?;
    let (_host, pid) = target.to_str()?.rsplit_once('-')?;
    pid.parse::<u32>().ok().filter(|pid| *pid > 0)
}

/// Espera a que el proceso `pid` termine, consultando cada 100 ms. `Ok(true)` si terminó; `Ok(false)` si se
/// cumplió `timeout` y sigue vivo; `Err(Cancelled)` si mientras tanto se pidió cancelar (el programa se cierra).
pub fn wait_for_exit(pid: u32, timeout: Duration, cancel: &CancelFlag) -> Result<bool> {
    wait_until_gone(&osproc::pid_alive, pid, timeout, cancel)
}

fn wait_until_gone(alive: &dyn Fn(u32) -> bool, pid: u32, timeout: Duration, cancel: &CancelFlag) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        cancel.check()?;
        if !alive(pid) {
            return Ok(true);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        thread::sleep(left.min(POLL_INTERVAL));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ubicar y arrancar el modo Calidad
// ---------------------------------------------------------------------------------------------------------------

/// Ubica el ejecutable del modo Calidad, en el orden del protocolo §2: `--quality-exec` (+ `--quality-arg`);
/// `quality.exec` / `quality.args` de launchmode.json si el archivo existe en disco (en macOS se salta: la ruta
/// guardada no sirve con App Translocation); ruta relativa al propio ejecutable (instalado dentro de la app);
/// en Linux, la variable `APPIMAGE` heredada. Nada de eso → `Err(QualityNotFound)`.
pub fn find_quality(paths: &Paths, args: &HandoverArgs) -> Result<QualityTarget> {
    find_quality_on(paths, args, &Host::system())
}

fn find_quality_on(paths: &Paths, args: &HandoverArgs, host: &Host<'_>) -> Result<QualityTarget> {
    if let Some(exec) = args.quality_exec.as_deref().filter(|exec| exec.is_file()) {
        return Ok(QualityTarget { exec: exec.to_path_buf(), args: args.quality_args.clone(), source: QualitySource::Argument });
    }
    if host.os != "macos" {
        // Un `protocol` más nuevo que el propio: esa sección se ignora, como si no estuviera (protocolo §4.1).
        // Si el archivo no se puede leer, quedan los pasos siguientes.
        let noted = read_launch_mode(paths).ok().flatten().filter(|file| file.protocol <= PROTOCOL_VERSION).map(|file| file.quality);
        if let Some(quality) = noted {
            if let Some(exec) = quality.exec.filter(|exec| exec.is_file()) {
                return Ok(QualityTarget { exec, args: quality.args, source: QualitySource::LaunchModeFile });
            }
        }
    }
    if let Some(exec) = host.exe.as_deref().and_then(|exe| sibling_quality(exe, host.os)).filter(|exec| exec.is_file()) {
        return Ok(QualityTarget { exec, args: Vec::new(), source: QualitySource::Sibling });
    }
    if host.os == "linux" {
        if let Some(exec) = host.appimage.as_deref().filter(|file| !file.is_empty()).map(PathBuf::from).filter(|exec| exec.is_file()) {
            return Ok(QualityTarget { exec, args: Vec::new(), source: QualitySource::AppImageEnv });
        }
    }
    Err(Error::new(ErrorCode::QualityNotFound, "No se encontró el modo Calidad. Abrilo a mano desde su acceso directo."))
}

/// Ejecutable de Electron visto desde `<recursos>/perf/<este ejecutable>`, dentro de la app instalada.
fn sibling_quality(exe: &Path, os: &str) -> Option<PathBuf> {
    let base = exe.parent()?.parent()?.parent()?;
    Some(match os {
        "windows" => base.join("Venus Launcher.exe"),
        // `base` es `Venus Launcher.app/Contents`.
        "macos" => base.join("MacOS").join("Venus Launcher"),
        _ => base.join("venus-launcher"),
    })
}

/// Arranca el modo Calidad para el traspaso (protocolo §3.5): `<exec> <args...> --quality --wait-pid=<pid propio>`
/// más `extra_args`, desacoplado (grupo propio, stdin/stdout/stderr nulos) y con el entorno limpio
/// (`osproc::clean_env`). `VENUS_DATA_DIR=<raíz>` viaja solo cuando la raíz no es la que ese perfil de Electron
/// resolvería por su cuenta (portable, `--data-dir` o `VENUS_DATA_DIR` propios); si lo es, la variable se quita.
/// En macOS, si `exec` está dentro de un `.app`, se usa `open -n <app> --args ...`. Devuelve en cuanto el proceso
/// nació; quien llama termina enseguida. `Err(Spawn)` si no se pudo ejecutar.
pub fn start_quality(paths: &Paths, target: &QualityTarget, extra_args: &[&str]) -> Result<()> {
    let mut command = quality_command(paths, target, extra_args, std::process::id(), &Host::system());
    osproc::clean_env(&mut command);
    osproc::new_group(&mut command);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // El proceso no se espera: queda abierto por su cuenta y este programa termina enseguida.
    command.spawn().map(drop).map_err(|e| {
        let program = Path::new(command.get_program()).display().to_string();
        Error::new(ErrorCode::Spawn, "No se pudo abrir el modo Calidad.").with_detail(format!("{program}: {e}"))
    })
}

/// Programa, argumentos y `VENUS_DATA_DIR` del traspaso, sin ejecutar nada.
fn quality_command(paths: &Paths, target: &QualityTarget, extra_args: &[&str], own_pid: u32, host: &Host<'_>) -> Command {
    let bundle = if host.os == "macos" { app_bundle(&target.exec) } else { None };
    let mut command = match bundle {
        Some(app) => {
            let mut open = Command::new("open");
            open.arg("-n").arg(app).arg("--args");
            open
        }
        None => Command::new(&target.exec),
    };
    command.args(&target.args).arg("--quality").arg(format!("--wait-pid={own_pid}")).args(extra_args);
    // `VENUS_DATA_DIR` gana en `resolveDataDir` (main.js:38) y `app.relaunch()` la hereda: si viajara siempre, en
    // un modo Calidad abierto desde acá «Cambiar carpeta de datos» reiniciaría sobre la carpeta vieja. Solo hace
    // falta cuando Electron, por su cuenta, resolvería otra raíz.
    if same_dir(paths.root(), &profile_root(host)) {
        command.env_remove("VENUS_DATA_DIR");
    } else {
        command.env("VENUS_DATA_DIR", paths.root());
    }
    command
}

/// El `.app` que contiene al ejecutable (`Venus Launcher.app/Contents/MacOS/Venus Launcher`).
fn app_bundle(exec: &Path) -> Option<&Path> {
    exec.ancestors().find(|dir| dir.extension().is_some_and(|ext| ext == "app"))
}

// Las rutas y los enlaces de ejemplo son de Unix.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::cell::Cell;
    use std::ffi::OsStr;
    use std::os::unix::fs::symlink;

    /// PID que ningún sistema entrega (el máximo de Linux es 4 194 304).
    const DEAD_PID: u32 = 2_000_000_000;
    const OWN_PID: u32 = 1000;
    const ELECTRON_PID: u32 = 4321;
    const OTHER_PROGRAM_PID: u32 = 5555;
    const NAMELESS_PID: u32 = 6666;

    fn fake_alive(pid: u32) -> bool {
        matches!(pid, OWN_PID | ELECTRON_PID | OTHER_PROGRAM_PID | NAMELESS_PID)
    }

    fn fake_name(pid: u32) -> Option<String> {
        match pid {
            ELECTRON_PID => Some("venus-launcher".to_string()),
            OTHER_PROGRAM_PID => Some("bash".to_string()),
            _ => None,
        }
    }

    /// Sistema inventado: perfil de Electron dentro de `home` y los PID de arriba.
    fn fake_host(home: &Path) -> Host<'static> {
        let app_data = home.join(".config");
        Host {
            own_pid: OWN_PID,
            alive: &fake_alive,
            process_name: &fake_name,
            user_data: app_data.join("Venus Launcher"),
            app_data,
            exe: None,
            appimage: None,
            os: "linux",
        }
    }

    fn data_root(tmp: &TempDir) -> Paths {
        let paths = Paths::new(tmp.path().join("raiz"));
        fs::create_dir_all(paths.root().join("data")).unwrap();
        paths
    }

    fn write_launch_mode(paths: &Paths, text: &str) {
        fs::write(paths.data(LAUNCHMODE_FILE), text).unwrap();
    }

    fn launch_mode_text(paths: &Paths) -> String {
        fs::read_to_string(paths.data(LAUNCHMODE_FILE)).unwrap()
    }

    fn launch_mode_json(paths: &Paths) -> Value {
        serde_json::from_str(&launch_mode_text(paths)).unwrap()
    }

    fn touch(path: &Path) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
        path.to_path_buf()
    }

    fn keys(value: &Value) -> Vec<&str> {
        value.as_object().unwrap().keys().map(String::as_str).collect()
    }

    /// El ejemplo del protocolo §4.1, con una clave desconocida en cada nivel.
    const EXAMPLE: &str = r#"{
  "protocol": 1,
  "preferred": "performance",
  "quality": {
    "exec": "/apps/Venus-Launcher-6.2.0.AppImage",
    "args": [],
    "version": "6.2.0",
    "pid": null,
    "startedAt": 1766760000000,
    "capabilities": [
      "authHelper",
      "handover"
    ],
    "futuro": true
  },
  "performance": {
    "exec": "/datos/bin/venus-performance-0.1.0",
    "version": "0.1.0",
    "pid": 23456,
    "startedAt": 1766760100000,
    "readyAt": 1766760100900,
    "capabilities": [
      "play",
      "handover"
    ],
    "canal": "beta"
  },
  "handover": {
    "to": "performance",
    "at": 1766760099000,
    "fromPid": 777
  },
  "otraClave": {
    "z": 1,
    "a": 2
  }
}"#;

    // ----- Lectura ------------------------------------------------------------------------------------------

    #[test]
    fn missing_or_unreadable_file_reads_as_absent() {
        let tmp = TempDir::new("modes-ausente");
        let paths = data_root(&tmp);
        assert_eq!(read_launch_mode(&paths).unwrap(), None);
        assert_eq!(read_launch_mode(&Paths::new(tmp.path().join("no-existe"))).unwrap(), None);
        for unreadable in ["{ \"protocol\": ", "", "[1, 2]", "null", "\"texto\""] {
            write_launch_mode(&paths, unreadable);
            assert_eq!(read_launch_mode(&paths).unwrap(), None, "{unreadable:?}");
        }
    }

    #[test]
    fn reads_every_field_of_the_protocol_example() {
        let tmp = TempDir::new("modes-lectura");
        let paths = data_root(&tmp);
        write_launch_mode(&paths, EXAMPLE);
        let file = read_launch_mode(&paths).unwrap().unwrap();
        assert_eq!(file.protocol, 1);
        assert_eq!(file.preferred, LauncherMode::Performance);
        assert_eq!(file.quality.exec.as_deref(), Some(Path::new("/apps/Venus-Launcher-6.2.0.AppImage")));
        assert!(file.quality.args.is_empty());
        assert_eq!(file.quality.version.as_deref(), Some("6.2.0"));
        assert_eq!(file.quality.pid, None);
        assert!(file.quality.has_capability(CAP_AUTH_HELPER) && file.quality.has_capability(CAP_HANDOVER));
        assert_eq!(file.performance.exec.as_deref(), Some(Path::new("/datos/bin/venus-performance-0.1.0")));
        assert_eq!(file.performance.pid, Some(23456));
        assert_eq!(file.performance.capabilities, [CAP_PLAY, CAP_HANDOVER]);
        assert!(file.handover_pending);
    }

    #[test]
    fn absent_and_odd_fields_take_their_defaults() {
        let tmp = TempDir::new("modes-defectos");
        let paths = data_root(&tmp);
        write_launch_mode(&paths, "{}");
        let empty = read_launch_mode(&paths).unwrap().unwrap();
        assert_eq!(empty, LaunchModeFile { protocol: 0, preferred: LauncherMode::Quality, quality: ModeEndpoint::default(), performance: ModeEndpoint::default(), handover_pending: false });

        write_launch_mode(
            &paths,
            r#"{"protocol": 1.0, "preferred": "otro", "quality": {"exec": "", "args": ["/app", 7, null], "pid": 4321.0, "capabilities": "authHelper"},
                "performance": {"pid": 0, "version": 3}, "handover": null}"#,
        );
        let odd = read_launch_mode(&paths).unwrap().unwrap();
        assert_eq!(odd.protocol, 1);
        assert_eq!(odd.preferred, LauncherMode::Quality, "un modo desconocido es quality");
        assert_eq!(odd.quality.exec, None, "una ruta vacía es ausente");
        assert_eq!(odd.quality.args, ["/app"], "solo los textos");
        assert_eq!(odd.quality.pid, Some(4321));
        assert!(odd.quality.capabilities.is_empty());
        assert_eq!(odd.performance.pid, None, "0 no es un PID");
        assert_eq!(odd.performance.version, None);
        assert!(!odd.handover_pending);

        for bad_pid in ["-5", "1.5", "\"4321\"", "99999999999"] {
            write_launch_mode(&paths, &format!(r#"{{"quality": {{"pid": {bad_pid}}}}}"#));
            assert_eq!(read_launch_mode(&paths).unwrap().unwrap().quality.pid, None, "{bad_pid}");
        }
    }

    // ----- Escritura ----------------------------------------------------------------------------------------

    #[test]
    fn announce_creates_the_file_with_the_documented_shape() {
        let tmp = TempDir::new("modes-anuncio");
        let paths = Paths::new(tmp.path().join("raiz"));
        let before = now_ms();
        announce_performance(&paths, Path::new("/datos/bin/venus-performance-0.1.0"), "0.1.0", false).unwrap();
        let text = launch_mode_text(&paths);
        assert!(text.starts_with("{\n  \"protocol\": 1,\n  \"performance\": {\n    \"exec\": \"/datos/bin/venus-performance-0.1.0\",\n    \"version\": \"0.1.0\",\n    \"pid\": "), "{text}");
        assert!(!text.ends_with('\n'), "como JSON.stringify: sin salto final");
        let json = launch_mode_json(&paths);
        assert_eq!(keys(&json), ["protocol", "performance"], "no inventa las claves del modo Calidad");
        assert_eq!(keys(&json["performance"]), ["exec", "version", "pid", "startedAt", "readyAt", "capabilities"]);
        assert_eq!(json["performance"]["pid"], std::process::id());
        assert!(json["performance"]["startedAt"].as_i64().unwrap() >= before);
        assert!(json["performance"]["readyAt"].is_null());
        assert_eq!(json["performance"]["capabilities"], json!(["play", "handover"]));
        // La ventana, que atiende el pedido de volver a mostrarse, lo declara; la CLI no.
        announce_performance(&paths, Path::new("/datos/bin/venus-performance-0.1.0"), "0.1.0", true).unwrap();
        assert_eq!(launch_mode_json(&paths)["performance"]["capabilities"], json!(["play", "handover", "raise"]));

        let file = read_launch_mode(&paths).unwrap().unwrap();
        assert_eq!(file.preferred, LauncherMode::Quality, "sin `preferred` sigue siendo quality");
        assert_eq!(file.performance.pid, Some(std::process::id()));
    }

    #[test]
    fn announce_keeps_the_quality_section_and_unknown_keys() {
        let tmp = TempDir::new("modes-conserva");
        let paths = data_root(&tmp);
        write_launch_mode(&paths, EXAMPLE);
        let original: Value = serde_json::from_str(EXAMPLE).unwrap();
        announce_performance(&paths, Path::new("/otra/venus-performance"), "0.2.0", false).unwrap();
        let json = launch_mode_json(&paths);
        assert_eq!(keys(&json), keys(&original), "mismo orden de claves");
        for untouched in ["protocol", "preferred", "quality", "handover", "otraClave"] {
            assert_eq!(json[untouched], original[untouched], "{untouched}");
        }
        assert_eq!(keys(&json["performance"]), keys(&original["performance"]));
        assert_eq!(json["performance"]["exec"], "/otra/venus-performance");
        assert_eq!(json["performance"]["version"], "0.2.0");
        assert_eq!(json["performance"]["pid"], std::process::id());
        assert!(json["performance"]["readyAt"].is_null(), "el primer cuadro de este arranque todavía no se dibujó");
        assert_eq!(json["performance"]["canal"], "beta", "clave desconocida dentro de la sección");
        let leftovers: Vec<_> = fs::read_dir(paths.root().join("data")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| jsonio::is_leftover(n)).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn mark_ready_confirms_the_handover_and_touches_nothing_else() {
        let tmp = TempDir::new("modes-listo");
        let paths = data_root(&tmp);
        write_launch_mode(&paths, EXAMPLE);
        let original: Value = serde_json::from_str(EXAMPLE).unwrap();
        announce_performance(&paths, Path::new("/datos/bin/venus-performance-0.1.0"), "0.1.0", false).unwrap();
        assert!(read_launch_mode(&paths).unwrap().unwrap().handover_pending, "anunciarse no confirma el traspaso");
        let announced = launch_mode_json(&paths);
        let before = now_ms();
        mark_ready(&paths).unwrap();
        let json = launch_mode_json(&paths);
        assert!(json["performance"]["readyAt"].as_i64().unwrap() >= before);
        assert!(json["handover"].is_null());
        assert_eq!(keys(&json), keys(&original));
        assert_eq!(json["quality"], original["quality"]);
        assert_eq!(json["preferred"], "performance");
        for same in ["exec", "version", "pid", "startedAt", "capabilities", "canal"] {
            assert_eq!(json["performance"][same], announced["performance"][same], "{same}");
        }
        assert!(!read_launch_mode(&paths).unwrap().unwrap().handover_pending);
    }

    #[test]
    fn retire_clears_only_the_pid() {
        let tmp = TempDir::new("modes-salida");
        let paths = data_root(&tmp);
        retire_performance(&paths).unwrap();
        assert!(!paths.data(LAUNCHMODE_FILE).exists(), "sin archivo no se crea nada");

        let without_section = "{\n  \"protocol\": 1,\n  \"quality\": {\n    \"pid\": 4321\n  }\n}";
        write_launch_mode(&paths, without_section);
        retire_performance(&paths).unwrap();
        assert_eq!(launch_mode_text(&paths), without_section, "sin sección propia no hay nada que escribir");

        write_launch_mode(&paths, EXAMPLE);
        retire_performance(&paths).unwrap();
        let mut expected: Value = serde_json::from_str(EXAMPLE).unwrap();
        expected["performance"]["pid"] = Value::Null;
        assert_eq!(launch_mode_text(&paths), jsonio::stringify(&expected), "solo cambia performance.pid");
        let once = launch_mode_text(&paths);
        retire_performance(&paths).unwrap();
        assert_eq!(launch_mode_text(&paths), once);

        let garbage = "{ \"performance\": { \"pid\": 1";
        write_launch_mode(&paths, garbage);
        retire_performance(&paths).unwrap();
        assert_eq!(launch_mode_text(&paths), garbage, "un archivo ilegible no se toca al salir");
    }

    #[test]
    fn set_preferred_writes_one_key() {
        let tmp = TempDir::new("modes-preferido");
        let paths = Paths::new(tmp.path().join("raiz"));
        set_preferred(&paths, LauncherMode::Performance).unwrap();
        assert_eq!(launch_mode_text(&paths), "{\n  \"protocol\": 1,\n  \"preferred\": \"performance\"\n}");
        set_preferred(&paths, LauncherMode::Quality).unwrap();
        assert_eq!(launch_mode_text(&paths), "{\n  \"protocol\": 1,\n  \"preferred\": \"quality\"\n}");

        write_launch_mode(&paths, EXAMPLE);
        set_preferred(&paths, LauncherMode::Quality).unwrap();
        let mut expected: Value = serde_json::from_str(EXAMPLE).unwrap();
        expected["preferred"] = json!("quality");
        assert_eq!(launch_mode_text(&paths), jsonio::stringify(&expected));
        assert_eq!(read_launch_mode(&paths).unwrap().unwrap().preferred, LauncherMode::Quality);
    }

    #[test]
    fn protocol_is_stamped_but_never_lowered() {
        let tmp = TempDir::new("modes-protocolo");
        let paths = data_root(&tmp);
        write_launch_mode(&paths, r#"{"quality": {"pid": null}}"#);
        set_preferred(&paths, LauncherMode::Performance).unwrap();
        assert_eq!(launch_mode_json(&paths)["protocol"], 1, "un archivo sin protocolo recibe el propio");

        write_launch_mode(&paths, r#"{"protocol": "uno", "preferred": "quality"}"#);
        set_preferred(&paths, LauncherMode::Performance).unwrap();
        assert_eq!(launch_mode_json(&paths)["protocol"], 1);
        assert_eq!(keys(&launch_mode_json(&paths)), ["protocol", "preferred"], "se corrige en el lugar");

        write_launch_mode(&paths, r#"{"protocol": 2, "quality": {"capabilities": ["authHelper"]}}"#);
        announce_performance(&paths, Path::new("/x/venus-performance"), "0.1.0", false).unwrap();
        mark_ready(&paths).unwrap();
        assert_eq!(launch_mode_json(&paths)["protocol"], 2, "el protocolo más nuevo del modo Calidad sigue a la vista");
        assert!(!helper_available(&paths).unwrap());
    }

    #[test]
    fn unreadable_file_is_set_aside_before_writing() {
        let tmp = TempDir::new("modes-corrupto");
        let paths = data_root(&tmp);
        let garbage = "{ \"quality\": { \"exec\": ";
        write_launch_mode(&paths, garbage);
        announce_performance(&paths, Path::new("/x/venus-performance"), "0.1.0", false).unwrap();
        assert_eq!(read_launch_mode(&paths).unwrap().unwrap().performance.pid, Some(std::process::id()));
        let aside: Vec<_> = fs::read_dir(paths.root().join("data")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("launchmode.json.corrupt-")).collect();
        assert_eq!(aside.len(), 1, "el original queda apartado: {aside:?}");
        assert_eq!(fs::read_to_string(paths.root().join("data").join(&aside[0])).unwrap(), garbage);

        write_launch_mode(&paths, "[1, 2, 3]");
        set_preferred(&paths, LauncherMode::Performance).unwrap();
        assert_eq!(launch_mode_text(&paths), "{\n  \"protocol\": 1,\n  \"preferred\": \"performance\"\n}", "un JSON que no es un objeto se reemplaza");
    }

    #[test]
    fn helper_needs_the_capability_and_this_protocol() {
        let tmp = TempDir::new("modes-ayudante");
        let paths = data_root(&tmp);
        assert!(!helper_available(&paths).unwrap(), "sin archivo");
        let cases = [
            (r#"{"protocol": 1, "quality": {"capabilities": ["authHelper", "handover"]}}"#, true),
            (r#"{"protocol": 1, "quality": {"capabilities": ["handover"]}}"#, false),
            (r#"{"protocol": 1, "performance": {"capabilities": ["authHelper"]}}"#, false),
            (r#"{"protocol": 0, "quality": {"capabilities": ["authHelper"]}}"#, false),
            (r#"{"quality": {"capabilities": ["authHelper"]}}"#, false),
            (r#"{"protocol": 2, "quality": {"capabilities": ["authHelper"]}}"#, false),
            (r#"{"protocol": 1, "quality": "#, false),
        ];
        for (text, expected) in cases {
            write_launch_mode(&paths, text);
            assert_eq!(helper_available(&paths).unwrap(), expected, "{text}");
        }
    }

    // ----- Candado ------------------------------------------------------------------------------------------

    #[test]
    fn lock_is_exclusive_and_records_the_owner() {
        let tmp = TempDir::new("modes-candado");
        let paths = Paths::new(tmp.path().join("raiz"));
        let before = now_ms();
        let lock = acquire_lock(&paths).unwrap();
        let lock_file = paths.data(LOCK_FILE);
        let content: Value = serde_json::from_str(&fs::read_to_string(&lock_file).unwrap()).unwrap();
        assert_eq!(keys(&content), ["pid", "startedAt"]);
        assert_eq!(content["pid"], std::process::id());
        assert!(content["startedAt"].as_i64().unwrap() >= before);

        // Otro descriptor del mismo archivo equivale a otra copia del programa.
        let busy = acquire_lock(&paths).unwrap_err();
        assert_eq!(busy.code, ErrorCode::LockBusy);
        assert_eq!(busy.detail, Some(std::process::id().to_string()), "informa quién lo tiene");
        assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(&lock_file).unwrap()).unwrap(), content, "quien no lo consigue no escribe nada");

        assert_eq!(lock_owner(&paths), Some(std::process::id()), "sin tomarlo se puede saber quién lo tiene");
        // El pedido de mostrarse nunca va a este mismo proceso, ni a uno que no declaró que lo atiende.
        announce_performance(&paths, Path::new("/x/venus-performance"), "0.1.0", true).unwrap();
        assert!(!request_raise(&paths));

        drop(lock);
        assert!(lock_file.is_file(), "el archivo no se borra nunca");
        assert_eq!(lock_owner(&paths), None, "el contenido viejo no cuenta: nadie tiene el candado");
        let again = acquire_lock(&paths).unwrap();
        drop(again);
        assert_eq!(lock_owner(&Paths::new(tmp.path().join("no-existe"))), None);
        assert!(!request_raise(&paths), "sin nadie con el candado no hay a quién pedirle nada");
    }

    #[test]
    fn lock_replaces_stale_content_of_a_dead_owner() {
        let tmp = TempDir::new("modes-candado-viejo");
        let paths = data_root(&tmp);
        fs::write(paths.data(LOCK_FILE), "{\n  \"pid\": 2000000000,\n  \"startedAt\": 1766760100000,\n  \"relleno\": \"un contenido más largo que el nuevo\"\n}").unwrap();
        let _lock = acquire_lock(&paths).unwrap();
        let text = fs::read_to_string(paths.data(LOCK_FILE)).unwrap();
        let content: Value = serde_json::from_str(&text).expect("no quedan restos del contenido anterior");
        assert_eq!(keys(&content), ["pid", "startedAt"]);
        assert_eq!(content["pid"], std::process::id());
    }

    // ----- Detección del modo Calidad -----------------------------------------------------------------------

    #[test]
    fn quality_pid_counts_only_while_it_is_an_electron_process() {
        let tmp = TempDir::new("modes-pid");
        let paths = data_root(&tmp);
        let host = fake_host(tmp.path());
        let status = |pid: &str| {
            write_launch_mode(&paths, &format!(r#"{{"protocol": 1, "quality": {{"pid": {pid}}}}}"#));
            quality_status_on(&paths, &host).unwrap()
        };
        assert_eq!(status(&ELECTRON_PID.to_string()), QualityStatus::Running { pid: ELECTRON_PID });
        assert_eq!(status(&NAMELESS_PID.to_string()), QualityStatus::Running { pid: NAMELESS_PID }, "sin nombre a la vista no se descarta");
        assert_eq!(status(&OTHER_PROGRAM_PID.to_string()), QualityStatus::NotRunning, "el sistema reutilizó el PID para otro programa");
        assert_eq!(status(&OWN_PID.to_string()), QualityStatus::NotRunning, "el PID propio no cuenta");
        assert_eq!(status(&DEAD_PID.to_string()), QualityStatus::NotRunning);
        assert_eq!(status("null"), QualityStatus::NotRunning);

        fs::remove_file(paths.data(LAUNCHMODE_FILE)).unwrap();
        assert_eq!(quality_status_on(&paths, &host).unwrap(), QualityStatus::NotRunning, "sin archivo");
        write_launch_mode(&paths, "{ roto");
        assert_eq!(quality_status_on(&paths, &host).unwrap(), QualityStatus::NotRunning, "archivo ilegible");
    }

    #[test]
    fn process_name_check_accepts_venus_and_electron() {
        let name = |pid: u32| -> Option<String> {
            match pid {
                1 => Some("venus-launcher".into()),
                2 => Some("electron".into()),
                3 => Some("Venus-Launcher-".into()),
                4 => Some("java".into()),
                5 => Some("".into()),
                _ => None,
            }
        };
        let host = Host { process_name: &name, ..fake_host(Path::new("/nadie")) };
        assert!(!host.is_other_program(1));
        assert!(!host.is_other_program(2));
        assert!(!host.is_other_program(3), "sin distinguir mayúsculas");
        assert!(host.is_other_program(4));
        assert!(host.is_other_program(5));
        assert!(!host.is_other_program(6), "nombre desconocido");

        // Windows y macOS dan el nombre del archivo; los procesos de este mismo programa no son Electron.
        for electron in ["venus launcher.exe", "venus launcher", "venus launcher helper (gpu)", "electron.exe", "venus-launcher", "venus-launcher-6"] {
            assert!(!is_performance_name(electron), "{electron}");
        }
        for own in ["venus", "venus.exe", "venus-performance", "venus-performance.exe", "venus-performan", "venus-performance-0.1.0", "venus-0.1.0", "venus-0.1.0.exe"] {
            assert!(is_performance_name(own), "{own}");
        }
        let own_name = |_pid: u32| Some("Venus-Performan".to_string());
        assert!(Host { process_name: &own_name, ..fake_host(Path::new("/nadie")) }.is_other_program(7), "otra copia del modo Rendimiento no es el modo Calidad");
    }

    #[test]
    fn singleton_lock_counts_only_for_the_profile_root() {
        let tmp = TempDir::new("modes-singleton");
        let host = fake_host(tmp.path());
        fs::create_dir_all(&host.user_data).unwrap();
        let link = host.user_data.join(SINGLETON_LOCK);
        symlink(format!("mi-equipo-{ELECTRON_PID}"), &link).unwrap();

        let default_root = Paths::new(host.app_data.join(DEFAULT_ROOT_NAME));
        assert_eq!(quality_status_on(&default_root, &host).unwrap(), QualityStatus::Running { pid: ELECTRON_PID }, "raíz por defecto, aunque todavía no exista");
        fs::create_dir_all(default_root.root()).unwrap();
        assert_eq!(quality_status_on(&default_root, &host).unwrap(), QualityStatus::Running { pid: ELECTRON_PID });

        let elsewhere = data_root(&tmp);
        assert_eq!(quality_status_on(&elsewhere, &host).unwrap(), QualityStatus::NotRunning, "ese candado es de otra carpeta");

        // Con venus-location.json la raíz del perfil es la que dice `dataDir`, no la de por defecto.
        fs::write(host.user_data.join(LOCATION_FILE), json!({ "dataDir": elsewhere.root() }).to_string()).unwrap();
        assert_eq!(quality_status_on(&elsewhere, &host).unwrap(), QualityStatus::Running { pid: ELECTRON_PID });
        assert_eq!(quality_status_on(&default_root, &host).unwrap(), QualityStatus::NotRunning);
        let through_link = tmp.path().join("atajo");
        symlink(elsewhere.root(), &through_link).unwrap();
        assert_eq!(quality_status_on(&Paths::new(&through_link), &host).unwrap(), QualityStatus::Running { pid: ELECTRON_PID }, "la misma carpeta por un enlace");

        for ignored in [r#"{"dataDir": null}"#, r#"{"dataDir": ""}"#, "{ roto"] {
            fs::write(host.user_data.join(LOCATION_FILE), ignored).unwrap();
            assert_eq!(quality_status_on(&default_root, &host).unwrap(), QualityStatus::Running { pid: ELECTRON_PID }, "{ignored}");
        }

        let windows = Host { os: "windows", ..fake_host(tmp.path()) };
        assert_eq!(quality_status_on(&default_root, &windows).unwrap(), QualityStatus::NotRunning, "en Windows no existe ese enlace");
        let mac = Host { os: "macos", ..fake_host(tmp.path()) };
        assert_eq!(quality_status_on(&default_root, &mac).unwrap(), QualityStatus::Running { pid: ELECTRON_PID });
    }

    #[test]
    fn singleton_lock_with_a_dead_own_or_odd_target_is_ignored() {
        let tmp = TempDir::new("modes-singleton-viejo");
        let host = fake_host(tmp.path());
        fs::create_dir_all(&host.user_data).unwrap();
        let link = host.user_data.join(SINGLETON_LOCK);
        let root = Paths::new(host.app_data.join(DEFAULT_ROOT_NAME));
        assert_eq!(quality_status_on(&root, &host).unwrap(), QualityStatus::NotRunning, "sin enlace");
        for target in [format!("equipo-{DEAD_PID}"), format!("equipo-{OWN_PID}"), "sin_guion".to_string(), "equipo-abc".to_string(), "equipo-0".to_string(), "equipo-".to_string()] {
            symlink(&target, &link).unwrap();
            assert_eq!(quality_status_on(&root, &host).unwrap(), QualityStatus::NotRunning, "{target}");
            fs::remove_file(&link).unwrap();
        }
        // Un candado viejo cuyo PID el sistema ya le dio a otro programa: sin esto la ventana quedaba en "El modo
        // Calidad está abierto" con Reintentar sin efecto.
        symlink(format!("equipo-{OTHER_PROGRAM_PID}"), &link).unwrap();
        assert_eq!(quality_status_on(&root, &host).unwrap(), QualityStatus::NotRunning, "el PID es de otro programa");
        fs::remove_file(&link).unwrap();
        symlink(format!("equipo-{NAMELESS_PID}"), &link).unwrap();
        assert_eq!(quality_status_on(&root, &host).unwrap(), QualityStatus::Running { pid: NAMELESS_PID }, "sin nombre a la vista no se descarta");
        fs::remove_file(&link).unwrap();
        fs::write(&link, format!("equipo-{ELECTRON_PID}")).unwrap();
        assert_eq!(quality_status_on(&root, &host).unwrap(), QualityStatus::NotRunning, "un archivo común no es el candado");

        assert_eq!(singleton_pid(Path::new("/no/existe/SingletonLock")), None);
        fs::remove_file(&link).unwrap();
        symlink("equipo-con-guiones-4321", &link).unwrap();
        assert_eq!(singleton_pid(&link), Some(4321), "el PID va después del último guion");

        // El PID anotado en launchmode.json se mira primero y sin depender de la raíz.
        let elsewhere = data_root(&tmp);
        write_launch_mode(&elsewhere, &format!(r#"{{"quality": {{"pid": {NAMELESS_PID}}}}}"#));
        assert_eq!(quality_status_on(&elsewhere, &host).unwrap(), QualityStatus::Running { pid: NAMELESS_PID });
    }

    #[test]
    fn real_system_ignores_own_and_dead_pids() {
        let tmp = TempDir::new("modes-pid-real");
        let paths = data_root(&tmp);
        assert_eq!(quality_status(&paths).unwrap(), QualityStatus::NotRunning, "una raíz de pruebas no es la del perfil");
        for pid in [std::process::id(), DEAD_PID] {
            write_launch_mode(&paths, &format!(r#"{{"protocol": 1, "quality": {{"pid": {pid}}}}}"#));
            assert_eq!(quality_status(&paths).unwrap(), QualityStatus::NotRunning, "{pid}");
        }
    }

    #[test]
    fn wait_returns_as_soon_as_the_process_is_gone() {
        let checks = Cell::new(0);
        let dies_on_third_check = |_pid: u32| {
            checks.set(checks.get() + 1);
            checks.get() < 3
        };
        let started = Instant::now();
        let never = CancelFlag::new();
        assert!(wait_until_gone(&dies_on_third_check, ELECTRON_PID, Duration::from_secs(30), &never).unwrap());
        assert_eq!(checks.get(), 3);
        assert!(started.elapsed() >= POLL_INTERVAL * 2, "consulta cada 100 ms");
        assert!(started.elapsed() < Duration::from_secs(10));

        let started = Instant::now();
        assert!(!wait_until_gone(&|_pid| true, ELECTRON_PID, Duration::from_millis(250), &never).unwrap(), "sigue vivo al cumplirse el plazo");
        assert!(started.elapsed() >= Duration::from_millis(250));
        assert!(!wait_until_gone(&|_pid| true, ELECTRON_PID, Duration::ZERO, &never).unwrap());

        assert!(wait_for_exit(DEAD_PID, Duration::from_secs(30), &CancelFlag::new()).unwrap(), "un proceso que no existe ya terminó");
        assert!(!wait_for_exit(std::process::id(), Duration::from_millis(120), &CancelFlag::new()).unwrap());

        // Cancelar corta la espera sin llegar al plazo (el programa se está cerrando).
        let cancel = CancelFlag::new();
        let trigger = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            trigger.cancel();
        });
        let started = Instant::now();
        assert_eq!(wait_for_exit(std::process::id(), Duration::from_secs(30), &cancel).unwrap_err().code, ErrorCode::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        canceller.join().unwrap();
    }

    // ----- Ubicar el ejecutable -----------------------------------------------------------------------------

    /// Raíz con un launchmode.json que anota `exec` (y `args`) con el protocolo dado.
    fn root_noting(tmp: &TempDir, protocol: u32, exec: &Path, args: &[&str]) -> Paths {
        let paths = data_root(tmp);
        write_launch_mode(&paths, &json!({ "protocol": protocol, "quality": { "exec": exec, "args": args } }).to_string());
        paths
    }

    #[test]
    fn find_quality_follows_the_documented_order() {
        let tmp = TempDir::new("modes-buscar");
        let from_argument = touch(&tmp.path().join("arg").join("electron"));
        let from_file = touch(&tmp.path().join("archivo").join("Venus.AppImage"));
        let app_dir = tmp.path().join("app");
        let exe = touch(&app_dir.join("resources").join("perf").join("venus-performance"));
        let sibling = touch(&app_dir.join("venus-launcher"));
        let appimage = touch(&tmp.path().join("montado").join("Venus-Launcher.AppImage"));
        let paths = root_noting(&tmp, 1, &from_file, &["/proyecto"]);
        let host = Host { exe: Some(exe.clone()), appimage: Some(appimage.to_string_lossy().into_owned()), ..fake_host(tmp.path()) };

        let args = HandoverArgs { quality_exec: Some(from_argument.clone()), quality_args: vec!["/app-dev".into(), "--otro".into()], ..HandoverArgs::default() };
        let found = find_quality_on(&paths, &args, &host).unwrap();
        assert_eq!(found, QualityTarget { exec: from_argument.clone(), args: vec!["/app-dev".into(), "--otro".into()], source: QualitySource::Argument });

        let stale_args = HandoverArgs { quality_exec: Some(tmp.path().join("ya-no-existe")), quality_args: vec!["/app-dev".into()], ..HandoverArgs::default() };
        let found = find_quality_on(&paths, &stale_args, &host).unwrap();
        assert_eq!(found, QualityTarget { exec: from_file.clone(), args: vec!["/proyecto".into()], source: QualitySource::LaunchModeFile }, "los argumentos van con su ejecutable");
        assert_eq!(find_quality_on(&paths, &HandoverArgs::default(), &host).unwrap().source, QualitySource::LaunchModeFile);

        fs::remove_file(&from_file).unwrap();
        let found = find_quality_on(&paths, &HandoverArgs::default(), &host).unwrap();
        assert_eq!(found, QualityTarget { exec: sibling.clone(), args: Vec::new(), source: QualitySource::Sibling });

        fs::remove_file(&sibling).unwrap();
        let found = find_quality_on(&paths, &HandoverArgs::default(), &host).unwrap();
        assert_eq!(found, QualityTarget { exec: appimage.clone(), args: Vec::new(), source: QualitySource::AppImageEnv });

        fs::remove_file(&appimage).unwrap();
        let missing = find_quality_on(&paths, &HandoverArgs::default(), &host).unwrap_err();
        assert_eq!(missing.code, ErrorCode::QualityNotFound);
        let nothing = Host { exe: None, appimage: Some(String::new()), ..fake_host(tmp.path()) };
        assert_eq!(find_quality_on(&Paths::new(tmp.path().join("sin-datos")), &HandoverArgs::default(), &nothing).unwrap_err().code, ErrorCode::QualityNotFound);
    }

    #[test]
    fn find_quality_wants_a_file_not_a_folder() {
        let tmp = TempDir::new("modes-buscar-carpeta");
        let folder = tmp.path().join("carpeta");
        fs::create_dir_all(&folder).unwrap();
        let paths = root_noting(&tmp, 1, &folder, &[]);
        let host = Host { appimage: Some(folder.to_string_lossy().into_owned()), ..fake_host(tmp.path()) };
        let args = HandoverArgs { quality_exec: Some(folder.clone()), ..HandoverArgs::default() };
        assert_eq!(find_quality_on(&paths, &args, &host).unwrap_err().code, ErrorCode::QualityNotFound);
    }

    #[test]
    fn find_quality_skips_what_does_not_apply_to_the_system() {
        let tmp = TempDir::new("modes-buscar-sistema");
        let noted = touch(&tmp.path().join("anotado").join("Venus Launcher"));
        let appimage = touch(&tmp.path().join("Venus.AppImage"));
        let paths = root_noting(&tmp, 1, &noted, &[]);
        let with_appimage = |os: &'static str| Host { os, appimage: Some(appimage.to_string_lossy().into_owned()), ..fake_host(tmp.path()) };

        assert_eq!(find_quality_on(&paths, &HandoverArgs::default(), &with_appimage("windows")).unwrap().source, QualitySource::LaunchModeFile);
        // macOS: la ruta guardada no sirve (App Translocation) y `APPIMAGE` es solo de Linux.
        assert_eq!(find_quality_on(&paths, &HandoverArgs::default(), &with_appimage("macos")).unwrap_err().code, ErrorCode::QualityNotFound);
        let args = HandoverArgs { quality_exec: Some(noted.clone()), ..HandoverArgs::default() };
        assert_eq!(find_quality_on(&paths, &args, &with_appimage("macos")).unwrap().source, QualitySource::Argument);

        fs::remove_file(&noted).unwrap();
        assert_eq!(find_quality_on(&paths, &HandoverArgs::default(), &with_appimage("windows")).unwrap_err().code, ErrorCode::QualityNotFound);
        assert_eq!(find_quality_on(&paths, &HandoverArgs::default(), &with_appimage("linux")).unwrap().source, QualitySource::AppImageEnv);
    }

    #[test]
    fn find_quality_ignores_a_section_written_with_a_newer_protocol() {
        let tmp = TempDir::new("modes-buscar-protocolo");
        let noted = touch(&tmp.path().join("anotado").join("venus-launcher"));
        let paths = root_noting(&tmp, PROTOCOL_VERSION + 1, &noted, &[]);
        let host = fake_host(tmp.path());
        assert_eq!(find_quality_on(&paths, &HandoverArgs::default(), &host).unwrap_err().code, ErrorCode::QualityNotFound);
        let args = HandoverArgs { quality_exec: Some(noted.clone()), ..HandoverArgs::default() };
        assert_eq!(find_quality_on(&paths, &args, &host).unwrap().source, QualitySource::Argument, "lo que pasó ese mismo Electron sí vale");
    }

    #[test]
    fn sibling_path_per_system() {
        let linux = sibling_quality(Path::new("/opt/Venus Launcher/resources/perf/venus-performance"), "linux");
        assert_eq!(linux, Some(PathBuf::from("/opt/Venus Launcher/venus-launcher")));
        let windows = sibling_quality(Path::new("/c/Venus Launcher/resources/perf/venus-performance.exe"), "windows");
        assert_eq!(windows, Some(PathBuf::from("/c/Venus Launcher/Venus Launcher.exe")));
        let mac = sibling_quality(Path::new("/Applications/Venus Launcher.app/Contents/Resources/perf/venus"), "macos");
        assert_eq!(mac, Some(PathBuf::from("/Applications/Venus Launcher.app/Contents/MacOS/Venus Launcher")));
        assert_eq!(sibling_quality(Path::new("/venus"), "linux"), None, "sin dos carpetas por encima");
    }

    // ----- Arrancar el modo Calidad -------------------------------------------------------------------------

    fn command_line(command: &Command) -> Vec<String> {
        std::iter::once(command.get_program()).chain(command.get_args()).map(|part| part.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn handover_command_line_and_environment() {
        let tmp = TempDir::new("modes-traspaso");
        let host = fake_host(tmp.path());
        let paths = Paths::new("/datos/venus");
        let installed = QualityTarget { exec: PathBuf::from("/opt/Venus Launcher/venus-launcher"), args: Vec::new(), source: QualitySource::Sibling };
        let command = quality_command(&paths, &installed, &[], 777, &host);
        assert_eq!(command_line(&command), ["/opt/Venus Launcher/venus-launcher", "--quality", "--wait-pid=777"]);
        let envs: Vec<_> = command.get_envs().collect();
        assert_eq!(envs, [(OsStr::new("VENUS_DATA_DIR"), Some(OsStr::new("/datos/venus")))], "una raíz que Electron no resolvería solo viaja en la variable");

        let dev = QualityTarget { exec: PathBuf::from("/proyecto/node_modules/electron/dist/electron"), args: vec!["/proyecto".into()], source: QualitySource::Argument };
        let command = quality_command(&paths, &dev, &["--perf-failed"], 777, &host);
        assert_eq!(command_line(&command), ["/proyecto/node_modules/electron/dist/electron", "/proyecto", "--quality", "--wait-pid=777", "--perf-failed"]);
    }

    /// Con la raíz que el perfil de Electron resuelve solo, `VENUS_DATA_DIR` no viaja (y si este proceso la heredó,
    /// se quita): así «Cambiar carpeta de datos» + reiniciar funciona en un modo Calidad abierto desde acá.
    #[test]
    fn the_data_dir_variable_only_travels_when_electron_would_resolve_another_root() {
        let tmp = TempDir::new("modes-traspaso-raiz");
        let host = fake_host(tmp.path());
        let target = QualityTarget { exec: PathBuf::from("/opt/Venus Launcher/venus-launcher"), args: Vec::new(), source: QualitySource::Sibling };
        let removed = [(OsStr::new("VENUS_DATA_DIR"), None)];

        let default_root = Paths::new(host.app_data.join(DEFAULT_ROOT_NAME));
        assert_eq!(quality_command(&default_root, &target, &[], 1, &host).get_envs().collect::<Vec<_>>(), removed, "raíz por defecto");

        // La carpeta elegida en Ajustes (venus-location.json) también la resuelve Electron por su cuenta.
        let chosen = data_root(&tmp);
        fs::create_dir_all(&host.user_data).unwrap();
        fs::write(host.user_data.join(LOCATION_FILE), json!({ "dataDir": chosen.root() }).to_string()).unwrap();
        assert_eq!(quality_command(&chosen, &target, &[], 1, &host).get_envs().collect::<Vec<_>>(), removed);
        let envs: Vec<_> = quality_command(&default_root, &target, &[], 1, &host).get_envs().map(|(name, value)| (name.to_owned(), value.map(OsStr::to_owned))).collect();
        assert_eq!(envs, [(OsStr::new("VENUS_DATA_DIR").to_owned(), Some(default_root.root().as_os_str().to_owned()))], "ahora la de por defecto es otra raíz: viaja");
    }

    #[test]
    fn handover_on_macos_goes_through_open() {
        let paths = Paths::new("/datos/venus");
        let bundled = QualityTarget { exec: PathBuf::from("/Applications/Venus Launcher.app/Contents/MacOS/Venus Launcher"), args: Vec::new(), source: QualitySource::Sibling };
        let mac = Host { os: "macos", ..fake_host(Path::new("/nadie")) };
        let linux = fake_host(Path::new("/nadie"));
        let command = quality_command(&paths, &bundled, &["--perf-failed"], 42, &mac);
        assert_eq!(command_line(&command), ["open", "-n", "/Applications/Venus Launcher.app", "--args", "--quality", "--wait-pid=42", "--perf-failed"]);
        assert_eq!(command.get_envs().count(), 1, "VENUS_DATA_DIR viaja con `open`");

        let loose = QualityTarget { exec: PathBuf::from("/Users/u/electron/Electron"), args: vec!["/proyecto".into()], source: QualitySource::Argument };
        assert_eq!(command_line(&quality_command(&paths, &loose, &[], 42, &mac)), ["/Users/u/electron/Electron", "/proyecto", "--quality", "--wait-pid=42"]);
        assert_eq!(command_line(&quality_command(&paths, &bundled, &[], 42, &linux))[0], "/Applications/Venus Launcher.app/Contents/MacOS/Venus Launcher", "fuera de macOS no hay `open`");
        assert_eq!(app_bundle(Path::new("/a/Venus Launcher.app/Contents/Frameworks/Ayudante.app/Contents/MacOS/x")), Some(Path::new("/a/Venus Launcher.app/Contents/Frameworks/Ayudante.app")));
    }

    #[test]
    fn start_quality_reports_a_program_that_cannot_run() {
        let tmp = TempDir::new("modes-arranque-falla");
        let paths = data_root(&tmp);
        let target = QualityTarget { exec: tmp.path().join("no-existe").join("venus-launcher"), args: Vec::new(), source: QualitySource::Argument };
        let err = start_quality(&paths, &target, &[]).unwrap_err();
        assert_eq!(err.code, ErrorCode::Spawn);
        assert!(err.detail.is_some_and(|detail| detail.contains("venus-launcher")));
        assert!(!paths.data(LAUNCHMODE_FILE).exists(), "arrancar no escribe nada");
    }

    /// Arranque real con un guion de `sh` en el lugar de Electron: anota su entorno y sus argumentos y termina.
    #[test]
    fn start_quality_spawns_detached_with_the_data_dir() {
        let tmp = TempDir::new("modes-arranque");
        let paths = data_root(&tmp);
        let script = tmp.path().join("falso-electron.sh");
        let report = tmp.path().join("informe.txt");
        fs::write(&script, "out=\"$1\"; shift\n{ printf '%s\\n' \"$VENUS_DATA_DIR\" \"$@\"; ps -o pgid= -p $$ | tr -d ' '; echo $$; } > \"$out.tmp\"\nmv \"$out.tmp\" \"$out\"\n").unwrap();
        let target = QualityTarget { exec: PathBuf::from("/bin/sh"), args: vec![script.to_string_lossy().into_owned(), report.to_string_lossy().into_owned()], source: QualitySource::Argument };
        start_quality(&paths, &target, &["--perf-failed"]).unwrap();

        let deadline = Instant::now() + Duration::from_secs(30);
        while !report.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let text = fs::read_to_string(&report).expect("el proceso lanzado no dejó su informe");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[..4], [&*paths.root().to_string_lossy(), "--quality", &*format!("--wait-pid={}", std::process::id()), "--perf-failed"]);
        assert_eq!(lines[4], lines[5], "grupo de procesos propio: el hijo es su líder");
    }
}
