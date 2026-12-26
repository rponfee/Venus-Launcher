//! Verificación de archivos en disco y descargas.
//! Fuente: src/main/core/http.js (isValid: 590-600; descarga a `.part` y rename: 682-699; reanudar con Range:
//! 642-662; reintentos: 20-24, 888-907, 946-961; espera: 409-413; downloadAll: 971-1019; ajustes: 39-57) y
//! docs/contrato/minecraft-archivos.md §10-11.
//!
//! HTTP con `ureq` 3 (bloqueante, rustls; hace falta 3.5 o posterior por `timeout_per_read` y `Agent::shutdown`) y
//! concurrencia con hilos de `std`. Sin tokio.
//!
//! Cómo está armado:
//! - [`download_all`] reparte los elementos entre hilos (`Batch`); cada hilo toma el siguiente de la lista y el
//!   hilo que llamó los supervisa (al cancelar corta las conexiones en curso).
//! - `Transfer` es un elemento: prueba sus URLs en orden y, por cada una, reintenta según la política de http.js.
//! - Un intento escribe en `<destino>.<pid>.part`, verifica tamaño y sha1 y recién entonces renombra.
//! - El límite de velocidad y el candado por destino son del proceso entero, igual que en Electron.

use std::borrow::Cow;
use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use sha1::{Digest, Sha1};
use ureq::http::HeaderMap;
use ureq::Agent;

use crate::model::{
    now_ms, CancelFlag, DownloadItem, DownloadOptions, DownloadProgress, DownloadSettings, Error, ErrorCode, Event, Events, Result, VerifyMode,
};
use crate::osproc;

/// `User-Agent` de todas las descargas (Electron manda `VenusLauncher/<versión> (venus-launcher; Electron <v>)`).
pub const USER_AGENT: &str = concat!("VenusLauncher/", env!("CARGO_PKG_VERSION"), " (venus-performance)");

/// Segundos sin recibir datos tras los que se corta un intento (http.js: 30 s).
pub const STALL_TIMEOUT_SECS: u64 = 30;

/// Descargas a la vez cuando ni quien llama ni los ajustes dicen cuántas (http.js:21).
const DEFAULT_CONCURRENCY: u32 = 16;
/// Tope de `settings.downloads.concurrency` (http.js:29).
const MAX_CONCURRENCY: u32 = 64;
/// Tope de `settings.downloads.maxKBps` (http.js:28).
const MAX_KBPS: u32 = 1024 * 1024;
/// Intentos seguidos sin progreso por cada URL (http.js:22).
const DOWNLOAD_RETRIES: u32 = 5;
/// Tope total por URL aunque cada intento avance algo (http.js:23).
const MAX_ATTEMPTS: u32 = 40;
/// Un intento que bajó al menos esto no gasta reintentos (http.js:24).
const PROGRESS_RESET: u64 = 256 * 1024;
/// Porción para contar bytes y aplicar el límite de velocidad (http.js:27).
const SLICE: usize = 16 * 1024;
/// Redirecciones que se siguen, como `fetch`.
const MAX_REDIRECTS: u32 = 20;
/// Separación mínima entre dos `Event::Progress` que no son el primero ni el último.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Cada cuánto se mira la cancelación durante una espera.
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// Bloque de lectura para calcular hashes de archivos en disco.
const HASH_BLOCK: usize = 64 * 1024;
/// Búferes de cada conexión (ureq reserva 128 KiB por defecto; con 32 descargas a la vez se nota).
const INPUT_BUFFER: usize = 32 * 1024;
const OUTPUT_BUFFER: usize = 16 * 1024;

// ---------------------------------------------------------------------------------------------------------------
// Verificación
// ---------------------------------------------------------------------------------------------------------------

/// sha1 de un archivo en hexadecimal minúsculo, leyéndolo por bloques (sin cargarlo entero en memoria).
pub fn sha1_file(path: &Path) -> Result<String> {
    let read_error = |err: io::Error| Error::io(format!("leer {}", path.display()), &err);
    let mut file = File::open(path).map_err(read_error)?;
    let mut hasher = Sha1::new();
    hash_stream(&mut file, &mut hasher).map_err(read_error)?;
    Ok(hex_digest(hasher))
}

/// `isValid`: ¿sirve el archivo que ya está en disco?
/// - No existe (o no es un archivo) → `false`. Con `size` conocido y distinto → `false`; un `size` 0 no se
///   compara, igual que en http.js.
/// - `VerifyMode::Hash` con `sha1` conocido → compara el sha1 (sin distinguir mayúsculas).
/// - En otro caso: `true` si no está vacío (o si `size` es `Some(0)`).
///
/// Solo falla (`Err`) si en modo hash el archivo no se puede leer.
pub fn is_valid(path: &Path, sha1: Option<&str>, size: Option<u64>, mode: VerifyMode) -> Result<bool> {
    let Some(actual) = file_size(path) else {
        return Ok(false);
    };
    if known_size(size).is_some_and(|expected| expected != actual) {
        return Ok(false);
    }
    if mode == VerifyMode::Hash {
        if let Some(expected) = known_hash(sha1) {
            return Ok(sha1_file(path)? == expected);
        }
    }
    Ok(actual > 0 || size == Some(0))
}

/// Los elementos que no pasan [`is_valid`], en el mismo orden y sin repetir destino.
pub fn missing(items: &[DownloadItem], mode: VerifyMode) -> Result<Vec<DownloadItem>> {
    let mut seen: HashSet<&Path> = HashSet::with_capacity(items.len());
    let mut out = Vec::new();
    for item in items {
        if !seen.insert(&item.path) {
            continue;
        }
        if !is_valid(&item.path, item.sha1.as_deref(), item.size, mode)? {
            out.push(item.clone());
        }
    }
    Ok(out)
}

/// Tamaño de un archivo normal; `None` si no existe, no se puede consultar o no es un archivo.
fn file_size(path: &Path) -> Option<u64> {
    fs::metadata(path).ok().filter(|meta| meta.is_file()).map(|meta| meta.len())
}

/// Tamaño esperado que sirve para comparar: en http.js un `size` 0 cuenta como "no se sabe".
fn known_size(size: Option<u64>) -> Option<u64> {
    size.filter(|size| *size > 0)
}

/// sha1 esperado en minúsculas; una cadena vacía cuenta como "no se sabe".
fn known_hash(sha1: Option<&str>) -> Option<String> {
    sha1.filter(|hash| !hash.is_empty()).map(str::to_ascii_lowercase)
}

/// Pasa todo lo que queda de `reader` por el hash y devuelve cuántos bytes leyó.
fn hash_stream(reader: &mut impl Read, hasher: &mut Sha1) -> io::Result<u64> {
    let mut block = vec![0u8; HASH_BLOCK];
    let mut total = 0u64;
    loop {
        match reader.read(&mut block) {
            Ok(0) => return Ok(total),
            Ok(n) => {
                hasher.update(&block[..n]);
                total += n as u64;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

fn hex_digest(hasher: Sha1) -> String {
    format!("{:x}", hasher.finalize())
}

// ---------------------------------------------------------------------------------------------------------------
// Tanda de descargas
// ---------------------------------------------------------------------------------------------------------------

/// Deja en disco todos los `items` (como `downloadAll`): los que ya son válidos según `options.verify` se saltan.
///
/// Reglas:
/// - Modo sin conexión (`options.settings.offline`): lo que falta y solo se puede bajar de internet falla con
///   `Err(Offline)` sin tocar la red. Las direcciones de la propia PC o de la red local siguen funcionando.
/// - Un elemento sin URLs que no está en disco → `Err(LibraryMissing)` con su `name` en `detail`.
/// - Concurrencia: `options.default_concurrency` (16 si es 0), sin pasar de `settings.concurrency` cuando es > 0;
///   nunca más hilos que archivos. `settings.max_kbps` > 0 limita la velocidad total (cupo compartido por todas
///   las descargas del proceso).
/// - Cada archivo se escribe en un temporal propio en la misma carpeta, `<destino>.<pid>.part` (Electron usa
///   `<destino>.part`; el nombre distinto evita pisarse si alguna vez coinciden, y como también termina en `.part`
///   lo alcanzan la limpieza de descargas viejas y el filtro de exportación de Electron), y se renombra al
///   terminar. Nunca queda un archivo a medias con el nombre final. Se crean las carpetas que falten. Antes de
///   bajar un archivo se borran los temporales de ese destino que dejó un proceso que ya no existe.
/// - Tras bajar se comprueba siempre: bytes == `Content-Length` (si vino) == `size` (si se conoce) y sha1 (si se
///   conoce). Si falla, se borra el temporal y se reintenta una vez desde cero; si vuelve a fallar con todas las
///   URLs → `Err(Verify)`.
/// - Reintentos por URL: errores de red, timeout, 5xx, 429 y 408 se reintentan con espera `500 ms * 2^n` (tope 15 s)
///   más azar, hasta 5 fallos seguidos sin progreso (tope absoluto 40; un intento que bajó >= 256 KiB no gasta
///   reintento). Otro error HTTP (404...) pasa a la URL siguiente. Agotadas todas → `Err(Download)`; si todas
///   respondieron 404 o 410 (ningún servidor tiene el archivo: el jar que arma un instalador de Forge viejo)
///   → `Err(LibraryMissing)`, que deriva al modo Calidad.
/// - La URL se manda como lo hace `fetch`: espacios, comillas, `<`, `>`, acento grave, llaves, controles y
///   caracteres no ASCII de la ruta van como `%XX` (hay ids de versión con espacios, como `1.14 Pre-Release 5`).
/// - Si se corta a mitad, el siguiente intento retoma con `Range` cuando el resultado se puede comprobar (el
///   elemento trae sha1 o el servidor dio un validador); si no, empieza de nuevo.
/// - Un intento se corta tras [`STALL_TIMEOUT_SECS`] sin datos.
/// - Se consulta `cancel` entre archivos, entre bloques y durante las esperas, y al cancelar se cierran las
///   conexiones en curso (una lectura trabada no demora la salida): `Err(Cancelled)` y se borran los temporales
///   propios.
/// - Los fallos se juntan: se intenta todo y al final se devuelve el primero que ocurrió (con la cantidad en el
///   mensaje y el nombre del elemento en `detail`).
/// - Progreso: `Event::Progress` con `options.label`, como mucho unas 10 veces por segundo, uno al empezar y uno
///   final.
/// - Cabecera `User-Agent: USER_AGENT`. Sin compresión (para que `Content-Length` sea el tamaño real).
pub fn download_all(items: &[DownloadItem], options: &DownloadOptions, events: &Events, cancel: &CancelFlag) -> Result<()> {
    Batch::new(items, options, events, cancel, Timing::REAL).run()
}

/// Tiempos del motor. Los de verdad son los de http.js; las pruebas usan otros más cortos.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Sin recibir datos durante este tiempo se corta el intento.
    stall: Duration,
    /// Factor sobre las esperas entre reintentos.
    wait_scale: f64,
}

impl Timing {
    const REAL: Timing = Timing { stall: Duration::from_secs(STALL_TIMEOUT_SECS), wait_scale: 1.0 };
}

/// Estado compartido por los hilos de una llamada a [`download_all`].
struct Batch<'a> {
    items: &'a [DownloadItem],
    verify: VerifyMode,
    offline: bool,
    /// Límite total en bytes por segundo; 0 = sin límite.
    rate: u64,
    workers: usize,
    timing: Timing,
    cancel: &'a CancelFlag,
    progress: Progress<'a>,
    /// Se crea con la primera descarga: comprobar archivos que ya están no necesita cliente HTTP.
    agent: OnceLock<Agent>,
    /// Índice del próximo elemento sin repartir.
    next: AtomicUsize,
    /// Hilos de descarga que todavía no terminaron.
    active: AtomicUsize,
    /// Fallos en el orden en que ocurrieron: (índice del elemento, error).
    failures: Mutex<Vec<(usize, Error)>>,
}

impl<'a> Batch<'a> {
    fn new(items: &'a [DownloadItem], options: &'a DownloadOptions, events: &'a Events, cancel: &'a CancelFlag, timing: Timing) -> Self {
        let settings = &options.settings;
        Batch {
            items,
            verify: options.verify,
            offline: settings.offline,
            rate: u64::from(settings.max_kbps.min(MAX_KBPS)) * 1024,
            workers: worker_count(settings, options.default_concurrency, items.len()),
            timing,
            cancel,
            progress: Progress::new(items, &options.label, events),
            agent: OnceLock::new(),
            next: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            failures: Mutex::new(Vec::new()),
        }
    }

    fn run(self) -> Result<()> {
        self.cancel.check()?;
        if self.items.is_empty() {
            return Ok(());
        }
        self.progress.emit(true);
        let supervisor = thread::current();
        thread::scope(|scope| {
            let mut started = 0;
            for number in 1..=self.workers {
                self.active.fetch_add(1, Ordering::SeqCst);
                let worker = || {
                    let _leaving = Leaving { active: &self.active, supervisor: &supervisor };
                    self.work();
                };
                if thread::Builder::new().name(format!("venus-descarga-{number}")).spawn_scoped(scope, worker).is_err() {
                    // Sin más hilos disponibles: alcanza con los que ya arrancaron.
                    self.active.fetch_sub(1, Ordering::SeqCst);
                    break;
                }
                started += 1;
            }
            if started == 0 {
                // No arrancó ninguno: lo hace este mismo hilo.
                self.work();
            }
            self.supervise();
        });
        self.cancel.check()?;
        self.progress.emit(true);
        let failures = self.failures.into_inner().unwrap_or_else(PoisonError::into_inner);
        match failures.first() {
            None => Ok(()),
            Some((index, first)) => Err(summarize(&self.items[*index], first, failures.len())),
        }
    }

    /// El hilo que llamó espera a los de descarga. Si se cancela, cierra las conexiones en curso: así una lectura
    /// trabada falla enseguida en vez de esperar a que venza el corte por falta de datos.
    fn supervise(&self) {
        let mut connections_open = true;
        while self.active.load(Ordering::SeqCst) > 0 {
            if connections_open && self.cancel.is_cancelled() {
                if let Some(agent) = self.agent.get() {
                    agent.clone().shutdown();
                    connections_open = false;
                }
            }
            thread::park_timeout(CANCEL_POLL);
        }
    }

    /// Bucle de un hilo: toma el siguiente elemento hasta que no quede ninguno o se cancele.
    fn work(&self) {
        while !self.cancel.is_cancelled() {
            let index = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = self.items.get(index) else {
                return;
            };
            if let Err(error) = self.ensure(item) {
                lock(&self.failures).push((index, error));
            }
            self.progress.file_done();
        }
    }

    /// Un elemento (`download`, http.js:926-967): si ya está en disco no hace nada; si no, lo baja.
    fn ensure(&self, item: &DownloadItem) -> Result<()> {
        // Lo habitual es que ya esté: ese camino no toma el candado del destino.
        if self.on_disk(item)? {
            return Ok(());
        }
        let busy = PathLock::acquire(&item.path, self.cancel)?;
        // Otro hilo pudo dejarlo listo mientras tanto. Sin haber esperado solo se repite la comprobación barata
        // (por tamaño); la de hash se repite si este destino lo estaba bajando otro.
        if (busy.waited || self.verify == VerifyMode::Size) && self.on_disk(item)? {
            return Ok(());
        }
        remove_stale_parts(&item.path);
        let mut transfer = Transfer::new(self, item);
        let result = transfer.run();
        if result.is_err() {
            transfer.discard_part();
        }
        result
    }

    /// ¿El archivo ya está en disco y sirve? Si es así suma su tamaño al progreso.
    fn on_disk(&self, item: &DownloadItem) -> Result<bool> {
        let valid = is_valid(&item.path, item.sha1.as_deref(), item.size, self.verify)?;
        if valid {
            self.progress.add_bytes(signed(item.size.unwrap_or(0)));
        }
        Ok(valid)
    }

    fn agent(&self) -> &Agent {
        self.agent.get_or_init(|| build_agent(self.workers, self.timing.stall))
    }

    /// Espera entre reintentos (`ms` como en http.js), atenta a la cancelación.
    fn pause(&self, ms: f64) -> Attempt {
        let seconds = (ms * self.timing.wait_scale / 1000.0).clamp(0.0, 3600.0);
        sleep_cancellable(Duration::from_secs_f64(seconds), self.cancel).map_err(Failure::fatal)
    }
}

/// Avisa al hilo que supervisa la tanda que un hilo de descarga terminó (también si entró en pánico).
struct Leaving<'a> {
    active: &'a AtomicUsize,
    supervisor: &'a Thread,
}

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
        self.supervisor.unpark();
    }
}

/// Cuántos hilos usa una tanda (http.js:987-988): lo que pide quien llama, sin pasar del cupo de los ajustes ni
/// de la cantidad de archivos.
fn worker_count(settings: &DownloadSettings, default_concurrency: u32, items: usize) -> usize {
    let limit = settings.concurrency.min(MAX_CONCURRENCY);
    let wanted = match (default_concurrency, limit) {
        (0, 0) => DEFAULT_CONCURRENCY,
        (0, limit) => limit,
        (wanted, 0) => wanted.min(MAX_CONCURRENCY),
        (wanted, limit) => wanted.min(limit),
    };
    usize::try_from(wanted).unwrap_or(1).min(items).max(1)
}

/// Cliente HTTP de una tanda: sin compresión, sin proxy del entorno (como `fetch` en Electron) y con corte por
/// falta de datos en cada paso (resolver, conectar, cada lectura y cada escritura).
fn build_agent(workers: usize, stall: Duration) -> Agent {
    // ureq se compila sin proveedor criptográfico propio: hay que instalar ring antes de la primera conexión
    // HTTPS. Si ya había uno instalado, queda ese. rustls marca `default_provider` de ring como obsoleto por no
    // traer intercambio de claves poscuántico, que los servidores de descargas no exigen.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Agent::config_builder()
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .accept_encoding("identity")
        .max_redirects(MAX_REDIRECTS)
        .proxy(None)
        .timeout_resolve(Some(stall))
        .timeout_connect(Some(stall))
        .timeout_per_read(Some(stall))
        .timeout_per_write(Some(stall))
        .input_buffer_size(INPUT_BUFFER)
        .output_buffer_size(OUTPUT_BUFFER)
        .max_idle_connections(workers)
        .max_idle_connections_per_host(workers)
        .build()
        .new_agent()
}

/// Error final de la tanda (`storage.errSomeFailed`): conserva el código del primer fallo.
fn summarize(item: &DownloadItem, first: &Error, count: usize) -> Error {
    let name = display_name(item);
    let message = if count == 1 {
        format!("No se pudo descargar 1 archivo: {name} ({})", first.message)
    } else {
        format!("No se pudieron descargar {count} archivos. Primero: {name} ({})", first.message)
    };
    Error::new(first.code, message).with_detail(name)
}

/// Nombre de un elemento para los mensajes: su `name` o, si viene vacío, el nombre del archivo.
fn display_name(item: &DownloadItem) -> String {
    if item.name.is_empty() {
        item.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
    } else {
        item.name.clone()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Progreso
// ---------------------------------------------------------------------------------------------------------------

/// Contadores de una tanda y emisión espaciada de `Event::Progress`.
struct Progress<'a> {
    events: &'a Events,
    label: &'a str,
    total_files: u64,
    /// 0 si algún elemento no trae tamaño.
    total_bytes: u64,
    done_files: AtomicU64,
    /// Puede bajar: una descarga que empieza de nuevo devuelve lo que había sumado.
    done_bytes: AtomicI64,
    /// Momento del último evento. Los eventos se emiten con este candado tomado para que lleguen en orden.
    last_emit: Mutex<Option<Instant>>,
}

impl<'a> Progress<'a> {
    fn new(items: &[DownloadItem], label: &'a str, events: &'a Events) -> Self {
        let total_bytes = items.iter().try_fold(0u64, |sum, item| item.size.map(|size| sum.saturating_add(size))).unwrap_or(0);
        Progress {
            events,
            label,
            total_files: items.len() as u64,
            total_bytes,
            done_files: AtomicU64::new(0),
            done_bytes: AtomicI64::new(0),
            last_emit: Mutex::new(None),
        }
    }

    fn add_bytes(&self, delta: i64) {
        self.done_bytes.fetch_add(delta, Ordering::Relaxed);
        self.emit(false);
    }

    fn file_done(&self) {
        self.done_files.fetch_add(1, Ordering::Relaxed);
        self.emit(false);
    }

    /// Emite el estado actual. Sin `force` respeta [`PROGRESS_INTERVAL`] y no espera si otro hilo está emitiendo.
    fn emit(&self, force: bool) {
        let mut last = if force {
            lock(&self.last_emit)
        } else {
            match self.last_emit.try_lock() {
                Ok(guard) => guard,
                Err(_) => return,
            }
        };
        let now = Instant::now();
        if !force && last.is_some_and(|at| now.duration_since(at) < PROGRESS_INTERVAL) {
            return;
        }
        *last = Some(now);
        self.events.emit(Event::Progress(DownloadProgress {
            label: self.label.to_string(),
            done_files: self.done_files.load(Ordering::Relaxed),
            total_files: self.total_files,
            done_bytes: u64::try_from(self.done_bytes.load(Ordering::Relaxed)).unwrap_or(0),
            total_bytes: self.total_bytes,
        }));
    }
}

/// Cantidad de bytes como número con signo, para sumar y restar del progreso.
fn signed(bytes: u64) -> i64 {
    i64::try_from(bytes).unwrap_or(i64::MAX)
}

// ---------------------------------------------------------------------------------------------------------------
// Un archivo
// ---------------------------------------------------------------------------------------------------------------

/// Resultado de un intento o de una URL.
type Attempt<T = ()> = std::result::Result<T, Failure>;

/// Por qué falló un intento y qué corresponde hacer después (los campos sueltos que http.js cuelga del error).
#[derive(Debug)]
struct Failure {
    error: Error,
    /// Vale la pena volver a intentar con la misma URL.
    retryable: bool,
    /// El intento avanzó: no gasta un reintento.
    progress: bool,
    /// El archivo bajó entero pero con otro tamaño o hash: se prueba una sola vez más desde cero.
    integrity: bool,
    /// Espera pedida por el servidor (`Retry-After`), en milisegundos; 0 = no pidió.
    retry_after_ms: f64,
    /// El servidor respondió que el archivo no existe (404 o 410).
    gone: bool,
}

impl Failure {
    /// Fallo que se puede reintentar contra la misma URL.
    fn retryable(code: ErrorCode, message: String) -> Self {
        Failure { error: Error::new(code, message), retryable: true, progress: false, integrity: false, retry_after_ms: 0.0, gone: false }
    }

    /// El archivo bajó entero pero no es el esperado.
    fn integrity(message: String) -> Self {
        Failure { integrity: true, ..Failure::retryable(ErrorCode::Verify, message) }
    }

    /// Fallo que no mejora reintentando: se pasa a la URL siguiente.
    fn fatal(error: Error) -> Self {
        Failure { error, retryable: false, progress: false, integrity: false, retry_after_ms: 0.0, gone: false }
    }
}

/// Validadores que dio el servidor para lo que hay en el temporal (`partMeta`, http.js:613).
struct PartMeta {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    /// El servidor acepta pedidos con `Range`.
    ranges: bool,
}

impl PartMeta {
    /// Validador que sirve para `If-Range`: un ETag fuerte o, si no hay, la fecha de modificación.
    fn strong_validator(&self) -> Option<&str> {
        match self.etag.as_deref() {
            Some(etag) if !is_weak_etag(etag) => Some(etag),
            _ => self.last_modified.as_deref(),
        }
    }
}

fn is_weak_etag(etag: &str) -> bool {
    etag.get(..2).is_some_and(|prefix| prefix.eq_ignore_ascii_case("W/"))
}

/// La descarga de un elemento: su temporal, lo que se sabe de él y lo que ya se informó como progreso.
struct Transfer<'a> {
    batch: &'a Batch<'a>,
    item: &'a DownloadItem,
    name: String,
    /// `<destino>.<pid>.part`.
    part: PathBuf,
    want_sha1: Option<String>,
    want_size: Option<u64>,
    meta: Option<PartMeta>,
    /// Bytes de este elemento ya sumados al progreso de la tanda.
    reported: u64,
}

impl<'a> Transfer<'a> {
    fn new(batch: &'a Batch<'a>, item: &'a DownloadItem) -> Self {
        Transfer {
            batch,
            item,
            name: display_name(item),
            part: part_path(&item.path),
            want_sha1: known_hash(item.sha1.as_deref()),
            want_size: known_size(item.size),
            meta: None,
            reported: 0,
        }
    }

    /// Prueba cada URL en orden hasta que una funcione (http.js:936-965). El error es el de la última probada; si
    /// todas las probadas respondieron que el archivo no existe, `LibraryMissing`: no hay de dónde bajarlo y lo
    /// tiene que reponer el modo Calidad (el jar de Forge de formato viejo solo lo arma su instalador).
    fn run(&mut self) -> Result<()> {
        let item = self.item;
        let mut last = None;
        let mut gone_everywhere = true;
        for url in item.urls.iter().filter(|url| !url.is_empty()) {
            if self.batch.offline && !is_local_url(url) {
                last.get_or_insert_with(|| offline_error(url));
                gone_everywhere = false;
                continue;
            }
            match self.download_from(url) {
                Ok(()) => return Ok(()),
                Err(failure) => {
                    self.batch.cancel.check()?;
                    gone_everywhere &= failure.gone;
                    last = Some(failure.error);
                }
            }
        }
        match last {
            Some(error) if gone_everywhere => {
                let message = format!("{}: ningún servidor tiene {}; hay que reinstalarlo o repararlo desde el modo Calidad", error.message, self.name);
                Err(Error::new(ErrorCode::LibraryMissing, message).with_detail(self.name.as_str()))
            }
            Some(error) => Err(error),
            None => Err(Error::new(ErrorCode::LibraryMissing, format!("Sin URL de descarga para {}", self.name))),
        }
    }

    /// Reintentos contra una URL (`downloadFrom`, http.js:888-907): cada corte retoma desde donde quedó y los
    /// intentos que avanzan no se gastan.
    fn download_from(&mut self, url: &str) -> Attempt {
        let mut streak = 0;
        let mut integrity = 0;
        let mut attempt = 1;
        loop {
            let failure = match self.attempt(url) {
                Ok(()) => return Ok(()),
                Err(failure) => failure,
            };
            self.batch.cancel.check().map_err(Failure::fatal)?;
            if failure.integrity {
                integrity += 1;
                if integrity > 1 {
                    return Err(failure);
                }
            }
            streak = if failure.progress { 0 } else { streak + 1 };
            if !failure.retryable || streak >= DOWNLOAD_RETRIES || attempt >= MAX_ATTEMPTS {
                return Err(failure);
            }
            let wait = if failure.progress { 300.0 + random_unit() * 700.0 } else { backoff_delay_ms(streak - 1, failure.retry_after_ms) };
            self.batch.pause(wait)?;
            attempt += 1;
        }
    }

    /// Un intento contra una URL (`attemptOnce`, http.js:721-885): retoma el temporal si se puede, escribe,
    /// verifica y renombra.
    fn attempt(&mut self, url: &str) -> Attempt {
        let item = self.item;
        let batch = self.batch;
        if let Some(parent) = item.path.parent() {
            fs::create_dir_all(parent).map_err(|err| self.disk_failure(&err))?;
        }
        let mut start = self.resume_offset(url);

        // El temporal ya estaba completo (por ejemplo, se cortó justo antes de renombrar).
        if start > 0 && self.want_size == Some(start) {
            if self.part_matches(None) {
                return self.finish(start);
            }
            self.discard_part();
            start = 0;
        }

        let mut request = batch.agent().get(&*request_url(url));
        if start > 0 {
            request = request.header("Range", format!("bytes={start}-"));
            if let Some(validator) = self.meta.as_ref().filter(|meta| meta.url == url).and_then(PartMeta::strong_validator) {
                request = request.header("If-Range", validator);
            }
        }
        let response = request.call().map_err(|err| network_failure(url, &err))?;
        let status = response.status().as_u16();
        let headers = response.headers();

        // 416: lo pedido no existe. Si el temporal ya tiene todo el archivo, alcanza con verificarlo.
        if status == 416 && start > 0 {
            let total = header(headers, "content-range").and_then(parse_content_range).and_then(|range| range.total);
            drop(response);
            if total == Some(start) && self.part_matches(total) {
                return self.finish(start);
            }
            self.discard_part();
            return Err(self.range_failure());
        }
        if !(200..300).contains(&status) {
            return Err(http_failure(status, url, header(headers, "retry-after")));
        }
        if header(headers, "content-encoding").is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity")) {
            // Se pidió sin compresión y acá no se descomprime: guardar esos bytes dejaría un archivo inservible.
            self.discard_part();
            let message = format!("{} mandó {} comprimido aunque se pidió sin comprimir.", host_label(url), self.name);
            return Err(Failure::fatal(Error::new(ErrorCode::Download, message)));
        }

        let total;
        if status == 206 && start > 0 {
            match header(headers, "content-range").and_then(parse_content_range) {
                Some(range) if range.start == Some(start) => total = range.total,
                _ => {
                    // Respuesta parcial que no sirve para continuar: se descarta lo bajado y se empieza de nuevo.
                    drop(response);
                    self.discard_part();
                    return Err(self.range_failure());
                }
            }
        } else {
            // 200: el servidor manda el archivo completo (no acepta Range o el archivo cambió).
            start = 0;
            total = header(headers, "content-length").and_then(parse_digits);
            self.meta = Some(PartMeta {
                url: url.to_string(),
                etag: header(headers, "etag").map(str::to_string),
                last_modified: header(headers, "last-modified").map(str::to_string),
                ranges: !header(headers, "accept-ranges").is_some_and(|value| value.eq_ignore_ascii_case("none")),
            });
        }
        if let (Some(want), Some(total)) = (self.want_size, total) {
            if want != total {
                drop(response);
                self.discard_part();
                return Err(Failure::fatal(Error::new(ErrorCode::Verify, self.size_message())));
            }
        }

        let mut hasher = self.want_sha1.as_ref().map(|_| Sha1::new());
        let mut file = self.open_part(start, hasher.as_mut()).map_err(|err| self.disk_failure(&err))?;
        // Se puede retomar después si el resultado se verifica con hash o el servidor dio un validador.
        let resumable = hasher.is_some() || self.meta.as_ref().is_some_and(|meta| meta.strong_validator().is_some());

        let mut received = start;
        self.report(received);
        let mut body = response.into_body().into_reader();
        let copied = self.receive(url, &mut body, &mut file, hasher.as_mut(), &mut received);
        drop(file);
        if let Err(mut failure) = copied {
            if !resumable {
                self.discard_part();
            }
            failure.progress = received - start >= PROGRESS_RESET;
            return Err(failure);
        }

        // Al cancelar se cierran las conexiones, y una lectura cortada así puede terminar como un cuerpo completo
        // (sin `Content-Length` el final lo marca el cierre): un archivo a medias nunca recibe el nombre final.
        batch.cancel.check().map_err(Failure::fatal)?;

        // Verificación final antes de darle el nombre definitivo.
        if total.is_some_and(|total| total != received) || self.want_size.is_some_and(|size| size != received) {
            self.discard_part();
            return Err(Failure::integrity(self.size_message()));
        }
        if let (Some(hasher), Some(want)) = (hasher, &self.want_sha1) {
            if hex_digest(hasher) != *want {
                self.discard_part();
                return Err(Failure::integrity(format!("Hash sha1 inválido para {}", self.name)));
            }
        }
        self.finish(received)
    }

    /// Copia el cuerpo al temporal por porciones: suma al hash, cuenta el progreso y respeta el límite de
    /// velocidad. `received` queda al día aunque falle.
    fn receive(&mut self, url: &str, body: &mut impl Read, file: &mut File, mut hasher: Option<&mut Sha1>, received: &mut u64) -> Attempt {
        let batch = self.batch;
        let mut slice = vec![0u8; SLICE];
        loop {
            batch.cancel.check().map_err(Failure::fatal)?;
            let count = match body.read(&mut slice) {
                // Fin del cuerpo... o la conexión que `supervise` cerró al cancelar, que despierta la lectura con
                // un final limpio en vez de un error.
                Ok(0) => return batch.cancel.check().map_err(Failure::fatal),
                Ok(count) => count,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(network_failure(url, &ureq::Error::from(err))),
            };
            // Error del disco (sin espacio, sin permiso): no tiene sentido reintentar.
            file.write_all(&slice[..count]).map_err(|err| self.disk_failure(&err))?;
            if let Some(hasher) = hasher.as_deref_mut() {
                hasher.update(&slice[..count]);
            }
            *received += count as u64;
            self.report(*received);
            throttle(count, batch.rate, batch.cancel).map_err(Failure::fatal)?;
        }
    }

    /// Cuánto del temporal ya bajado se puede reutilizar; 0 = empezar de cero (`resumeOffset`, http.js:642-662).
    fn resume_offset(&mut self, url: &str) -> u64 {
        let Ok(found) = fs::metadata(&self.part) else {
            self.meta = None;
            return 0;
        };
        let known = self.meta.as_ref().filter(|meta| meta.url == url);
        let usable = found.is_file()
            && found.len() > 0
            && !self.want_size.is_some_and(|size| found.len() > size)
            && !known.is_some_and(|meta| !meta.ranges)
            // Con hash el resultado se verifica al final; sin hash hace falta un validador de este servidor.
            && (self.want_sha1.is_some() || known.is_some_and(|meta| meta.strong_validator().is_some()));
        if usable {
            return found.len();
        }
        self.discard_part();
        0
    }

    /// Abre el temporal para escribir desde `start`; si retoma, antes pasa por el hash lo que ya estaba bajado.
    fn open_part(&self, start: u64, hasher: Option<&mut Sha1>) -> io::Result<File> {
        if start == 0 {
            return File::create(&self.part);
        }
        if let Some(hasher) = hasher {
            let hashed = hash_stream(&mut File::open(&self.part)?.take(start), hasher)?;
            if hashed != start {
                return Err(io::Error::new(ErrorKind::UnexpectedEof, "el temporal es más corto de lo esperado"));
            }
        }
        let mut file = OpenOptions::new().write(true).open(&self.part)?;
        file.set_len(start)?;
        file.seek(SeekFrom::Start(start))?;
        Ok(file)
    }

    /// `verifyFile` sobre el temporal: tamaño (el esperado y, si se pasa, `total`) y sha1.
    fn part_matches(&self, total: Option<u64>) -> bool {
        let Some(size) = file_size(&self.part) else {
            return false;
        };
        if self.want_size.is_some_and(|want| want != size) || total.is_some_and(|total| total != size) {
            return false;
        }
        match &self.want_sha1 {
            Some(want) => sha1_file(&self.part).is_ok_and(|hash| hash == *want),
            None => true,
        }
    }

    /// Le da al temporal el nombre definitivo y deja el progreso del elemento en `bytes`.
    fn finish(&mut self, bytes: u64) -> Attempt {
        rename_into_place(&self.part, &self.item.path).map_err(|err| self.disk_failure(&err))?;
        self.meta = None;
        self.report(bytes);
        Ok(())
    }

    /// Borra el temporal, olvida sus validadores y devuelve al progreso lo que este elemento había sumado.
    fn discard_part(&mut self) {
        let _ = fs::remove_file(&self.part);
        self.meta = None;
        self.report(0);
    }

    /// Deja en `bytes` lo que este elemento lleva sumado al progreso de la tanda.
    fn report(&mut self, bytes: u64) {
        if bytes != self.reported {
            let delta = signed(bytes) - signed(self.reported);
            self.reported = bytes;
            self.batch.progress.add_bytes(delta);
        }
    }

    fn size_message(&self) -> String {
        format!("Tamaño inválido para {}", self.name)
    }

    fn range_failure(&self) -> Failure {
        let message = format!("El servidor no permitió retomar {}; se descarga de nuevo.", self.name);
        Failure { progress: true, ..Failure::retryable(ErrorCode::Download, message) }
    }

    /// Error del disco al guardar (`diskError`, http.js:707-718): no se reintenta.
    fn disk_failure(&self, err: &io::Error) -> Failure {
        let name = &self.name;
        let message = match err.kind() {
            ErrorKind::StorageFull => format!("No hay espacio en el disco para guardar {name}. Liberá espacio y probá de nuevo."),
            ErrorKind::PermissionDenied | ErrorKind::ResourceBusy | ErrorKind::ReadOnlyFilesystem => format!(
                "No se pudo guardar {name}: el archivo está en uso o no hay permiso para escribirlo ({err}). Cerrá el juego o el \
                 antivirus que lo esté usando y probá de nuevo."
            ),
            _ => format!("No se pudo guardar {name} en el disco ({err})."),
        };
        Failure::fatal(Error::new(ErrorCode::Io, message))
    }
}

/// Temporal propio de este proceso para un destino: `<destino>.<pid>.part`. Termina en `.part` para que lo
/// reconozcan la limpieza de descargas viejas (modules/storage/usage.js) y el filtro de exportación
/// (modules/portability/filter.js) de Electron, y lleva el PID para no chocar con su `<destino>.part`.
fn part_path(target: &Path) -> PathBuf {
    let mut name = OsString::from(target.as_os_str());
    name.push(format!(".{}.part", std::process::id()));
    PathBuf::from(name)
}

/// PID de un sufijo `.<pid>.part`.
fn part_owner(suffix: &str) -> Option<u32> {
    suffix.strip_prefix('.')?.strip_suffix(".part")?.parse().ok()
}

/// Borra los temporales de `target` que dejó otro proceso del modo Rendimiento que ya no existe (lo mataron o se
/// cortó la luz a mitad de una descarga): con otro PID nadie los iba a retomar ni a borrar.
fn remove_stale_parts(target: &Path) {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name().and_then(|name| name.to_str())) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let own = std::process::id();
    for entry in entries.flatten() {
        let owner = entry.file_name().to_str().and_then(|found| found.strip_prefix(name)).and_then(part_owner);
        if owner.is_some_and(|pid| pid != own && !osproc::pid_alive(pid)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Renombrado atómico (`finalize`, http.js:682-699). En Windows un antivirus puede tener el archivo abierto un
/// instante: se reintenta y, como último recurso, se borra el destino antes de renombrar.
fn rename_into_place(part: &Path, target: &Path) -> io::Result<()> {
    let mut tries = 0u32;
    loop {
        let err = match fs::rename(part, target) {
            Ok(()) => return Ok(()),
            Err(err) => err,
        };
        let transient = cfg!(windows) && matches!(err.kind(), ErrorKind::PermissionDenied | ErrorKind::ResourceBusy);
        if !transient {
            return Err(err);
        }
        if tries >= 5 {
            let _ = fs::remove_file(target);
            return fs::rename(part, target);
        }
        thread::sleep(Duration::from_millis(80 << tries));
        tries += 1;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Errores de red y cabeceras
// ---------------------------------------------------------------------------------------------------------------

/// Error de conexión o de lectura (`netError`, http.js:415-423): se reintenta, salvo una dirección mal formada
/// (reintentar no la arregla: se pasa a la URL siguiente).
fn network_failure(url: &str, err: &ureq::Error) -> Failure {
    let host = host_label(url);
    let message = match err {
        ureq::Error::Timeout(_) => format!("{host} dejó de responder ({STALL_TIMEOUT_SECS} s sin recibir datos)."),
        // El pedido no se pudo ni armar. El texto de ureq repite la dirección completa, que podría llevar
        // credenciales.
        ureq::Error::BadUri(_) | ureq::Error::Http(_) => return Failure::fatal(Error::new(ErrorCode::Download, format!("No se pudo conectar con {host} (dirección inválida)."))),
        other => format!("No se pudo conectar con {host} ({other})."),
    };
    Failure::retryable(ErrorCode::Download, message)
}

/// Respuesta que no es 2xx (`httpError`, http.js:425-434): solo 5xx, 429 y 408 se reintentan.
fn http_failure(status: u16, url: &str, retry_after: Option<&str>) -> Failure {
    Failure {
        retryable: status >= 500 || status == 429 || status == 408,
        retry_after_ms: retry_after_ms(retry_after),
        gone: status == 404 || status == 410,
        ..Failure::fatal(Error::new(ErrorCode::Download, format!("HTTP {status} en {}", display_url(url))))
    }
}

fn offline_error(url: &str) -> Error {
    let host = host_label(url);
    let message = format!("El modo sin conexión está activado: no se puede conectar con {host}. Podés desactivarlo en los ajustes de descargas.");
    Error::new(ErrorCode::Offline, message)
}

/// Valor de una cabecera como texto, sin espacios alrededor; `None` si falta, está vacía o no es texto.
fn header<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(str::trim).filter(|value| !value.is_empty())
}

/// `Content-Range` ya interpretado: `bytes <start>-<end>/<total>`, con `*` para lo que no se informa.
#[derive(Debug, PartialEq, Eq)]
struct ContentRange {
    start: Option<u64>,
    total: Option<u64>,
}

fn parse_content_range(value: &str) -> Option<ContentRange> {
    let value = value.trim();
    if !value.get(..5)?.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let rest = value.get(5..)?;
    let spec = rest.trim_start();
    if spec.len() == rest.len() {
        return None;
    }
    let (range, total) = spec.split_once('/')?;
    let start = if range == "*" {
        None
    } else {
        let (first, last) = range.split_once('-')?;
        parse_digits(last)?;
        Some(parse_digits(first)?)
    };
    let total = if total == "*" { None } else { Some(parse_digits(total)?) };
    Some(ContentRange { start, total })
}

/// Número escrito solo con dígitos (como `/^\d+$/` en http.js); `None` si tiene otra cosa o no entra en `u64`.
fn parse_digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `Retry-After` en milisegundos (`retryAfterMs`, http.js:399-406): segundos o una fecha HTTP; 0 si no sirve.
fn retry_after_ms(value: Option<&str>) -> f64 {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return 0.0;
    };
    if let Ok(seconds) = value.parse::<f64>() {
        return if seconds.is_finite() { (seconds * 1000.0).max(0.0) } else { 0.0 };
    }
    match parse_http_date(value) {
        Some(at) => (at.saturating_mul(1000).saturating_sub(now_ms())).max(0) as f64,
        None => 0.0,
    }
}

/// Fecha HTTP en el formato habitual (`Sun, 06 Nov 1994 08:49:37 GMT`) → segundos desde la época Unix.
fn parse_http_date(value: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut parts = value.split_ascii_whitespace();
    let _weekday = parts.next()?;
    let (day, month, year, clock, zone) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if zone != "GMT" || parts.next().is_some() {
        return None;
    }
    let day: i64 = day.parse().ok()?;
    let month = MONTHS.iter().position(|name| name.eq_ignore_ascii_case(month))? as i64 + 1;
    let year: i64 = year.parse().ok()?;
    let mut clock = clock.split(':').map(|number| number.parse::<i64>().ok());
    let (hours, minutes, seconds) = (clock.next()??, clock.next()??, clock.next()??);
    if !(1..=31).contains(&day) || !(0..=9999).contains(&year) || hours > 23 || minutes > 59 || seconds > 60 {
        return None;
    }
    // Días desde 1970-01-01 en el calendario gregoriano, con el año empezando en marzo.
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hours * 3600 + minutes * 60 + seconds)
}

// ---------------------------------------------------------------------------------------------------------------
// URLs
// ---------------------------------------------------------------------------------------------------------------

/// La URL como la manda `fetch` (el analizador de URL de WHATWG, que usa Electron en http.js:439): en la ruta y la
/// consulta, los espacios, las comillas dobles, `<`, `>`, el acento grave, las llaves, los caracteres de control y
/// los bytes no ASCII van como `%XX`; `%`, `+`, `/`, `?` y `#` no se tocan. Sin esto `ureq` rechaza la dirección.
fn request_url(url: &str) -> Cow<'_, str> {
    let needs_escape = |byte: u8| byte <= b' ' || byte >= 0x7f || matches!(byte, b'"' | b'<' | b'>' | b'`' | b'{' | b'}');
    let path_start = url.find("://").and_then(|at| url[at + 3..].find('/').map(|slash| at + 3 + slash)).unwrap_or(url.len());
    if !url.as_bytes()[path_start..].iter().copied().any(needs_escape) {
        return Cow::Borrowed(url);
    }
    let mut escaped = String::with_capacity(url.len() + 12);
    escaped.push_str(&url[..path_start]);
    for byte in url[path_start..].bytes() {
        if needs_escape(byte) {
            escaped.push_str(&format!("%{byte:02X}"));
        } else {
            escaped.push(char::from(byte));
        }
    }
    Cow::Owned(escaped)
}

/// Parte `host[:puerto]` de una URL, sin usuario ni contraseña.
fn authority(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    (!host.is_empty()).then_some(host)
}

/// Nombre de host en minúsculas, sin puerto ni corchetes.
fn hostname(url: &str) -> Option<String> {
    let host = authority(url)?;
    let name = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split_once(']')?.0,
        None => match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        },
    };
    Some(name.to_ascii_lowercase())
}

/// Host para los mensajes (`hostOf`, http.js:239-245); si la URL no se entiende, su principio.
fn host_label(url: &str) -> String {
    match authority(url) {
        Some(host) => host.to_ascii_lowercase(),
        None => display_url(url).chars().take(80).collect(),
    }
}

/// URL para los mensajes: sin usuario, consulta ni fragmento, que podrían llevar credenciales.
fn display_url(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let url = &url[..end];
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
            format!("{scheme}://{host}{path}")
        }
        None => url.to_string(),
    }
}

/// Direcciones de la propia PC o de la red local: siguen funcionando en modo sin conexión (http.js:247-268).
fn is_local_url(url: &str) -> bool {
    let Some(host) = hostname(url) else {
        return false;
    };
    if host == "localhost" || [".localhost", ".local", ".lan", ".home.arpa"].iter().any(|suffix| host.ends_with(suffix)) {
        return true;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return is_local_ipv4(ip);
    }
    match host.parse::<Ipv6Addr>() {
        Ok(ip) => {
            let first = ip.segments()[0];
            let private = first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80;
            ip.is_loopback() || ip.is_unspecified() || private || ip.to_ipv4_mapped().is_some_and(is_local_ipv4)
        }
        Err(_) => false,
    }
}

fn is_local_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    let private = a == 10 || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b));
    a == 127 || a == 0 || private || (a == 169 && b == 254) || (a == 100 && (64..=127).contains(&b))
}

// ---------------------------------------------------------------------------------------------------------------
// Esperas, límite de velocidad y candado por destino
// ---------------------------------------------------------------------------------------------------------------

/// Toma un candado aunque otro hilo haya entrado en pánico con él: lo que protegen son contadores y listas simples.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Número al azar en [0, 1). `RandomState` cambia en cada llamada, así que alcanza sin otra dependencia.
fn random_unit() -> f64 {
    let bits = RandomState::new().build_hasher().finish();
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

/// Espera exponencial con azar, en milisegundos (`backoffDelay`, http.js:409-413): entre 0,5x y 1,5x de
/// `500 ms * 2^attempt` (tope 15 s), o lo que pidió el servidor (tope 60 s) más hasta medio segundo.
fn backoff_delay_ms(attempt: u32, retry_after_ms: f64) -> f64 {
    if retry_after_ms > 0.0 {
        return retry_after_ms.min(60_000.0) + random_unit() * 500.0;
    }
    let base = (500.0 * f64::from(1u32 << attempt.min(16))).min(15_000.0);
    base / 2.0 + random_unit() * base
}

/// Duerme `duration` mirando la cancelación cada [`CANCEL_POLL`].
fn sleep_cancellable(duration: Duration, cancel: &CancelFlag) -> Result<()> {
    let deadline = Instant::now() + duration;
    loop {
        cancel.check()?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        thread::sleep(left.min(CANCEL_POLL));
    }
}

/// Balde de fichas del límite de velocidad, compartido por todas las descargas del proceso (http.js:205-236).
struct Bucket {
    tokens: f64,
    last: Option<Instant>,
    /// Límite con el que se llenó; si cambia, el balde empieza de cero.
    rate: u64,
}

static BUCKET: Mutex<Bucket> = Mutex::new(Bucket { tokens: 0.0, last: None, rate: 0 });

/// Cada bloque recibido "gasta" sus bytes; si el balde queda en deuda, este hilo espera lo justo para devolverla.
/// Como todos comparten el balde, la suma de todas las descargas respeta `rate` (bytes por segundo; 0 = sin límite).
fn throttle(bytes: usize, rate: u64, cancel: &CancelFlag) -> Result<()> {
    if rate == 0 {
        return Ok(());
    }
    let per_second = rate as f64;
    loop {
        let (wait, spent) = {
            let mut bucket = lock(&BUCKET);
            if bucket.rate != rate {
                *bucket = Bucket { tokens: 0.0, last: None, rate };
            }
            let now = Instant::now();
            let burst = (SLICE as f64).max(per_second / 4.0);
            let elapsed = now.duration_since(*bucket.last.get_or_insert(now)).as_secs_f64();
            bucket.tokens = burst.min(bucket.tokens + elapsed * per_second);
            bucket.last = Some(now);
            if bucket.tokens > 0.0 {
                bucket.tokens -= bytes as f64;
                ((-bucket.tokens).max(0.0) / per_second, true)
            } else {
                (-bucket.tokens / per_second + 0.002, false)
            }
        };
        sleep_cancellable(Duration::from_secs_f64(wait), cancel)?;
        if spent {
            return Ok(());
        }
    }
}

/// Destinos que algún hilo del proceso está bajando ahora y aviso de que uno quedó libre.
static BUSY_PATHS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static PATH_FREED: Condvar = Condvar::new();

/// Evita que dos descargas escriban el mismo archivo a la vez (`withPathLock`, http.js:909-922): la segunda
/// espera y después encuentra el archivo ya válido.
struct PathLock {
    key: PathBuf,
    /// Hubo que esperar a que otro hilo soltara este destino.
    waited: bool,
}

impl PathLock {
    fn acquire(target: &Path, cancel: &CancelFlag) -> Result<Self> {
        let key = if cfg!(windows) { PathBuf::from(target.to_string_lossy().to_lowercase()) } else { target.to_path_buf() };
        let mut waited = false;
        let mut busy = lock(&BUSY_PATHS);
        while busy.contains(&key) {
            cancel.check()?;
            waited = true;
            busy = PATH_FREED.wait_timeout(busy, CANCEL_POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
        busy.push(key.clone());
        Ok(PathLock { key, waited })
    }
}

impl Drop for PathLock {
    fn drop(&mut self) {
        lock(&BUSY_PATHS).retain(|path| *path != self.key);
        PATH_FREED.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::io::{BufRead, BufReader};
    use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    /// Tiempos de las pruebas: esperas entre reintentos cien veces más cortas.
    const FAST: Timing = Timing { stall: Duration::from_secs(5), wait_scale: 0.01 };

    /// Las pruebas que usan el límite de velocidad comparten el balde del proceso: de a una.
    static THROTTLE_TESTS: Mutex<()> = Mutex::new(());

    // ----- Servidor HTTP de prueba (un pedido por conexión, solo en 127.0.0.1) -----

    /// Pedido que recibió el servidor (nombres de cabecera en minúsculas).
    #[derive(Debug, Clone)]
    struct Hit {
        path: String,
        headers: Vec<(String, String)>,
    }

    impl Hit {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
        }
    }

    /// Respuesta programada.
    struct Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        /// `Content-Length` que se declara; por defecto, el largo de `body`.
        declared: Option<usize>,
        /// Sin `Content-Length`: el cuerpo termina cuando se cierra la conexión.
        unsized_body: bool,
        /// Tiempo que la conexión queda abierta sin mandar nada después del cuerpo.
        hold: Duration,
    }

    impl Reply {
        fn new(status: u16, body: &[u8]) -> Self {
            Reply { status, headers: Vec::new(), body: body.to_vec(), declared: None, unsized_body: false, hold: Duration::ZERO }
        }

        fn ok(body: &[u8]) -> Self {
            Reply::new(200, body)
        }

        fn with(mut self, name: &str, value: &str) -> Self {
            self.headers.push((name.to_string(), value.to_string()));
            self
        }

        fn declaring(mut self, length: usize) -> Self {
            self.declared = Some(length);
            self
        }

        fn without_length(mut self) -> Self {
            self.unsized_body = true;
            self
        }

        fn holding(mut self, time: Duration) -> Self {
            self.hold = time;
            self
        }
    }

    /// `handler(pedido, cantidad de pedidos anteriores a la misma ruta)`.
    type Handler = dyn Fn(&Hit, usize) -> Reply + Send + Sync;

    struct Server {
        addr: SocketAddr,
        hits: Arc<Mutex<Vec<Hit>>>,
        stop: Arc<AtomicBool>,
    }

    impl Server {
        fn start(handler: impl Fn(&Hit, usize) -> Reply + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("no se pudo abrir el servidor de prueba");
            let addr = listener.local_addr().expect("sin dirección local");
            let hits = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let handler: Arc<Handler> = Arc::new(handler);
            let (shared_hits, shared_stop) = (hits.clone(), stop.clone());
            thread::spawn(move || {
                for stream in listener.incoming() {
                    if shared_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let (hits, handler) = (shared_hits.clone(), handler.clone());
                    thread::spawn(move || serve(stream, &hits, handler.as_ref()));
                }
            });
            Server { addr, hits, stop }
        }

        fn url(&self, path: &str) -> String {
            format!("http://{}{path}", self.addr)
        }

        fn hits(&self, path: &str) -> Vec<Hit> {
            lock(&self.hits).iter().filter(|hit| hit.path == path).cloned().collect()
        }

        fn total_hits(&self) -> usize {
            lock(&self.hits).len()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(self.addr);
        }
    }

    fn serve(stream: TcpStream, hits: &Mutex<Vec<Hit>>, handler: &Handler) {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
        let mut headers = Vec::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
            }
        }
        let hit = Hit { path, headers };
        let earlier = {
            let mut hits = lock(hits);
            let earlier = hits.iter().filter(|other| other.path == hit.path).count();
            hits.push(hit.clone());
            earlier
        };
        let reply = handler(&hit, earlier);
        let mut stream = reader.into_inner();
        let mut head = format!("HTTP/1.1 {} Prueba\r\nConnection: close\r\n", reply.status);
        if !reply.unsized_body {
            head.push_str(&format!("Content-Length: {}\r\n", reply.declared.unwrap_or(reply.body.len())));
        }
        for (name, value) in &reply.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&reply.body);
        let _ = stream.flush();
        thread::sleep(reply.hold);
        let _ = stream.shutdown(Shutdown::Both);
    }

    // ----- Ayudas -----

    fn item(name: &str, urls: &[String], path: PathBuf) -> DownloadItem {
        DownloadItem { name: name.to_string(), urls: urls.to_vec(), path, sha1: None, size: None }
    }

    fn checked(name: &str, urls: &[String], path: PathBuf, content: &[u8]) -> DownloadItem {
        DownloadItem { sha1: Some(sha1_of(content)), size: Some(content.len() as u64), ..item(name, urls, path) }
    }

    fn options() -> DownloadOptions {
        DownloadOptions { settings: DownloadSettings::default(), default_concurrency: 4, verify: VerifyMode::Size, label: "Prueba".to_string() }
    }

    fn run_with(items: &[DownloadItem], options: &DownloadOptions, timing: Timing) -> Result<()> {
        Batch::new(items, options, &Events::none(), &CancelFlag::new(), timing).run()
    }

    fn run(items: &[DownloadItem]) -> Result<()> {
        run_with(items, &options(), FAST)
    }

    fn sha1_of(bytes: &[u8]) -> String {
        format!("{:x}", Sha1::digest(bytes))
    }

    fn payload(length: usize) -> Vec<u8> {
        (0..length).map(|index| (index * 31 % 251) as u8).collect()
    }

    /// Temporales de descarga que quedaron en una carpeta.
    fn leftovers(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).expect("no se pudo listar la carpeta");
        let names = entries.map(|entry| entry.expect("entrada ilegible").file_name().to_string_lossy().into_owned());
        names.filter(|name| name.contains(".part")).collect()
    }

    fn progress_events(events: &Mutex<Vec<Event>>) -> Vec<DownloadProgress> {
        lock(events).iter().filter_map(|event| if let Event::Progress(progress) = event { Some(progress.clone()) } else { None }).collect()
    }

    // ----- Verificación -----

    #[test]
    fn sha1_file_hashes_in_blocks() {
        let dir = TempDir::new("files-sha1");
        let empty = dir.path().join("vacio");
        let abc = dir.path().join("abc");
        let big = dir.path().join("grande");
        fs::write(&empty, b"").unwrap();
        fs::write(&abc, b"abc").unwrap();
        let content = payload(3 * HASH_BLOCK + 17);
        fs::write(&big, &content).unwrap();

        assert_eq!(sha1_file(&empty).unwrap(), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_file(&abc).unwrap(), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(sha1_file(&big).unwrap(), sha1_of(&content));
        assert_eq!(sha1_file(&dir.path().join("no-existe")).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn is_valid_follows_http_js() {
        let dir = TempDir::new("files-valid");
        let file = dir.path().join("lib.jar");
        let empty = dir.path().join("vacio");
        fs::write(&file, b"hola").unwrap();
        fs::write(&empty, b"").unwrap();
        let hash = sha1_of(b"hola");
        let size = VerifyMode::Size;

        assert!(!is_valid(&dir.path().join("falta"), None, None, size).unwrap());
        assert!(!is_valid(dir.path(), None, None, size).unwrap(), "una carpeta no es un archivo válido");
        assert!(is_valid(&file, None, None, size).unwrap());
        assert!(is_valid(&file, None, Some(4), size).unwrap());
        assert!(!is_valid(&file, None, Some(5), size).unwrap());
        // Vacío: solo vale si se esperaba vacío. `size` 0 no se compara (http.js: `size && s !== size`).
        assert!(!is_valid(&empty, None, None, size).unwrap());
        assert!(is_valid(&empty, None, Some(0), size).unwrap());
        assert!(is_valid(&file, None, Some(0), size).unwrap());
        // En modo tamaño el hash no se mira.
        assert!(is_valid(&file, Some("0000"), Some(4), size).unwrap());

        let hashed = VerifyMode::Hash;
        assert!(is_valid(&file, Some(&hash), Some(4), hashed).unwrap());
        assert!(is_valid(&file, Some(&hash.to_uppercase()), None, hashed).unwrap());
        assert!(!is_valid(&file, Some("0000"), Some(4), hashed).unwrap());
        assert!(!is_valid(&file, Some(&hash), Some(9), hashed).unwrap(), "el tamaño se mira antes que el hash");
        // Sin hash conocido, el modo hash se comporta como el de tamaño.
        assert!(is_valid(&file, None, Some(4), hashed).unwrap());
        assert!(is_valid(&file, Some(""), Some(4), hashed).unwrap());
    }

    #[test]
    fn missing_keeps_order_and_skips_repeated_targets() {
        let dir = TempDir::new("files-missing");
        let present = dir.path().join("esta.jar");
        fs::write(&present, b"1234").unwrap();
        let items = vec![
            item("b", &[], dir.path().join("b.jar")),
            DownloadItem { size: Some(4), ..item("esta", &[], present.clone()) },
            item("a", &[], dir.path().join("a.jar")),
            item("b-repetida", &[], dir.path().join("b.jar")),
            DownloadItem { size: Some(9), ..item("otro-tamaño", &[], present.clone()) },
        ];

        let names: Vec<String> = missing(&items, VerifyMode::Size).unwrap().into_iter().map(|item| item.name).collect();
        assert_eq!(names, ["b", "a"]);
    }

    // ----- Descargas -----

    #[test]
    fn downloads_into_new_folders_and_reports_progress() {
        let content = payload(70_000);
        let body = content.clone();
        let server = Server::start(move |_, _| Reply::ok(&body));
        let dir = TempDir::new("files-basic");
        let folder = dir.path().join("a/b");
        let items: Vec<DownloadItem> = (0..3)
            .map(|n| checked(&format!("lib-{n}"), &[server.url(&format!("/lib-{n}.jar"))], folder.join(format!("lib-{n}.jar")), &content))
            .collect();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let events = Events::new(move |event| lock(&sink).push(event));

        Batch::new(&items, &options(), &events, &CancelFlag::new(), FAST).run().unwrap();

        for item in &items {
            assert_eq!(fs::read(&item.path).unwrap(), content);
        }
        assert!(leftovers(&folder).is_empty());
        let hit = &server.hits("/lib-0.jar")[0];
        assert_eq!(hit.header("user-agent"), Some(USER_AGENT));
        assert_eq!(hit.header("accept-encoding"), Some("identity"));
        assert_eq!(hit.header("range"), None);

        let progress = progress_events(&seen);
        let (first, last) = (progress.first().unwrap(), progress.last().unwrap());
        assert_eq!((first.done_files, first.total_files, first.done_bytes, first.total_bytes), (0, 3, 0, 210_000));
        assert_eq!((last.done_files, last.total_files, last.done_bytes, last.total_bytes), (3, 3, 210_000, 210_000));
        assert!(progress.iter().all(|event| event.label == "Prueba"));
        assert!(progress.windows(2).all(|pair| pair[0].done_files <= pair[1].done_files));
    }

    #[test]
    fn valid_files_are_not_requested() {
        let server = Server::start(|_, _| Reply::ok(b"nuevo"));
        let dir = TempDir::new("files-skip");
        let target = dir.path().join("lib.jar");
        fs::write(&target, b"viejo").unwrap();
        // Mismo tamaño y otro contenido: en modo tamaño vale, en modo hash se baja de nuevo.
        let items = [checked("lib", &[server.url("/lib.jar")], target.clone(), b"nuevo")];
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let events = Events::new(move |event| lock(&sink).push(event));

        Batch::new(&items, &options(), &events, &CancelFlag::new(), FAST).run().unwrap();
        assert_eq!(server.total_hits(), 0);
        assert_eq!(fs::read(&target).unwrap(), b"viejo");
        let last = progress_events(&seen).pop().unwrap();
        assert_eq!((last.done_files, last.done_bytes), (1, 5), "un archivo que ya estaba cuenta su tamaño");

        run_with(&items, &DownloadOptions { verify: VerifyMode::Hash, ..options() }, FAST).unwrap();
        assert_eq!(server.total_hits(), 1);
        assert_eq!(fs::read(&target).unwrap(), b"nuevo");
    }

    #[test]
    fn total_bytes_is_zero_when_a_size_is_unknown() {
        let server = Server::start(|_, _| Reply::ok(b"datos"));
        let dir = TempDir::new("files-total");
        let items = [checked("a", &[server.url("/a")], dir.path().join("a"), b"datos"), item("b", &[server.url("/b")], dir.path().join("b"))];
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let events = Events::new(move |event| lock(&sink).push(event));

        Batch::new(&items, &options(), &events, &CancelFlag::new(), FAST).run().unwrap();

        let last = progress_events(&seen).pop().unwrap();
        assert_eq!((last.done_files, last.done_bytes, last.total_bytes), (2, 10, 0));
    }

    #[test]
    fn wrong_hash_is_retried_once_and_leaves_nothing() {
        let server = Server::start(|_, _| Reply::ok(b"malo!"));
        let dir = TempDir::new("files-hash");
        let target = dir.path().join("lib.jar");
        let items = [checked("org.ejemplo:lib:1.0", &[server.url("/lib.jar")], target.clone(), b"bueno")];

        let err = run(&items).unwrap_err();

        assert_eq!(err.code, ErrorCode::Verify);
        assert_eq!(err.detail.as_deref(), Some("org.ejemplo:lib:1.0"));
        assert!(err.message.contains("Hash sha1 inválido"), "{}", err.message);
        assert_eq!(server.total_hits(), 2, "tras un hash incorrecto se prueba una sola vez más");
        assert!(!target.exists());
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn body_with_another_size_is_retried_once() {
        // Sin Content-Length el tamaño recién se conoce al terminar: 3 bytes donde se esperaban 5.
        let server = Server::start(|_, _| Reply::ok(b"abc").without_length());
        let dir = TempDir::new("files-short");
        let target = dir.path().join("lib.jar");
        let items = [DownloadItem { size: Some(5), ..item("lib", &[server.url("/lib.jar")], target.clone()) }];

        let err = run(&items).unwrap_err();

        assert_eq!(err.code, ErrorCode::Verify);
        assert!(err.message.contains("Tamaño inválido para lib"), "{}", err.message);
        assert_eq!(server.total_hits(), 2, "tras un tamaño incorrecto se prueba una sola vez más");
        assert!(!target.exists());
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn unsized_body_is_accepted_when_nothing_is_known() {
        let server = Server::start(|_, _| Reply::ok(b"lo que venga").without_length());
        let dir = TempDir::new("files-unsized");
        let target = dir.path().join("lib.jar");

        run(&[item("lib", &[server.url("/lib.jar")], target.clone())]).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"lo que venga");
    }

    #[test]
    fn unexpected_content_length_is_not_retried() {
        // El servidor declara 3 bytes; se esperaban 5 y no hay otra URL.
        let server = Server::start(|_, _| Reply::ok(b"abc"));
        let dir = TempDir::new("files-size");
        let target = dir.path().join("lib.jar");
        let items = [DownloadItem { size: Some(5), ..item("lib", &[server.url("/lib.jar")], target.clone()) }];

        let err = run(&items).unwrap_err();

        assert_eq!(err.code, ErrorCode::Verify);
        assert_eq!(server.total_hits(), 1, "un Content-Length distinto del esperado no se reintenta");
        assert!(!target.exists());
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn falls_back_to_the_next_url() {
        let server = Server::start(|hit, _| match hit.path.as_str() {
            "/falta.jar" => Reply::new(404, b"no esta"),
            // El servidor recibe la ruta como la manda `fetch`: con los caracteres no ASCII escapados.
            "/otro-tama%C3%B1o.jar" => Reply::ok(b"demasiado largo"),
            _ => Reply::ok(b"bueno"),
        });
        let dir = TempDir::new("files-mirror");
        let target = dir.path().join("lib.jar");
        let urls = [String::new(), server.url("/falta.jar"), server.url("/otro-tamaño.jar"), server.url("/espejo.jar")];
        let items = [checked("lib", &urls, target.clone(), b"bueno")];

        run(&items).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"bueno");
        assert_eq!(server.hits("/falta.jar").len(), 1, "un 404 no se reintenta");
        assert_eq!(server.hits("/otro-tama%C3%B1o.jar").len(), 1);
        assert_eq!(server.hits("/espejo.jar").len(), 1);
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn follows_redirects() {
        let server = Server::start(|hit, _| match hit.path.as_str() {
            "/viejo.jar" => Reply::new(302, b"").with("Location", "/nuevo.jar"),
            _ => Reply::ok(b"contenido"),
        });
        let dir = TempDir::new("files-redirect");
        let target = dir.path().join("lib.jar");

        run(&[item("lib", &[server.url("/viejo.jar")], target.clone())]).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"contenido");
        assert_eq!(server.hits("/nuevo.jar").len(), 1);
    }

    #[test]
    fn server_errors_are_retried_until_they_pass() {
        let server = Server::start(|_, earlier| match earlier {
            0 => Reply::new(503, b"ocupado"),
            1 => Reply::new(429, b"despacio").with("Retry-After", "0"),
            2 => Reply::new(408, b""),
            _ => Reply::ok(b"listo"),
        });
        let dir = TempDir::new("files-retry");
        let target = dir.path().join("lib.jar");

        run(&[item("lib", &[server.url("/lib.jar")], target.clone())]).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"listo");
        assert_eq!(server.total_hits(), 4);
    }

    #[test]
    fn gives_up_after_five_failures_in_a_row() {
        let server = Server::start(|_, _| Reply::new(500, b"roto"));
        let dir = TempDir::new("files-giveup");
        let target = dir.path().join("lib.jar");

        let err = run(&[item("lib", &[server.url("/lib.jar?clave=secreta")], target.clone())]).unwrap_err();

        assert_eq!(err.code, ErrorCode::Download);
        assert_eq!(server.total_hits(), DOWNLOAD_RETRIES as usize);
        assert!(err.message.contains("HTTP 500"), "{}", err.message);
        assert!(!err.message.contains("secreta"), "la consulta de la URL no va en el mensaje: {}", err.message);
        assert!(!target.exists());
    }

    #[test]
    fn resumes_with_range_when_the_item_has_a_hash() {
        let content = payload(300_000);
        let half = 120_000;
        let body = content.clone();
        let server = Server::start(move |hit, earlier| match (earlier, hit.header("range")) {
            // Primer pedido: promete todo, manda una parte y corta.
            (0, _) => Reply::ok(&body[..half]).declaring(body.len()),
            (_, Some(range)) => {
                let from: usize = range.trim_start_matches("bytes=").trim_end_matches('-').parse().expect("Range inesperado");
                Reply::new(206, &body[from..]).with("Content-Range", &format!("bytes {from}-{}/{}", body.len() - 1, body.len()))
            }
            _ => Reply::ok(&body),
        });
        let dir = TempDir::new("files-resume");
        let target = dir.path().join("client.jar");

        run(&[checked("client", &[server.url("/client.jar")], target.clone(), &content)]).unwrap();

        assert_eq!(fs::read(&target).unwrap(), content);
        let hits = server.hits("/client.jar");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].header("range"), Some("bytes=120000-"));
        assert_eq!(hits[1].header("if-range"), None, "sin validador del servidor no se manda If-Range");
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn resume_that_the_server_ignores_starts_over() {
        let content = payload(50_000);
        let body = content.clone();
        // El servidor no entiende Range: la segunda vez manda todo con 200.
        let server = Server::start(move |_, earlier| if earlier == 0 { Reply::ok(&body[..20_000]).declaring(body.len()) } else { Reply::ok(&body) });
        let dir = TempDir::new("files-norange");
        let target = dir.path().join("lib.jar");

        run(&[checked("lib", &[server.url("/lib.jar")], target.clone(), &content)]).unwrap();

        assert_eq!(fs::read(&target).unwrap(), content);
        assert_eq!(server.hits("/lib.jar")[1].header("range"), Some("bytes=20000-"));
    }

    #[test]
    fn without_hash_resumes_only_with_a_server_validator() {
        let content = payload(40_000);
        let body = content.clone();
        let server = Server::start(move |hit, earlier| {
            let etag = if hit.path == "/con-etag" { "\"v1\"" } else { "W/\"debil\"" };
            match (earlier, hit.header("range")) {
                (0, _) => Reply::ok(&body[..15_000]).declaring(body.len()).with("ETag", etag),
                (_, Some(_)) => Reply::new(206, &body[15_000..]).with("Content-Range", &format!("bytes 15000-{}/{}", body.len() - 1, body.len())),
                _ => Reply::ok(&body),
            }
        });
        let dir = TempDir::new("files-validator");
        let strong = dir.path().join("fuerte.bin");
        let weak = dir.path().join("debil.bin");

        run(&[item("fuerte", &[server.url("/con-etag")], strong.clone()), item("debil", &[server.url("/sin-etag")], weak.clone())]).unwrap();

        assert_eq!(fs::read(&strong).unwrap(), content);
        assert_eq!(fs::read(&weak).unwrap(), content);
        let resumed = &server.hits("/con-etag")[1];
        assert_eq!(resumed.header("range"), Some("bytes=15000-"));
        assert_eq!(resumed.header("if-range"), Some("\"v1\""));
        assert_eq!(server.hits("/sin-etag")[1].header("range"), None, "un ETag débil no alcanza para retomar");
    }

    #[test]
    fn range_not_satisfiable_with_a_complete_part_just_verifies() {
        let content = payload(30_000);
        let body = content.clone();
        // El servidor promete 10 bytes de más: el temporal queda con el archivo entero pero el intento falla.
        let server = Server::start(move |hit, _| match hit.header("range") {
            None => Reply::ok(&body).declaring(body.len() + 10),
            Some(_) => Reply::new(416, b"").with("Content-Range", &format!("bytes */{}", body.len())),
        });
        let dir = TempDir::new("files-416");
        let target = dir.path().join("lib.jar");
        let items = [DownloadItem { sha1: Some(sha1_of(&content)), ..item("lib", &[server.url("/lib.jar")], target.clone()) }];

        run(&items).unwrap();

        assert_eq!(fs::read(&target).unwrap(), content);
        assert_eq!(server.total_hits(), 2);
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn stalled_connection_is_cut_and_retried() {
        let server = Server::start(|_, earlier| {
            if earlier == 0 {
                // Manda la mitad y se queda callado con la conexión abierta.
                Reply::ok(b"mitad").declaring(10).holding(Duration::from_secs(4))
            } else {
                Reply::ok(b"mitadmitad")
            }
        });
        let dir = TempDir::new("files-stall");
        let target = dir.path().join("lib.jar");
        let started = Instant::now();

        let timing = Timing { stall: Duration::from_millis(300), ..FAST };
        run_with(&[item("lib", &[server.url("/lib.jar")], target.clone())], &options(), timing).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"mitadmitad");
        assert_eq!(server.total_hits(), 2);
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(300) && elapsed < Duration::from_secs(4), "tardó {elapsed:?}");
    }

    #[test]
    fn slow_headers_count_as_a_stall() {
        let server = Server::start(|_, earlier| {
            if earlier == 0 {
                // Acepta la conexión y tarda en contestar.
                thread::sleep(Duration::from_secs(2));
            }
            Reply::ok(b"al fin")
        });
        let dir = TempDir::new("files-slow-headers");
        let target = dir.path().join("lib.jar");

        let timing = Timing { stall: Duration::from_millis(300), ..FAST };
        run_with(&[item("lib", &[server.url("/lib.jar")], target.clone())], &options(), timing).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"al fin");
        assert_eq!(server.total_hits(), 2);
    }

    #[test]
    fn stall_error_names_the_host() {
        let server = Server::start(|_, _| Reply::ok(b"").declaring(10).holding(Duration::from_secs(3)));
        let dir = TempDir::new("files-stall-error");
        let timing = Timing { stall: Duration::from_millis(100), ..FAST };

        let err = run_with(&[item("lib", &[server.url("/lib.jar")], dir.path().join("lib.jar"))], &options(), timing).unwrap_err();

        assert_eq!(err.code, ErrorCode::Download);
        assert!(err.message.contains(&format!("{} dejó de responder", server.addr)), "{}", err.message);
        assert_eq!(server.total_hits(), DOWNLOAD_RETRIES as usize);
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn compressed_answer_is_rejected() {
        let server = Server::start(|hit, _| match hit.path.as_str() {
            "/gzip" => Reply::ok(b"\x1f\x8b").with("Content-Encoding", "gzip"),
            _ => Reply::ok(b"plano"),
        });
        let dir = TempDir::new("files-gzip");
        let target = dir.path().join("lib.jar");

        run(&[item("lib", &[server.url("/gzip"), server.url("/plano")], target.clone())]).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"plano");
        assert_eq!(server.hits("/gzip").len(), 1);
    }

    #[test]
    fn offline_blocks_internet_but_not_local_addresses() {
        let server = Server::start(|_, _| Reply::ok(b"local"));
        let dir = TempDir::new("files-offline");
        let local = dir.path().join("local.jar");
        let remote = dir.path().join("remoto.jar");
        let present = dir.path().join("esta.jar");
        fs::write(&present, b"ya esta").unwrap();
        let offline = DownloadOptions { settings: DownloadSettings { offline: true, ..DownloadSettings::default() }, ..options() };
        let internet = ["https://descargas.ejemplo.invalid/lib.jar".to_string()];

        // Con todo en disco no hay nada que bajar: el modo sin conexión no molesta.
        run_with(&[item("esta", &internet, present)], &offline, FAST).unwrap();

        let started = Instant::now();
        let items = [item("remoto", &internet, remote.clone()), item("local", &[server.url("/local.jar")], local.clone())];
        let err = run_with(&items, &offline, FAST).unwrap_err();

        assert_eq!(err.code, ErrorCode::Offline);
        assert!(err.message.contains("descargas.ejemplo.invalid"), "{}", err.message);
        assert!(started.elapsed() < Duration::from_secs(4), "no debe tocar la red");
        assert!(!remote.exists());
        assert_eq!(fs::read(&local).unwrap(), b"local");
    }

    #[test]
    fn item_without_urls_is_a_missing_library() {
        let dir = TempDir::new("files-nourl");
        let present = dir.path().join("generada.jar");
        fs::write(&present, b"hecha por el instalador").unwrap();

        run(&[item("net.minecraftforge:forge:1.0:client", &[], present)]).unwrap();
        let err = run(&[item("net.minecraftforge:forge:1.0:extra", &[String::new()], dir.path().join("falta.jar"))]).unwrap_err();

        assert_eq!(err.code, ErrorCode::LibraryMissing);
        assert_eq!(err.detail.as_deref(), Some("net.minecraftforge:forge:1.0:extra"));
        assert!(err.needs_quality());
    }

    #[test]
    fn failures_are_collected_and_the_rest_still_downloads() {
        let server = Server::start(|hit, _| if hit.path.starts_with("/bien") { Reply::ok(b"ok") } else { Reply::new(404, b"") });
        let dir = TempDir::new("files-aggregate");
        let items = [
            item("primera", &[server.url("/mal-1")], dir.path().join("1")),
            item("segunda", &[server.url("/bien-2")], dir.path().join("2")),
            item("tercera", &[server.url("/mal-3")], dir.path().join("3")),
            item("cuarta", &[server.url("/bien-4")], dir.path().join("4")),
        ];
        let one_by_one = DownloadOptions { default_concurrency: 1, ..options() };

        let err = run_with(&items, &one_by_one, FAST).unwrap_err();

        assert_eq!(err.code, ErrorCode::LibraryMissing, "ningún servidor lo tiene");
        assert!(err.message.starts_with("No se pudieron descargar 2 archivos. Primero: primera (HTTP 404 en "), "{}", err.message);
        assert_eq!(err.detail.as_deref(), Some("primera"));
        assert_eq!(fs::read(dir.path().join("2")).unwrap(), b"ok");
        assert_eq!(fs::read(dir.path().join("4")).unwrap(), b"ok");

        let single = run_with(&items[..2], &one_by_one, FAST).unwrap_err();
        assert!(single.message.starts_with("No se pudo descargar 1 archivo: primera ("), "{}", single.message);
    }

    /// Forge de formato viejo declara su jar con una URL de maven donde ese archivo no existe (lo arma el
    /// instalador): si falta, hay que derivar al modo Calidad en vez de mostrar un error de descarga.
    #[test]
    fn a_file_no_server_has_is_a_missing_library() {
        let server = Server::start(|hit, _| match hit.path.as_str() {
            "/caido.jar" => Reply::new(503, b""),
            "/ya-no.jar" => Reply::new(410, b""),
            _ => Reply::new(404, b""),
        });
        let dir = TempDir::new("files-gone");
        let name = "net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10";

        let err = run(&[item(name, &[server.url("/maven/forge.jar"), server.url("/ya-no.jar")], dir.path().join("forge.jar"))]).unwrap_err();
        assert_eq!(err.code, ErrorCode::LibraryMissing);
        assert!(err.needs_quality());
        assert_eq!(err.detail.as_deref(), Some(name));
        assert!(err.message.contains("HTTP 410") && err.message.contains("ningún servidor tiene"), "{}", err.message);

        // Con un fallo que no es "no existe" (servidor caído, red) sigue siendo un error de descarga.
        let err = run(&[item(name, &[server.url("/maven/forge.jar"), server.url("/caido.jar")], dir.path().join("forge.jar"))]).unwrap_err();
        assert_eq!(err.code, ErrorCode::Download);
        let err = run(&[item(name, &[server.url("/caido.jar"), server.url("/maven/forge.jar")], dir.path().join("forge.jar"))]).unwrap_err();
        assert_eq!(err.code, ErrorCode::Download);
        assert!(leftovers(dir.path()).is_empty());
    }

    /// `net.fabricmc:intermediary:1.14 Pre-Release 5`: la ruta maven lleva espacios.
    #[test]
    fn urls_are_escaped_like_fetch_does() {
        let escaped = "/net/fabricmc/intermediary/1.14%20Pre-Release%205/intermediary-1.14%20Pre-Release%205.jar";
        let server = Server::start(move |hit, _| if hit.path == escaped { Reply::ok(b"intermediary") } else { Reply::new(400, b"") });
        let dir = TempDir::new("files-espacios");
        let target = dir.path().join("intermediary.jar");
        let url = server.url("/net/fabricmc/intermediary/1.14 Pre-Release 5/intermediary-1.14 Pre-Release 5.jar");

        run(&[item("net.fabricmc:intermediary:1.14 Pre-Release 5", &[url], target.clone())]).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"intermediary");
        assert_eq!(server.hits(escaped).len(), 1);

        assert_eq!(request_url("https://maven.fabricmc.net/a/b-1.0.jar"), "https://maven.fabricmc.net/a/b-1.0.jar");
        assert!(matches!(request_url("https://maven.fabricmc.net/a/b-1.0.jar"), Cow::Borrowed(_)));
        assert_eq!(request_url("http://h:1/a b/\"c\"<d>`e`{f}/ñ\u{7f}\t"), "http://h:1/a%20b/%22c%22%3Cd%3E%60e%60%7Bf%7D/%C3%B1%7F%09");
        assert_eq!(request_url("http://h/ya%20hecho+mas/x?q=a b#frag"), "http://h/ya%20hecho+mas/x?q=a%20b#frag", "`%`, `+`, `?` y `#` no se tocan");
        assert_eq!(request_url("http://sin-ruta"), "http://sin-ruta");
    }

    /// Una dirección que ni así se puede armar no se reintenta cinco veces: se pasa a la siguiente.
    #[test]
    fn a_malformed_address_is_not_retried() {
        let server = Server::start(|_, _| Reply::ok(b"espejo"));
        let dir = TempDir::new("files-direccion");
        let target = dir.path().join("lib.jar");
        let started = Instant::now();
        run_with(&[item("lib", &["http://[mal/lib.jar".to_string(), server.url("/lib.jar")], target.clone())], &options(), Timing { wait_scale: 1.0, ..FAST }).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"espejo");
        assert!(started.elapsed() < Duration::from_millis(400), "sin esperas de reintento: {:?}", started.elapsed());
    }

    #[test]
    fn repeated_target_is_downloaded_once() {
        let server = Server::start(|_, _| {
            thread::sleep(Duration::from_millis(60));
            Reply::ok(b"unico")
        });
        let dir = TempDir::new("files-duplicate");
        let target = dir.path().join("lib.jar");
        let once = checked("lib", &[server.url("/lib.jar")], target.clone(), b"unico");
        let items = [once.clone(), once];

        run(&items).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"unico");
        assert_eq!(server.total_hits(), 1);
    }

    #[test]
    fn concurrency_never_exceeds_the_settings_limit() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (inside, highest) = (active.clone(), peak.clone());
        let server = Server::start(move |_, _| {
            highest.fetch_max(inside.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(80));
            inside.fetch_sub(1, Ordering::SeqCst);
            Reply::ok(b"x")
        });
        let dir = TempDir::new("files-concurrency");
        let items: Vec<DownloadItem> =
            (0..6).map(|n| item(&format!("f{n}"), &[server.url(&format!("/f{n}"))], dir.path().join(format!("f{n}")))).collect();
        let two_at_once = DownloadSettings { concurrency: 2, ..DownloadSettings::default() };
        let limited = DownloadOptions { settings: two_at_once, default_concurrency: 8, ..options() };

        run_with(&items, &limited, FAST).unwrap();

        assert_eq!(peak.load(Ordering::SeqCst), 2);
        assert_eq!(server.total_hits(), 6);
    }

    #[test]
    fn worker_count_matches_download_all_in_http_js() {
        let with = |concurrency| DownloadSettings { concurrency, ..DownloadSettings::default() };
        assert_eq!(worker_count(&with(0), 16, 100), 16);
        assert_eq!(worker_count(&with(0), 32, 100), 32);
        assert_eq!(worker_count(&with(4), 16, 100), 4, "el cupo de los ajustes manda");
        assert_eq!(worker_count(&with(64), 16, 100), 16, "pero no sube lo que pide quien llama");
        assert_eq!(worker_count(&with(0), 0, 100), DEFAULT_CONCURRENCY as usize);
        assert_eq!(worker_count(&with(8), 0, 100), 8);
        assert_eq!(worker_count(&with(1000), 1000, 1000), MAX_CONCURRENCY as usize);
        assert_eq!(worker_count(&with(0), 16, 3), 3, "nunca más hilos que archivos");
        assert_eq!(worker_count(&with(0), 16, 0), 1);
    }

    #[test]
    fn speed_limit_is_respected() {
        let _serial = lock(&THROTTLE_TESTS);
        let content = payload(96 * 1024);
        let body = content.clone();
        let server = Server::start(move |_, _| Reply::ok(&body));
        let dir = TempDir::new("files-throttle");
        let target = dir.path().join("lento.bin");
        let limited = DownloadOptions { settings: DownloadSettings { max_kbps: 64, ..DownloadSettings::default() }, ..options() };
        let started = Instant::now();

        run_with(&[checked("lento", &[server.url("/lento.bin")], target.clone(), &content)], &limited, FAST).unwrap();

        // 96 KiB a 64 KiB/s con una ráfaga inicial de 16 KiB: más de un segundo.
        assert!(started.elapsed() >= Duration::from_millis(1000), "tardó {:?}", started.elapsed());
        assert_eq!(fs::read(&target).unwrap(), content);
    }

    #[test]
    fn cancelling_stops_and_removes_the_partial_file() {
        let _serial = lock(&THROTTLE_TESTS);
        let content = payload(512 * 1024);
        let body = content.clone();
        let server = Server::start(move |_, _| Reply::ok(&body));
        let dir = TempDir::new("files-cancel");
        let target = dir.path().join("grande.bin");
        let items = [checked("grande", &[server.url("/grande.bin")], target.clone(), &content)];
        // A 16 KiB/s tardaría medio minuto: da tiempo a cancelar en plena descarga.
        let slow = DownloadOptions { settings: DownloadSettings { max_kbps: 16, ..DownloadSettings::default() }, ..options() };
        let cancel = CancelFlag::new();
        let trigger = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            trigger.cancel();
        });
        let started = Instant::now();

        let err = Batch::new(&items, &slow, &Events::none(), &cancel, FAST).run().unwrap_err();
        canceller.join().unwrap();

        assert_eq!(err.code, ErrorCode::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5), "tardó {:?}", started.elapsed());
        assert!(!target.exists());
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn cancelling_does_not_wait_for_a_stalled_connection() {
        // El servidor manda una parte y se queda callado; el corte por falta de datos está lejos (20 s).
        let server = Server::start(|_, _| Reply::ok(b"mitad").declaring(10).holding(Duration::from_secs(8)));
        let dir = TempDir::new("files-cancel-stall");
        let target = dir.path().join("lib.jar");
        let items = [item("lib", &[server.url("/lib.jar")], target.clone())];
        let cancel = CancelFlag::new();
        let trigger = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            trigger.cancel();
        });
        let started = Instant::now();

        let err = Batch::new(&items, &options(), &Events::none(), &cancel, Timing { stall: Duration::from_secs(20), ..FAST }).run().unwrap_err();
        canceller.join().unwrap();

        assert_eq!(err.code, ErrorCode::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(4), "tardó {:?}", started.elapsed());
        assert!(!target.exists());
        assert!(leftovers(dir.path()).is_empty());
    }

    /// Sin `Content-Length` el cuerpo termina cuando se cierra la conexión; cancelar la cierra, y esa lectura
    /// cortada no puede pasar por una descarga completa (sin sha1 ni tamaño no habría con qué notarlo después).
    #[test]
    fn cancelling_a_body_without_length_never_leaves_a_truncated_file() {
        let server = Server::start(|_, _| Reply::ok(b"mitad-del-jar").without_length().holding(Duration::from_secs(8)));
        let dir = TempDir::new("files-cancel-sin-largo");
        let target = dir.path().join("lib.jar");
        let items = [item("lib", &[server.url("/lib.jar")], target.clone())];
        let cancel = CancelFlag::new();
        let trigger = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            trigger.cancel();
        });
        let started = Instant::now();

        let err = Batch::new(&items, &options(), &Events::none(), &cancel, Timing { stall: Duration::from_secs(20), ..FAST }).run().unwrap_err();
        canceller.join().unwrap();

        assert_eq!(err.code, ErrorCode::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(4), "tardó {:?}", started.elapsed());
        assert!(!target.exists(), "quedó un archivo truncado con el nombre final");
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn cancelled_before_starting_does_nothing() {
        let server = Server::start(|_, _| Reply::ok(b"x"));
        let dir = TempDir::new("files-precancel");
        let cancel = CancelFlag::new();
        cancel.cancel();

        let items = [item("lib", &[server.url("/lib.jar")], dir.path().join("lib.jar"))];
        let err = download_all(&items, &options(), &Events::none(), &cancel).unwrap_err();

        assert_eq!(err.code, ErrorCode::Cancelled);
        assert_eq!(server.total_hits(), 0);
        assert!(download_all(&[], &options(), &Events::none(), &CancelFlag::new()).is_ok());
    }

    // ----- Piezas sueltas -----

    #[test]
    fn local_addresses_like_http_js() {
        for url in [
            "http://localhost:8080/x",
            "http://LOCALHOST/x",
            "http://nas.local/x",
            "http://caja.lan/x",
            "http://router.home.arpa/x",
            "http://127.0.0.1:1234/x",
            "http://10.1.2.3/x",
            "http://192.168.1.10/x",
            "http://172.16.0.1/x",
            "http://172.31.255.255/x",
            "http://169.254.1.1/x",
            "http://100.64.0.1/x",
            "http://0.0.0.0/x",
            "http://[::1]:8080/x",
            "http://[fd12:3456::1]/x",
            "http://[fe80::1]/x",
            "http://[::ffff:192.168.0.2]/x",
            "http://usuario:clave@localhost/x",
        ] {
            assert!(is_local_url(url), "{url} debería ser local");
        }
        for url in [
            "https://resources.download.minecraft.net/ab/abcdef",
            "https://libraries.minecraft.net/x.jar",
            "http://172.32.0.1/x",
            "http://100.128.0.1/x",
            "http://192.169.0.1/x",
            "http://[2606:4700::1]/x",
            "http://localhost.ejemplo.com/x",
            "http://ejemplo.com/localhost",
            "no es una url",
            "",
        ] {
            assert!(!is_local_url(url), "{url} no debería ser local");
        }
    }

    #[test]
    fn urls_in_messages_carry_no_credentials() {
        assert_eq!(host_label("https://Maven.Ejemplo.org:8443/a/b.jar?x=1"), "maven.ejemplo.org:8443");
        assert_eq!(host_label("https://usuario:clave@maven.ejemplo.org/a"), "maven.ejemplo.org");
        assert_eq!(host_label("sin esquema"), "sin esquema");
        assert_eq!(display_url("https://usuario:clave@cdn.ejemplo.org/a/b.jar?token=abc#parte"), "https://cdn.ejemplo.org/a/b.jar");
        assert_eq!(display_url("https://cdn.ejemplo.org"), "https://cdn.ejemplo.org");
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range("bytes 100-299/300"), Some(ContentRange { start: Some(100), total: Some(300) }));
        assert_eq!(parse_content_range(" BYTES  5-9/* "), Some(ContentRange { start: Some(5), total: None }));
        assert_eq!(parse_content_range("bytes */300"), Some(ContentRange { start: None, total: Some(300) }));
        for bad in ["", "bytes", "bytes100-299/300", "items 1-2/3", "bytes 1-/3", "bytes -2/3", "bytes 1-2", "bytes 1-2/x", "bytes a-b/3"] {
            assert_eq!(parse_content_range(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn retry_after_in_seconds_or_as_a_date() {
        assert_eq!(retry_after_ms(None), 0.0);
        assert_eq!(retry_after_ms(Some("")), 0.0);
        assert_eq!(retry_after_ms(Some("3")), 3000.0);
        assert_eq!(retry_after_ms(Some(" 1.5 ")), 1500.0);
        assert_eq!(retry_after_ms(Some("-4")), 0.0);
        assert_eq!(retry_after_ms(Some("pronto")), 0.0);
        assert_eq!(retry_after_ms(Some("Sun, 06 Nov 1994 08:49:37 GMT")), 0.0, "una fecha pasada no hace esperar");
        let future = retry_after_ms(Some("Fri, 01 Jan 2100 00:00:00 GMT"));
        assert!(future > 1000.0 * 86_400.0 * 365.0 * 50.0, "{future}");

        assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse_http_date("Tue, 29 Feb 2000 12:00:00 GMT"), Some(951_825_600));
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 UTC"), None);
        assert_eq!(parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"), None);
    }

    #[test]
    fn backoff_grows_with_jitter_and_respects_retry_after() {
        for (attempt, base) in [(0, 500.0), (1, 1000.0), (2, 2000.0), (4, 8000.0), (5, 15_000.0), (30, 15_000.0)] {
            for _ in 0..50 {
                let wait = backoff_delay_ms(attempt, 0.0);
                assert!(wait >= base / 2.0 && wait < base * 1.5, "intento {attempt}: {wait}");
            }
        }
        for _ in 0..50 {
            let asked = backoff_delay_ms(0, 2000.0);
            assert!((2000.0..2500.0).contains(&asked), "{asked}");
            let capped = backoff_delay_ms(0, 3_600_000.0);
            assert!((60_000.0..60_500.0).contains(&capped), "{capped}");
        }
        let samples: Vec<f64> = (0..20).map(|_| random_unit()).collect();
        assert!(samples.iter().all(|value| (0.0..1.0).contains(value)));
        assert!(samples.iter().any(|value| *value != samples[0]), "el azar no puede dar siempre lo mismo");
    }

    #[test]
    fn part_file_is_named_after_the_process() {
        let part = part_path(Path::new("/datos/libraries/a/b.jar"));
        assert_eq!(part, PathBuf::from(format!("/datos/libraries/a/b.jar.{}.part", std::process::id())));
        // Termina en `.part`: es lo que miran la limpieza y el filtro de exportación de Electron.
        assert!(part.to_string_lossy().ends_with(".part"));
        assert_eq!(part_owner(".1234.part"), Some(1234));
        for other in [".part", ".x.part", ".1234.part.bak", "1234.part", ".1234.tmp", ""] {
            assert_eq!(part_owner(other), None, "{other:?}");
        }
    }

    /// Un proceso que murió a mitad de una descarga deja su temporal; el siguiente lo borra al bajar ese archivo.
    #[test]
    fn stale_part_files_of_dead_processes_are_removed() {
        let server = Server::start(|_, _| Reply::ok(b"completo"));
        let dir = TempDir::new("files-huerfanos");
        let target = dir.path().join("b-1.jar");
        let dead = dir.path().join(format!("b-1.jar.{}.part", u32::MAX - 1));
        let electron = dir.path().join("b-1.jar.part");
        let other_target = dir.path().join(format!("b-10.jar.{}.part", u32::MAX - 1));
        let init = dir.path().join("b-1.jar.1.part");
        for file in [&dead, &electron, &other_target, &init] {
            fs::write(file, b"a medias").unwrap();
        }

        run(&[item("b", &[server.url("/b-1.jar")], target.clone())]).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"completo");
        assert!(!dead.exists(), "el temporal del proceso muerto se borra");
        assert!(electron.exists(), "el `.part` de Electron no es de este programa");
        assert!(other_target.exists(), "el de otro destino se borra cuando se baje ese destino");
        assert!(init.exists(), "el de un proceso vivo (PID 1) no se toca");
    }
}
