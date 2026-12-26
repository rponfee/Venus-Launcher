//! Tipos compartidos por todos los módulos del núcleo.
//!
//! Este archivo es el contrato entre módulos: cada módulo depende solo de `model`, `jsonio`, `paths` (y de los
//! auxiliares terminados `rules`, `instances` y `osproc`), y se comunica con los demás con estos tipos.
//! Quien implementa un módulo NO cambia este archivo; si falta algo, se pide al arquitecto.
//!
//! Convenciones:
//! - Tiempos en milisegundos desde la época Unix (`i64`), como `Date.now()` de JavaScript.
//! - Memoria en MB (`u32`); 0 significa "sin dato" (equivale a un valor falsy en el código de Electron).
//! - Las rutas dentro de `argv` van como `String` (igual que en Electron); las demás como `PathBuf`.
//! - Ningún tipo de este archivo imprime un token: ver [`Secret`], [`GameSession`] y [`LaunchPlan`].

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::paths::Paths;

/// Versión del protocolo entre los dos modos (docs/protocolo-modos.md).
pub const PROTOCOL_VERSION: u32 = 1;
/// Valor de `${launcher_name}` (launch.js:178).
pub const LAUNCHER_NAME: &str = "venus-launcher";
/// Valor de `${version_type}` (launch.js:173).
pub const VERSION_TYPE: &str = "Venus Launcher";
/// Margen para renovar una sesión de Microsoft antes de que venza (accounts.js:38).
pub const SESSION_REFRESH_MARGIN_MS: i64 = 10 * 60 * 1000;

/// Milisegundos desde la época Unix, como `Date.now()`.
pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------------------------
// Errores
// ---------------------------------------------------------------------------------------------------------------

/// Código estable de error. Los front-ends traducen por código; `Error::message` es el texto en español.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// Error de entrada/salida.
    Io,
    /// El archivo o la carpeta no existe.
    NotFound,
    /// El archivo existe pero no se pudo interpretar como JSON; no se pisa.
    CorruptFile,
    /// Datos con una forma que no se esperaba (JSON válido pero inútil).
    InvalidData,
    /// Argumentos de línea de comandos incorrectos.
    Usage,
    /// No existe la instancia pedida.
    InstanceNotFound,
    /// La instancia hay que instalarla o repararla en el modo Calidad.
    NeedsQuality,
    /// Falta el JSON de una versión de la cadena `inheritsFrom`.
    VersionMissing,
    /// La cadena `inheritsFrom` supera el máximo.
    InheritanceTooDeep,
    /// Falta una librería que no tiene de dónde bajarse.
    LibraryMissing,
    /// Falta el .jar del cliente y el JSON no trae de dónde bajarlo.
    ClientJarMissing,
    /// Faltan archivos y no se permite bajarlos ahora: el modo sin conexión está activado o es fuera del horario
    /// de las descargas programadas.
    Offline,
    /// Falló una descarga después de los reintentos.
    Download,
    /// Un archivo no coincide con el tamaño o el hash esperado.
    Verify,
    /// No hay ningún Java instalado que sirva para la versión.
    JavaMissing,
    /// El Java elegido no arranca o no informa su versión.
    JavaBroken,
    /// No hay cuentas.
    NoAccount,
    /// La cuenta necesita iniciar sesión de nuevo (solo se puede en el modo Calidad).
    SessionExpired,
    /// El ejecutable de Electron no tiene el ayudante `--venus-auth` o no respondió con el formato esperado.
    HelperUnavailable,
    /// El ayudante no terminó a tiempo.
    HelperTimeout,
    /// El ayudante respondió con un error; `Error::detail` trae su `code`.
    AuthFailed,
    /// La instancia ya está en ejecución.
    AlreadyRunning,
    /// Hay una partida abierta y la operación (cambiar de modo, cerrar) no se puede hacer.
    GameRunning,
    /// El modo Calidad está abierto sobre la misma carpeta de datos.
    QualityRunning,
    /// Ya hay otra copia del modo Rendimiento con el candado tomado.
    LockBusy,
    /// No se encontró el ejecutable del modo Calidad.
    QualityNotFound,
    /// No se pudo iniciar un proceso.
    Spawn,
    /// El usuario canceló la operación.
    Cancelled,
}

impl ErrorCode {
    /// Identificador estable (camelCase, como los `code` del lado Electron) para registros y salida de la CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Io => "io",
            ErrorCode::NotFound => "notFound",
            ErrorCode::CorruptFile => "corruptFile",
            ErrorCode::InvalidData => "invalidData",
            ErrorCode::Usage => "usage",
            ErrorCode::InstanceNotFound => "instanceNotFound",
            ErrorCode::NeedsQuality => "needsQuality",
            ErrorCode::VersionMissing => "versionMissing",
            ErrorCode::InheritanceTooDeep => "inheritanceTooDeep",
            ErrorCode::LibraryMissing => "libraryMissing",
            ErrorCode::ClientJarMissing => "clientJarMissing",
            ErrorCode::Offline => "offline",
            ErrorCode::Download => "download",
            ErrorCode::Verify => "verify",
            ErrorCode::JavaMissing => "javaMissing",
            ErrorCode::JavaBroken => "javaBroken",
            ErrorCode::NoAccount => "noAccount",
            ErrorCode::SessionExpired => "sessionExpired",
            ErrorCode::HelperUnavailable => "helperUnavailable",
            ErrorCode::HelperTimeout => "helperTimeout",
            ErrorCode::AuthFailed => "authFailed",
            ErrorCode::AlreadyRunning => "alreadyRunning",
            ErrorCode::GameRunning => "gameRunning",
            ErrorCode::QualityRunning => "qualityRunning",
            ErrorCode::LockBusy => "lockBusy",
            ErrorCode::QualityNotFound => "qualityNotFound",
            ErrorCode::Spawn => "spawn",
            ErrorCode::Cancelled => "cancelled",
        }
    }
}

/// Error del núcleo. `message` es texto para el usuario en español y nunca contiene tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    /// Dato técnico sin secretos: el `code` que devolvió el ayudante, una ruta, el nombre de una librería.
    pub detail: Option<String>,
}

/// Resultado de cualquier operación del núcleo.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Error { code, message: message.into(), detail: None }
    }

    /// Agrega el dato técnico (ver [`Error::detail`]).
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Error de entrada/salida con contexto ("leer <ruta>"). `NotFound` del sistema pasa a [`ErrorCode::NotFound`].
    pub fn io(context: impl AsRef<str>, err: &std::io::Error) -> Self {
        let code = if err.kind() == std::io::ErrorKind::NotFound { ErrorCode::NotFound } else { ErrorCode::Io };
        Error::new(code, format!("{}: {}", context.as_ref(), err))
    }

    /// Verdadero si lo que corresponde ofrecer es "Abrir el modo Calidad" (instalar, reparar o iniciar sesión).
    pub fn needs_quality(&self) -> bool {
        matches!(
            self.code,
            ErrorCode::NeedsQuality
                | ErrorCode::VersionMissing
                | ErrorCode::LibraryMissing
                | ErrorCode::ClientJarMissing
                | ErrorCode::JavaMissing
                | ErrorCode::SessionExpired
                | ErrorCode::HelperUnavailable
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

// ---------------------------------------------------------------------------------------------------------------
// Secretos
// ---------------------------------------------------------------------------------------------------------------

/// Texto que no se debe mostrar: el token de acceso de Minecraft.
/// No implementa `Display`, su `Debug` no muestra el contenido y la memoria se pone a cero al soltarlo.
/// Solo vive en RAM: nunca se escribe a disco, a un log ni a una variable de entorno.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    /// El valor real. Usarlo solo para armar el `argv` de Java.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Verdadero si vale la pena tacharlo en una salida: los tokens de relleno ("0") no son secretos.
    pub fn is_sensitive(&self) -> bool {
        self.0.len() >= 8
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Pone a cero el contenido de una cadena sin que el compilador pueda eliminar la escritura.
pub fn wipe(text: &mut String) {
    // SAFETY: escribir ceros deja la cadena como UTF-8 válido (todos los bytes son NUL).
    wipe_bytes(unsafe { text.as_bytes_mut() });
    text.clear();
}

/// Como [`wipe`], para un búfer de bytes (salidas de otros programas, que pueden no ser UTF-8).
pub fn wipe_bytes(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` es una referencia válida y alineada a un byte del búfer.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

/// Texto que reemplaza a un secreto en las salidas.
pub const REDACTED: &str = "<oculto>";

// ---------------------------------------------------------------------------------------------------------------
// Equipo
// ---------------------------------------------------------------------------------------------------------------

/// El sistema donde corre el launcher, con los nombres que usan los JSON de versión (rules.js:8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// `windows`, `osx` o `linux` (util.js:7).
    pub os_name: String,
    /// Arquitectura con los nombres de Node: `x64`, `ia32`, `arm64`, `arm`...
    pub arch: String,
    /// `os.release()` de Node: la versión del kernel (Linux y macOS) o `10.0.19045` (Windows).
    pub os_version: String,
}

impl Host {
    /// Separador del classpath (util.js:8).
    pub fn classpath_separator(&self) -> &'static str {
        if self.os_name == "windows" {
            ";"
        } else {
            ":"
        }
    }

    /// Valor de `${arch}` en los clasificadores de nativos: `32` solo en ia32 (minecraft.js:217).
    pub fn arch_bits(&self) -> &'static str {
        if self.arch == "ia32" {
            "32"
        } else {
            "64"
        }
    }
}

/// Memoria y procesadores del equipo, como los ve Node (`os.totalmem()`, `os.freemem()`, `os.cpus().length`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemInfo {
    pub total_bytes: u64,
    /// RAM disponible ahora (`MemAvailable` en Linux, igual que libuv). `None` si no se pudo leer.
    pub free_bytes: Option<u64>,
    /// Procesadores lógicos; nunca 0.
    pub cpus: u32,
}

impl SystemInfo {
    /// `os.totalmem() / 1048576` (con decimales, como en perf/memory.js).
    pub fn total_mb(&self) -> f64 {
        self.total_bytes as f64 / 1_048_576.0
    }

    pub fn free_mb(&self) -> Option<f64> {
        self.free_bytes.map(|b| b as f64 / 1_048_576.0)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ajustes (subconjunto de data/settings.json que importa para lanzar)
// ---------------------------------------------------------------------------------------------------------------

/// `{min, max}` en MB. 0 = sin dato.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryMb {
    pub min: u32,
    pub max: u32,
}

/// `settings.memoryMode`: cualquier valor distinto de `"manual"` es automático (perf.js:131).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryMode {
    Auto,
    Manual,
}

/// `settings.window` o `instance.window`: 0×0 = sin resolución propia.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowSettings {
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
}

impl WindowSettings {
    /// `has_custom_resolution` de launch.js:152.
    pub fn has_custom_resolution(&self) -> bool {
        self.width > 0 && self.height > 0
    }
}

/// `settings.priority` (game.js:67-72).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Low,
    Normal,
    Above,
    High,
}

impl Priority {
    /// Valor desconocido = `Normal`.
    pub fn from_name(name: &str) -> Self {
        match name {
            "low" => Priority::Low,
            "above" => Priority::Above,
            "high" => Priority::High,
            _ => Priority::Normal,
        }
    }
}

/// `settings.afterLaunch` (main.js:285-303).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterLaunch {
    Keep,
    Minimize,
    Hide,
}

impl AfterLaunch {
    /// Valor desconocido = `Keep` (Electron no hace nada con un valor que no conoce). `performance` es "pasar al modo
    /// Rendimiento al jugar": acá ya se está en ese modo, así que la ventana se oculta, que es lo que más memoria libera.
    pub fn from_name(name: &str) -> Self {
        match name {
            "minimize" => AfterLaunch::Minimize,
            "hide" | "performance" => AfterLaunch::Hide,
            _ => AfterLaunch::Keep,
        }
    }
}

/// Franja horaria de las descargas programadas (`settings.downloads.schedule`, downloadschedule/window.js), en
/// minutos desde la medianoche de la hora local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadWindow {
    pub from: u16,
    pub to: u16,
}

impl DownloadWindow {
    /// `inWindow` de window.js:39-45: `[from, to)`; cruza la medianoche si `to < from` y es todo el día si son iguales.
    pub fn contains(&self, minute_of_day: u16) -> bool {
        match self.from.cmp(&self.to) {
            std::cmp::Ordering::Equal => true,
            std::cmp::Ordering::Less => minute_of_day >= self.from && minute_of_day < self.to,
            std::cmp::Ordering::Greater => minute_of_day >= self.from || minute_of_day < self.to,
        }
    }

    /// `HH:MM` de un extremo de la franja, para los mensajes.
    pub fn clock(minute_of_day: u16) -> String {
        format!("{:02}:{:02}", minute_of_day / 60 % 24, minute_of_day % 60)
    }
}

/// `settings.downloads` ya normalizado (http.js:44-56).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DownloadSettings {
    /// Límite en KB/s; 0 = sin límite.
    pub max_kbps: u32,
    /// Descargas a la vez; 0 = automático (lo decide quien descarga).
    pub concurrency: u32,
    /// Modo sin conexión: no se baja nada.
    pub offline: bool,
    /// Descargas programadas activadas: solo se baja dentro de esta franja. `None` = a cualquier hora.
    pub schedule: Option<DownloadWindow>,
}

/// Vista de solo lectura de `data/settings.json` con los valores por defecto ya aplicados (settings.js:21-72).
/// El modo Rendimiento nunca escribe ese archivo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSettings {
    /// Código de idioma de la interfaz; `None` = todavía no se eligió (se usa `es`).
    pub language: Option<String>,
    pub memory: MemoryMb,
    pub memory_mode: MemoryMode,
    /// `auto`, `aikar`, `zgc`, `g1` o `none`; otro valor se trata como `auto` (launch.js:89-102).
    pub jvm_preset: String,
    /// Argumentos de JVM del usuario, sin partir.
    pub jvm_args: String,
    pub priority: Priority,
    pub window: WindowSettings,
    pub after_launch: AfterLaunch,
    pub selected_instance: Option<String>,
    pub downloads: DownloadSettings,
}

// ---------------------------------------------------------------------------------------------------------------
// Instancias
// ---------------------------------------------------------------------------------------------------------------

/// Tipo de loader de una instancia (instances.js:35).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoaderKind {
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
    Optifine,
    LegacyFabric,
    Babric,
    /// Un valor que este programa no conoce.
    Other,
}

impl LoaderKind {
    /// Cadena vacía = vanilla.
    pub fn from_name(name: &str) -> Self {
        match name {
            "" | "vanilla" => LoaderKind::Vanilla,
            "fabric" => LoaderKind::Fabric,
            "quilt" => LoaderKind::Quilt,
            "forge" => LoaderKind::Forge,
            "neoforge" => LoaderKind::NeoForge,
            "optifine" => LoaderKind::Optifine,
            "legacyfabric" => LoaderKind::LegacyFabric,
            "babric" => LoaderKind::Babric,
            _ => LoaderKind::Other,
        }
    }

    /// Loaders que el modo Rendimiento lanza en el MVP.
    pub fn in_mvp(self) -> bool {
        matches!(self, LoaderKind::Vanilla | LoaderKind::Fabric | LoaderKind::Quilt | LoaderKind::Forge | LoaderKind::NeoForge)
    }
}

/// `instance.memory` (`custom` es la clave `override` del JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InstanceMemory {
    pub custom: bool,
    pub min: u32,
    pub max: u32,
}

/// `instance.java`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JavaPrefs {
    /// Ruta del ejecutable elegido a mano; vacía = automático.
    pub path: String,
    /// Argumentos de JVM de la instancia, sin partir.
    pub args: String,
    /// Preset de GC propio de la instancia (lo agrega el módulo perf); `None` = el de los ajustes.
    pub preset: Option<String>,
}

/// `instance.window` (`custom` es la clave `override` del JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InstanceWindow {
    pub custom: bool,
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
}

impl InstanceWindow {
    pub fn as_settings(&self) -> WindowSettings {
        WindowSettings { width: self.width, height: self.height, fullscreen: self.fullscreen }
    }
}

/// Una instancia tal como la guarda Electron en `instances/<id>/venus-instance.json` (instances.js:269-294).
/// Es una vista de solo lectura: para modificar el archivo se parchea el JSON con `jsonio::patch`, que conserva
/// las claves que este tipo no conoce.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Instance {
    /// Nombre de la carpeta (manda sobre el `id` del archivo, instances.js:128).
    pub id: String,
    /// Carpeta de la instancia: es el `gameDir` y el directorio de trabajo del juego.
    pub dir: PathBuf,
    pub name: String,
    pub mc_version: String,
    /// Texto tal cual del archivo (`fabric`, `vanilla`...); ver [`Instance::loader_kind`].
    pub loader: String,
    /// `latest` hasta que se instala; después la versión concreta.
    pub loader_version: String,
    /// `iris` = Fabric + Iris; `None` en el resto.
    pub preset: Option<String>,
    /// Id de `versions/<id>/<id>.json`; `None` si todavía no se instaló.
    pub version_id: Option<String>,
    pub installed: bool,
    /// URL http(s) del icono, si tiene.
    pub icon: Option<String>,
    pub group: Option<String>,
    pub memory: InstanceMemory,
    pub java: JavaPrefs,
    pub window: InstanceWindow,
    pub created: i64,
    /// 0 = nunca se jugó.
    pub last_played: i64,
    /// Milisegundos jugados en total.
    pub playtime: i64,
    pub launches: i64,
    pub favorite: bool,
    pub tags: Vec<String>,
    /// Nombre del archivo de portada dentro de la carpeta (`cover.png`), si tiene.
    pub cover: Option<String>,
    /// Verdadero si la instancia salió de un modpack (`modrinth.pack` o `pack`): pide más memoria (perf/memory.js:98).
    pub from_pack: bool,
}

impl Instance {
    pub fn loader_kind(&self) -> LoaderKind {
        LoaderKind::from_name(&self.loader)
    }

    /// Loader que se anota en las estadísticas: `preset || loader` (game.js:252).
    pub fn stats_loader(&self) -> &str {
        match self.preset.as_deref() {
            Some(p) if !p.is_empty() => p,
            _ => &self.loader,
        }
    }
}

/// Por qué una instancia no se puede lanzar desde el modo Rendimiento.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedsQualityReason {
    /// `installed` es falso o no tiene `versionId`: hay que instalarla.
    NotInstalled,
    /// Falta `versions/<versionId>/<versionId>.json`.
    MissingVersionJson,
    /// Loader fuera del MVP (optifine, legacyfabric, babric u otro).
    UnsupportedLoader(String),
    /// El control parental de Electron está activado (`data/family.json`): sus límites de horas y de horario solo
    /// los aplica el modo Calidad.
    ParentalControl,
}

impl NeedsQualityReason {
    /// Texto para el usuario.
    pub fn message(&self) -> String {
        match self {
            NeedsQualityReason::NotInstalled => "La instancia todavía no está instalada. Abrila una vez en el modo Calidad.".into(),
            NeedsQualityReason::MissingVersionJson => "Faltan archivos de la versión. Reparala en el modo Calidad.".into(),
            NeedsQualityReason::UnsupportedLoader(loader) => format!("El modo Rendimiento todavía no lanza instancias de «{loader}». Usá el modo Calidad."),
            NeedsQualityReason::ParentalControl => "El control parental está activado. Jugá desde el modo Calidad.".into(),
        }
    }
}

/// Si una instancia se puede lanzar acá o hay que derivarla al modo Calidad.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Playability {
    Ready,
    NeedsQuality(NeedsQualityReason),
}

/// Marcador de arranque rápido de Electron, `<instancia>/.venus/prepared.json` (instances.js:386-425).
/// El modo Rendimiento solo lo lee (para reutilizar `java_path`); nunca lo escribe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMarker {
    pub version_id: String,
    /// sha1 de `"<id>\n<texto crudo>\n"` de cada JSON de la cadena, de hijo a raíz.
    pub hash: String,
    pub verified_at: i64,
    /// Ruta absoluta del Java automático usado la última vez.
    pub java_path: Option<String>,
    pub java_component: Option<String>,
    pub java_arch: Option<String>,
}

impl PreparedMarker {
    /// Vigencia del marcador: 7 días (instances.js:33).
    pub const MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

    /// `preparedFresh` de instances.js:406-416: misma versión, menos de 7 días y no viene "del futuro".
    pub fn is_fresh(&self, version_id: &str, now: i64) -> bool {
        self.version_id == version_id && self.verified_at <= now + 60_000 && now - self.verified_at < Self::MAX_AGE_MS
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Cuentas
// ---------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountKind {
    Offline,
    Msa,
}

impl AccountKind {
    /// `user_type` del juego (launch.js:172).
    pub fn user_type(self) -> &'static str {
        match self {
            AccountKind::Msa => "msa",
            AccountKind::Offline => "legacy",
        }
    }
}

/// Por qué una cuenta de Microsoft no se puede usar sin pasar por el modo Calidad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountIssue {
    /// `needsLogin` es verdadero.
    NeedsLogin,
    /// Los secretos tienen prefijo `mem:`: viven solo en la memoria del Electron que inició sesión.
    SecretInMemory,
    /// No hay `refresh` guardado.
    NoRefreshToken,
}

/// Estado de una cuenta, deducido sin descifrar nada (solo se miran prefijos y banderas).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountState {
    Ready,
    NeedsQuality(AccountIssue),
}

/// Lo que se puede mostrar de una cuenta de `data/accounts.json`. Nunca contiene `refresh` ni `token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSummary {
    /// `offline-<uuid>` o `msa-<uuid>`.
    pub id: String,
    pub kind: AccountKind,
    pub name: String,
    /// 32 hexadecimales sin guiones.
    pub uuid: String,
    pub added_at: i64,
    /// Vencimiento del token de Minecraft guardado (solo cuentas Microsoft).
    pub expires_at: Option<i64>,
    pub xuid: Option<String>,
    pub state: AccountState,
}

/// `data/accounts.json` en forma segura: cuentas, cuál está activa y el `clientId` del launcher.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccountsView {
    pub accounts: Vec<AccountSummary>,
    /// Índice en `accounts` de la cuenta activa: `selected` si existe, si no la primera (accounts.js:104).
    pub active: Option<usize>,
    /// `clientId` de la raíz del archivo. Si falta, al juego se le pasa `"0"` (launch.js:170).
    pub client_id: Option<String>,
}

impl AccountsView {
    pub fn active_account(&self) -> Option<&AccountSummary> {
        self.active.and_then(|i| self.accounts.get(i))
    }
}

/// Sesión lista para lanzar el juego: lo que devuelve `accounts.getLaunchAccount` (accounts.js:426, 447-450).
/// `Debug` no muestra el token (ver [`Secret`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameSession {
    pub kind: AccountKind,
    /// Id de la cuenta en accounts.json.
    pub account_id: String,
    pub name: String,
    /// 32 hexadecimales sin guiones, tal cual va a `${auth_uuid}`.
    pub uuid: String,
    /// `"0"` en cuentas sin conexión.
    pub access_token: Secret,
    /// `"0"` si accounts.json no trae `clientId`.
    pub client_id: String,
    /// `"0"` si no se conoce.
    pub xuid: String,
    /// Vencimiento del token (solo Microsoft); `None` = no vence.
    pub expires_at: Option<i64>,
}

impl GameSession {
    /// Cuenta sin conexión: no necesita red ni Electron.
    pub fn offline(account_id: &str, name: &str, uuid: &str, client_id: Option<&str>) -> Self {
        GameSession {
            kind: AccountKind::Offline,
            account_id: account_id.to_string(),
            name: name.to_string(),
            uuid: uuid.to_string(),
            access_token: Secret::new("0"),
            client_id: client_id.filter(|c| !c.is_empty()).unwrap_or("0").to_string(),
            xuid: "0".to_string(),
            expires_at: None,
        }
    }

    /// `${auth_session}` (launch.js:169).
    pub fn auth_session(&self) -> String {
        match self.kind {
            AccountKind::Msa => format!("token:{}:{}", self.access_token.expose(), self.uuid),
            AccountKind::Offline => "-".to_string(),
        }
    }

    /// Verdadero si se puede reutilizar sin volver a llamar al ayudante: le quedan más de 10 minutos.
    pub fn is_fresh(&self, now: i64) -> bool {
        match self.expires_at {
            Some(at) => at - now > SESSION_REFRESH_MARGIN_MS,
            None => true,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Versiones resueltas
// ---------------------------------------------------------------------------------------------------------------

/// Valores de `features` con los que se evalúan las reglas (launch.js:150-157). Clave ausente = falso.
pub type Features = BTreeMap<String, bool>;

/// Variables `${nombre}` de los argumentos (launch.js:160-188).
pub type Variables = BTreeMap<String, String>;

/// Condición de sistema de una regla (`rule.os`). `None` = no se mira.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OsRule {
    pub name: Option<String>,
    pub arch: Option<String>,
    /// Expresión regular (sintaxis de JavaScript) contra `Host::os_version`.
    pub version: Option<String>,
    /// `versionRange.min`, inclusive.
    pub version_min: Option<String>,
    /// `versionRange.max`, exclusivo.
    pub version_max: Option<String>,
}

/// Una regla de un JSON de versión (rules.js:18-41).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// `action == "allow"`.
    pub allow: bool,
    pub os: Option<OsRule>,
    /// Pares `(clave, valor esperado)`; el valor ya está convertido a booleano como hace `Boolean()`.
    pub features: Vec<(String, bool)>,
}

/// Un elemento de `arguments.jvm` / `arguments.game`: texto simple (sin reglas) o `{rules, value}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Argument {
    /// Vacío = siempre se incluye.
    pub rules: Vec<Rule>,
    /// Uno o más argumentos; cada uno es UN elemento de `argv` (puede tener espacios).
    pub values: Vec<String>,
}

impl Argument {
    pub fn plain(value: impl Into<String>) -> Self {
        Argument { rules: Vec::new(), values: vec![value.into()] }
    }
}

/// Un archivo de librería ya traducido a rutas y URLs (minecraft.js:215-276).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFile {
    /// Coordenada maven (`grupo:artefacto:versión[:clasificador]`).
    pub name: String,
    /// Ruta relativa a `libraries/`, con `/`.
    pub rel: String,
    /// Ruta absoluta.
    pub path: PathBuf,
    /// De dónde bajarla, en orden de preferencia. Vacío = solo existe en disco (la generó un instalador).
    pub urls: Vec<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    /// Va al classpath (los jars de nativos antiguos no).
    pub classpath: bool,
    /// Jar de nativos de formato antiguo: se extrae a `natives/<id>/`.
    pub natives: bool,
    /// Prefijos de entradas del zip que no se extraen (solo si `natives`).
    pub exclude: Vec<String>,
    /// Jar de nativos que Electron no lista (lo rescata `versions::merge_chain` de una entrada repetida): se
    /// intenta bajar y extraer, pero si falta no impide jugar ni cuenta como archivo faltante.
    pub optional: bool,
}

impl LibraryFile {
    pub fn to_download(&self) -> DownloadItem {
        DownloadItem { name: self.name.clone(), urls: self.urls.clone(), path: self.path.clone(), sha1: self.sha1.clone(), size: self.size }
    }
}

/// `assetIndex` del JSON de versión.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetIndexRef {
    pub id: String,
    pub url: String,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

/// `logging.client` cuando trae archivo (minecraft.js:345-349).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggingConfig {
    /// Argumento de JVM con `${path}`; solo se agrega si el archivo existe (launch.js:204).
    pub argument: String,
    /// Nombre del archivo dentro de `assets/log_configs/`.
    pub id: String,
    pub url: String,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    /// `assets/log_configs/<id>`.
    pub path: PathBuf,
}

/// `downloads.client`: de dónde sale el .jar del juego.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientDownload {
    pub url: String,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

/// `javaVersion` de la versión (minecraft.js:149, 168).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaRequirement {
    /// Componente de Mojang (`java-runtime-epsilon`, `jre-legacy`...).
    pub component: String,
    /// Versión mayor pedida; si el JSON no la trae, la de la tabla de componentes (java.js:18-26).
    pub major: u32,
}

/// Resultado de fusionar la cadena `inheritsFrom` (`mergeChain`, minecraft.js:117-170), con las librerías ya
/// filtradas por reglas, sin duplicados y traducidas a archivos (`allLibraryFiles`, minecraft.js:264-276).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedVersion {
    /// Id del hijo: `${version_name}` y carpeta de nativos.
    pub id: String,
    /// Id de la raíz (la versión vanilla): dueña del .jar del cliente.
    pub root_id: String,
    /// Ids de la cadena, de hijo a raíz.
    pub chain: Vec<String>,
    /// `type` del hijo o, si falta, de la raíz.
    pub version_type: Option<String>,
    pub main_class: String,
    /// Argumentos de juego de formato viejo, sin partir. `None` si un hijo los reemplaza (minecraft.js:108-114).
    pub minecraft_arguments: Option<String>,
    /// `arguments.jvm`: raíz primero, hijo después.
    pub jvm_arguments: Vec<Argument>,
    /// `arguments.game`: raíz primero, hijo después.
    pub game_arguments: Vec<Argument>,
    /// `arguments["default-user-jvm"]` (gana el hijo); base del preset `auto`.
    pub default_user_jvm: Option<Vec<Argument>>,
    /// Librerías en orden de classpath: las del hijo primero.
    pub libraries: Vec<LibraryFile>,
    pub asset_index: Option<AssetIndexRef>,
    /// `assets`; si falta, el id del índice.
    pub assets: Option<String>,
    pub java: JavaRequirement,
    pub logging: Option<LoggingConfig>,
    /// `None` = el .jar del cliente tiene que existir ya en disco.
    pub client_download: Option<ClientDownload>,
    /// sha1 de la cadena (mismo cálculo que `PreparedMarker::hash`).
    pub hash: String,
    /// La versión trae nativos de LWJGL para Apple Silicon (`hasArm64MacNatives`, platform.js:44-50).
    pub has_arm64_mac_natives: bool,
}

impl ResolvedVersion {
    /// Verdadero si es la versión de un loader (hereda de otra).
    pub fn is_child(&self) -> bool {
        self.id != self.root_id
    }

    /// `${assets_index_name}` (launch.js:165).
    pub fn assets_index_name(&self) -> &str {
        match (&self.asset_index, &self.assets) {
            (Some(index), _) if !index.id.is_empty() => &index.id,
            (_, Some(assets)) if !assets.is_empty() => assets,
            _ => "legacy",
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Descargas
// ---------------------------------------------------------------------------------------------------------------

/// Cómo se decide si un archivo que ya está en disco sirve (http.js:590-600).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyMode {
    /// Existe y tiene el tamaño esperado (o no está vacío si no se conoce).
    Size,
    /// Además coincide el sha1, cuando se conoce.
    Hash,
}

/// Un archivo que tiene que existir en disco y de dónde bajarlo si falta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadItem {
    /// Nombre para mensajes de error (coordenada maven, hash del asset, nombre del archivo).
    pub name: String,
    /// URLs en orden de preferencia. Vacío = no se puede bajar.
    pub urls: Vec<String>,
    /// Destino final. La descarga escribe un temporal al lado y renombra al terminar.
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

/// Parámetros de una tanda de descargas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadOptions {
    pub settings: DownloadSettings,
    /// Descargas a la vez que pide quien llama (Electron usa 16 para librerías y 32 para assets; 0 cuenta como
    /// 16). `settings.concurrency` mayor que 0 actúa como tope, igual que en http.js:987-988.
    pub default_concurrency: u32,
    /// Qué se verifica ANTES de bajar; después de bajar siempre se comprueban tamaño y sha1.
    pub verify: VerifyMode,
    /// Texto que acompaña al progreso ("Librerías", "Recursos").
    pub label: String,
}

// ---------------------------------------------------------------------------------------------------------------
// Java y memoria
// ---------------------------------------------------------------------------------------------------------------

/// De dónde salió el Java elegido (instances.js:449-460).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JavaSource {
    /// `instance.java.path`.
    InstancePath,
    /// `javaPath` del marcador de arranque rápido.
    PreparedMarker,
    /// `runtime/<componente>` con su `.venus-runtime.json`.
    VenusRuntime,
    /// Otro runtime de `runtime/` con versión compatible o un Java del sistema.
    Fallback,
}

/// El Java con el que se lanza una instancia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaRuntime {
    /// Ejecutable (`bin/java`; `javaw.exe` en Windows).
    pub path: PathBuf,
    /// Versión mayor. `None` = no se pudo averiguar: los presets de GC no se filtran (launch.js:68).
    pub major: Option<u32>,
    /// Texto de versión (`25.0.5`), si se conoce; solo para mostrar.
    pub version: Option<String>,
    pub source: JavaSource,
    /// Componente de Mojang, si es un runtime de Venus.
    pub component: Option<String>,
}

/// De dónde salió la memoria de la partida (game.js:198).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySource {
    /// `instance.memory` con `override`.
    Instance,
    /// Calculada para esta partida (perf/memory.js), con `memoryMode != "manual"`.
    Auto,
    /// `settings.memory`.
    Settings,
}

/// Memoria decidida para una partida, ANTES del ajuste final de launch.js:194-199.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryDecision {
    pub memory: MemoryMb,
    pub source: MemorySource,
    /// Hay menos RAM libre de la que la partida necesita (perf/memory.js:66): se avisa, no se bloquea.
    pub low_free: bool,
}

// ---------------------------------------------------------------------------------------------------------------
// Lanzamiento
// ---------------------------------------------------------------------------------------------------------------

/// Todo lo que hace falta para armar la línea de comandos (equivale a `opts` de `buildCommand`, launch.js:128-131,
/// con las decisiones de game.js:198-213 ya tomadas).
#[derive(Debug, Clone)]
pub struct LaunchRequest<'a> {
    pub paths: &'a Paths,
    pub host: &'a Host,
    pub system: SystemInfo,
    pub instance: &'a Instance,
    pub resolved: &'a ResolvedVersion,
    pub session: &'a GameSession,
    pub java: &'a JavaRuntime,
    /// Memoria ya decidida (instancia, automática o ajustes).
    pub memory: MemoryMb,
    /// `instance.java.preset || settings.jvmPreset`.
    pub jvm_preset: &'a str,
    /// `settings.jvmArgs + " " + instance.java.args`, sin partir.
    pub user_jvm_args: &'a str,
    /// `instance.window` si tiene `override`, si no `settings.window`.
    pub window: WindowSettings,
    /// `${launcher_version}`: la versión del launcher de Electron.
    pub launcher_version: &'a str,
    /// `--dry-run`: no se preparó nada en disco, así que la orden se arma como quedaría después de prepararlo
    /// (la copia del jar con el nombre del loader y el archivo de logging se dan por presentes).
    pub assume_prepared: bool,
}

/// Línea de comandos lista para ejecutar. `Debug` muestra los argumentos con el token tachado, y al soltarla se
/// ponen a cero.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// Ejecutable de Java.
    pub java: PathBuf,
    pub java_major: Option<u32>,
    /// `[...jvm, ...extra, mainClass, ...game]` (launch.js:214-219). Cada elemento es un argumento; nunca se
    /// unen ni se pasan por un shell.
    pub args: Vec<String>,
    /// Directorio de trabajo: la carpeta de la instancia.
    pub cwd: PathBuf,
    /// `-Xms` y `-Xmx` finales, en MB.
    pub heap: MemoryMb,
    /// Carpeta de nativos (`natives/<id>`).
    pub natives_dir: PathBuf,
    /// Valores que hay que tachar al mostrar `args`.
    pub secrets: Vec<Secret>,
}

impl LaunchPlan {
    /// Los argumentos con cada secreto reemplazado por [`REDACTED`]. Es lo único que se puede imprimir o registrar.
    pub fn redacted_args(&self) -> Vec<String> {
        self.args
            .iter()
            .map(|arg| {
                let mut out = arg.clone();
                for secret in self.secrets.iter().filter(|s| s.is_sensitive()) {
                    out = out.replace(secret.expose(), REDACTED);
                }
                out
            })
            .collect()
    }
}

impl fmt::Debug for LaunchPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchPlan")
            .field("java", &self.java)
            .field("java_major", &self.java_major)
            .field("args", &self.redacted_args())
            .field("cwd", &self.cwd)
            .field("heap", &self.heap)
            .field("natives_dir", &self.natives_dir)
            .finish()
    }
}

impl Drop for LaunchPlan {
    fn drop(&mut self) {
        for arg in self.args.iter_mut() {
            wipe(arg);
        }
    }
}

/// Cómo terminó una partida (game.js:230-236).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitInfo {
    /// Código de salida; `None` si terminó por una señal; -1 si Java no llegó a arrancar.
    pub code: Option<i32>,
    /// La cerró el launcher (Detener).
    pub killed: bool,
    /// `code != 0 && code != None && !killed`.
    pub crashed: bool,
    pub started_at: i64,
    pub ended_at: i64,
}

impl ExitInfo {
    pub fn new(code: Option<i32>, killed: bool, started_at: i64, ended_at: i64) -> Self {
        let crashed = matches!(code, Some(c) if c != 0) && !killed;
        ExitInfo { code, killed, crashed, started_at, ended_at }
    }
}

/// Lo que se registra al cerrar una partida. El nombre, la versión y el loader se releen de la instancia en ese
/// momento, igual que en game.js:241-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub instance_id: String,
    pub start: i64,
    pub end: i64,
    pub crashed: bool,
    pub code: Option<i32>,
    pub killed: bool,
}

impl SessionRecord {
    pub fn from_exit(instance_id: &str, exit: &ExitInfo) -> Self {
        SessionRecord { instance_id: instance_id.to_string(), start: exit.started_at, end: exit.ended_at, crashed: exit.crashed, code: exit.code, killed: exit.killed }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Eventos y cancelación
// ---------------------------------------------------------------------------------------------------------------

/// Etapa de la preparación de una partida.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Leyendo la instancia y la cadena de versiones.
    Resolving,
    /// Comprobando qué archivos faltan.
    Verifying,
    /// Bajando lo que falta.
    Downloading,
    /// Eligiendo el Java.
    Java,
    /// Obteniendo la sesión de la cuenta.
    Account,
    /// Extrayendo nativos y preparando la carpeta del juego.
    Natives,
    /// Arrancando Java.
    Starting,
}

/// Avance de una tanda de descargas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub label: String,
    pub done_files: u64,
    pub total_files: u64,
    pub done_bytes: u64,
    /// 0 si no se conocen todos los tamaños.
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl LogLevel {
    /// Nombre de nivel de log4j; desconocido = `Info`.
    pub fn from_name(name: &str) -> Self {
        match name {
            "DEBUG" | "TRACE" => LogLevel::Debug,
            "WARN" | "WARNING" => LogLevel::Warn,
            "ERROR" | "SEVERE" => LogLevel::Error,
            "FATAL" => LogLevel::Fatal,
            _ => LogLevel::Info,
        }
    }
}

/// Una línea del log del juego ya interpretada (launch.js:223-270).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub level: LogLevel,
    pub text: String,
}

/// Lo que el núcleo le cuenta al front-end mientras prepara y corre una partida.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Stage(Stage),
    Progress(DownloadProgress),
    /// Aviso que no impide jugar (poca RAM libre, no se pudo registrar la partida...).
    Warning(String),
    /// El juego ya está corriendo.
    Started { pid: u32, started_at: i64 },
    Log(LogLine),
    Exited(ExitInfo),
}

/// Destino de los eventos. Se puede clonar y mandar a otros hilos; `Events::none()` los descarta.
#[derive(Clone)]
pub struct Events(Option<Arc<dyn Fn(Event) + Send + Sync>>);

impl Events {
    pub fn new(sink: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Events(Some(Arc::new(sink)))
    }

    pub fn none() -> Self {
        Events(None)
    }

    pub fn emit(&self, event: Event) {
        if let Some(sink) = &self.0 {
            sink(event);
        }
    }
}

impl fmt::Debug for Events {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "Events(activo)" } else { "Events(ninguno)" })
    }
}

/// Bandera de cancelación compartida entre el front-end y las operaciones largas (descargas).
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// `Err(Cancelled)` si ya se pidió cancelar; para cortar bucles con `?`.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::new(ErrorCode::Cancelled, "Operación cancelada."))
        } else {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Cambio de modo (docs/protocolo-modos.md)
// ---------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherMode {
    Quality,
    Performance,
}

impl LauncherMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LauncherMode::Quality => "quality",
            LauncherMode::Performance => "performance",
        }
    }

    /// Ausente o desconocido = `Quality`.
    pub fn from_name(name: &str) -> Self {
        if name == "performance" {
            LauncherMode::Performance
        } else {
            LauncherMode::Quality
        }
    }
}

/// Argumentos de traspaso que Electron le pasa al modo Rendimiento (protocolo, sección 3.1). Todos opcionales.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HandoverArgs {
    /// `--data-dir=<ruta absoluta>`: raíz de datos, gana sobre todo lo demás.
    pub data_dir: Option<PathBuf>,
    /// `--quality-exec=<ruta absoluta>`: ejecutable del modo Calidad.
    pub quality_exec: Option<PathBuf>,
    /// `--quality-arg=<valor>` (repetible): argumentos previos del ejecutable (en desarrollo, la carpeta de la app).
    pub quality_args: Vec<String>,
    /// `--wait-pid=<pid>`: proceso de Electron que tiene que terminar antes de tocar los datos.
    pub wait_pid: Option<u32>,
    /// `--lang=<código>`: idioma de la interfaz.
    pub lang: Option<String>,
    /// `--play=<id>`: instancia que se abre apenas se entra al modo ("jugar liberando memoria", protocolo §3.8).
    pub play: Option<String>,
    /// `--return-quality`: al terminar esa partida se vuelve solo al modo Calidad.
    pub return_quality: bool,
}

impl HandoverArgs {
    /// Separa los argumentos de traspaso (siempre con la forma `--clave=valor`) del resto, que se devuelve en orden.
    pub fn parse(args: &[String]) -> Result<(HandoverArgs, Vec<String>)> {
        let mut out = HandoverArgs::default();
        let mut rest = Vec::new();
        for arg in args {
            if let Some(v) = arg.strip_prefix("--data-dir=") {
                out.data_dir = Some(PathBuf::from(non_empty(arg, v)?));
            } else if let Some(v) = arg.strip_prefix("--quality-exec=") {
                out.quality_exec = Some(PathBuf::from(non_empty(arg, v)?));
            } else if let Some(v) = arg.strip_prefix("--quality-arg=") {
                out.quality_args.push(v.to_string());
            } else if let Some(v) = arg.strip_prefix("--wait-pid=") {
                let pid = v.parse::<u32>().ok().filter(|p| *p > 0);
                out.wait_pid = Some(pid.ok_or_else(|| Error::new(ErrorCode::Usage, format!("Argumento inválido: {arg}")))?);
            } else if let Some(v) = arg.strip_prefix("--lang=") {
                out.lang = Some(non_empty(arg, v)?.to_string());
            } else if let Some(v) = arg.strip_prefix("--play=") {
                out.play = Some(non_empty(arg, v)?.to_string());
            } else if arg == "--return-quality" {
                out.return_quality = true;
            } else {
                rest.push(arg.clone());
            }
        }
        Ok((out, rest))
    }
}

fn non_empty<'a>(arg: &str, value: &'a str) -> Result<&'a str> {
    if value.is_empty() {
        Err(Error::new(ErrorCode::Usage, format!("Falta el valor de {arg}")))
    } else {
        Ok(value)
    }
}

/// De dónde salió la ruta del ejecutable del modo Calidad (orden del protocolo, sección 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualitySource {
    /// `--quality-exec`.
    Argument,
    /// `data/launchmode.json`.
    LaunchModeFile,
    /// Ruta relativa al propio ejecutable (instalado dentro de la app).
    Sibling,
    /// Variable `APPIMAGE` heredada.
    AppImageEnv,
}

/// Cómo ejecutar el modo Calidad: `exec args... <lo que corresponda>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityTarget {
    pub exec: PathBuf,
    /// Argumentos que van antes de los propios (vacío salvo en desarrollo).
    pub args: Vec<String>,
    pub source: QualitySource,
}

/// Una de las dos secciones (`quality` / `performance`) de `data/launchmode.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModeEndpoint {
    pub exec: Option<PathBuf>,
    pub args: Vec<String>,
    pub version: Option<String>,
    /// PID mientras está abierto; `None` si salió bien. Puede quedar viejo tras un cierre abrupto.
    pub pid: Option<u32>,
    pub capabilities: Vec<String>,
}

impl ModeEndpoint {
    pub fn has_capability(&self, name: &str) -> bool {
        self.capabilities.iter().any(|c| c == name)
    }
}

/// Vista de `data/launchmode.json` (protocolo, sección 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchModeFile {
    pub protocol: u32,
    pub preferred: LauncherMode,
    pub quality: ModeEndpoint,
    pub performance: ModeEndpoint,
    /// Hay un traspaso a Rendimiento que todavía no se confirmó (`handover` no es null).
    pub handover_pending: bool,
}

/// Capacidad que Electron declara cuando trae el ayudante `--venus-auth`.
pub const CAP_AUTH_HELPER: &str = "authHelper";
/// Capacidad de ambos lados: entienden `--wait-pid` y el traspaso "arrancar al otro y salir".
pub const CAP_HANDOVER: &str = "handover";
/// Capacidad del lado Rust: puede lanzar partidas.
pub const CAP_PLAY: &str = "play";

/// Si el modo Calidad está abierto sobre esta carpeta de datos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityStatus {
    NotRunning,
    Running { pid: u32 },
}

// ---------------------------------------------------------------------------------------------------------------
// Diagnóstico
// ---------------------------------------------------------------------------------------------------------------

/// Resultado de una comprobación de `venus doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorStatus {
    Ok,
    /// No impide jugar, pero conviene saberlo (falta el modo Calidad, hay archivos que se bajarán al jugar).
    Warning,
    /// Así no se puede jugar desde este modo.
    Failed,
}

impl DoctorStatus {
    /// Identificador estable para la salida `--json`.
    pub fn as_str(self) -> &'static str {
        match self {
            DoctorStatus::Ok => "ok",
            DoctorStatus::Warning => "warning",
            DoctorStatus::Failed => "failed",
        }
    }
}

/// Una línea de `venus doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: String,
    pub status: DoctorStatus,
    /// Sin secretos ni datos de cuentas más allá del tipo y el estado.
    pub detail: String,
}

impl DoctorCheck {
    pub fn new(name: &str, status: DoctorStatus, detail: impl Into<String>) -> Self {
        DoctorCheck { name: name.to_string(), status, detail: detail.into() }
    }

    /// Convierte un resultado en una línea: el error va como detalle y cuenta como falla.
    pub fn from_result(name: &str, result: Result<String>) -> Self {
        DoctorCheck::from_status(name, result.map(|detail| (DoctorStatus::Ok, detail)))
    }

    /// Como [`DoctorCheck::from_result`], cuando el resultado bueno trae su propio estado (por ejemplo un aviso).
    pub fn from_status(name: &str, result: Result<(DoctorStatus, String)>) -> Self {
        match result {
            Ok((status, detail)) => DoctorCheck::new(name, status, detail),
            Err(err) => DoctorCheck::new(name, DoctorStatus::Failed, format!("{} [{}]", err.message, err.code.as_str())),
        }
    }
}

/// Archivos de una instancia según el chequeo barato (existencia y tamaño, sin hashes ni red).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileCheck {
    /// Archivos que la versión necesita: jar, librerías, logging, índice de assets y sus objetos.
    pub total: usize,
    /// Cuántos faltan o tienen otro tamaño; todos tienen de dónde bajarse al jugar.
    pub missing: usize,
    /// Falso si el índice de assets no está en disco: sus objetos no entran en la cuenta.
    pub assets_listed: bool,
    /// Archivos opcionales que faltan (nativos que el modo Calidad no usa): se intentan bajar al jugar, pero no
    /// impiden arrancar ni entran en `total` ni en `missing`.
    pub optional_missing: usize,
}

/// Muestra una ruta para mensajes (con pérdida si no es UTF-8).
pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_with(token: &str) -> LaunchPlan {
        LaunchPlan {
            java: PathBuf::from("/java"),
            java_major: Some(21),
            args: vec!["--accessToken".into(), token.into(), format!("token:{token}:abc"), "--width".into(), "0".into()],
            cwd: PathBuf::from("/inst"),
            heap: MemoryMb { min: 512, max: 2048 },
            natives_dir: PathBuf::from("/natives"),
            secrets: vec![Secret::new(token)],
        }
    }

    #[test]
    fn secret_never_shows_its_value() {
        let secret = Secret::new("eyJhbGciOiJIUzI1NiJ9.contenido");
        assert_eq!(format!("{secret:?}"), "Secret(***)");
        let session = GameSession { kind: AccountKind::Msa, account_id: "msa-1".into(), name: "Jugador".into(), uuid: "00".into(), access_token: secret, client_id: "c".into(), xuid: "0".into(), expires_at: None };
        assert!(!format!("{session:?}").contains("eyJ"));
    }

    #[test]
    fn plan_redacts_real_tokens_only() {
        let plan = plan_with("eyJhbGciOiJIUzI1NiJ9.contenido");
        let shown = plan.redacted_args();
        assert_eq!(shown[1], REDACTED);
        assert_eq!(shown[2], format!("token:{REDACTED}:abc"));
        assert!(!format!("{plan:?}").contains("eyJ"));
        // El token de relleno de las cuentas sin conexión no se tacha: borraría todos los "0" de la línea.
        let offline = plan_with("0");
        assert_eq!(offline.redacted_args()[4], "0");
    }

    #[test]
    fn wipe_clears_the_text() {
        let mut text = String::from("secreto");
        wipe(&mut text);
        assert!(text.is_empty());
    }

    #[test]
    fn exit_info_crash_rule() {
        assert!(ExitInfo::new(Some(1), false, 1, 2).crashed);
        assert!(!ExitInfo::new(Some(0), false, 1, 2).crashed);
        assert!(!ExitInfo::new(None, false, 1, 2).crashed);
        assert!(!ExitInfo::new(Some(143), true, 1, 2).crashed);
        assert!(ExitInfo::new(Some(-1), false, 1, 2).crashed);
    }

    #[test]
    fn session_freshness() {
        let mut session = GameSession::offline("offline-1", "Steve", "00", None);
        assert_eq!(session.client_id, "0");
        assert_eq!(session.auth_session(), "-");
        assert!(session.is_fresh(1_000));
        session.expires_at = Some(1_000 + SESSION_REFRESH_MARGIN_MS);
        assert!(!session.is_fresh(1_000));
        assert!(session.is_fresh(999));
    }

    #[test]
    fn handover_args_are_split_from_the_rest() {
        let args: Vec<String> = ["--data-dir=/datos", "play", "--quality-exec=/opt/venus", "--quality-arg=/app", "--wait-pid=42", "--lang=es", "mi-id", "--dry-run"].iter().map(|s| s.to_string()).collect();
        let (handover, rest) = HandoverArgs::parse(&args).unwrap();
        assert_eq!(handover.data_dir, Some(PathBuf::from("/datos")));
        assert_eq!(handover.quality_exec, Some(PathBuf::from("/opt/venus")));
        assert_eq!(handover.quality_args, vec!["/app"]);
        assert_eq!(handover.wait_pid, Some(42));
        assert_eq!(handover.lang.as_deref(), Some("es"));
        assert_eq!(rest, vec!["play", "mi-id", "--dry-run"]);
        let bad = HandoverArgs::parse(&["--wait-pid=abc".to_string()]).unwrap_err();
        assert_eq!(bad.code, ErrorCode::Usage);
    }

    #[test]
    fn handover_can_ask_for_an_instance_and_the_way_back() {
        let plain = HandoverArgs::parse(&["--data-dir=/datos".to_string()]).unwrap().0;
        assert_eq!((plain.play, plain.return_quality), (None, false));
        let args: Vec<String> = ["--play=fabric-26.2", "--return-quality", "--otra"].iter().map(|s| s.to_string()).collect();
        let (handover, rest) = HandoverArgs::parse(&args).unwrap();
        assert_eq!(handover.play.as_deref(), Some("fabric-26.2"));
        assert!(handover.return_quality);
        assert_eq!(rest, vec!["--otra"]);
        assert_eq!(HandoverArgs::parse(&["--play=".to_string()]).unwrap_err().code, ErrorCode::Usage);
    }

    #[test]
    fn prepared_marker_freshness() {
        let marker = PreparedMarker { version_id: "1.21".into(), hash: "h".into(), verified_at: 1_000_000, java_path: None, java_component: None, java_arch: None };
        assert!(marker.is_fresh("1.21", 1_000_000 + 1000));
        assert!(!marker.is_fresh("1.20", 1_000_000 + 1000));
        assert!(!marker.is_fresh("1.21", 1_000_000 + PreparedMarker::MAX_AGE_MS));
        assert!(!marker.is_fresh("1.21", 1_000_000 - 120_000));
    }

    #[test]
    fn assets_index_name_falls_back() {
        let mut v = ResolvedVersion {
            id: "a".into(),
            root_id: "a".into(),
            chain: vec!["a".into()],
            version_type: None,
            main_class: "Main".into(),
            minecraft_arguments: None,
            jvm_arguments: vec![],
            game_arguments: vec![],
            default_user_jvm: None,
            libraries: vec![],
            asset_index: None,
            assets: None,
            java: JavaRequirement { component: "jre-legacy".into(), major: 8 },
            logging: None,
            client_download: None,
            hash: String::new(),
            has_arm64_mac_natives: false,
        };
        assert_eq!(v.assets_index_name(), "legacy");
        v.assets = Some("pre-1.6".into());
        assert_eq!(v.assets_index_name(), "pre-1.6");
        v.asset_index = Some(AssetIndexRef { id: "32".into(), url: String::new(), sha1: None, size: None });
        assert_eq!(v.assets_index_name(), "32");
        assert!(!v.is_child());
    }
}
