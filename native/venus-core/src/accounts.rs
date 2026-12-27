//! Cuentas: lectura de `data/accounts.json` (sin descifrar nada) y sesión de juego.
//! Fuente: src/main/core/accounts.js (load: 69-77; list: 102-106; getLaunchAccount: 422-451),
//! docs/contrato/cuentas.md, docs/contrato/msa-auth.md y docs/protocolo-modos.md §1 (ayudante `--venus-auth`).
//!
//! Reglas duras:
//! - Nunca se escribe accounts.json ni secure.json, y nunca se descifra ni se copia `refresh` ni `token`: de esos
//!   campos solo se mira si existen y su prefijo (`enc:`, `mem:`).
//! - El token que devuelve el ayudante vive solo en un `Secret` en memoria: no va a disco, a variables de entorno,
//!   a logs ni a mensajes de error.

use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::jsonio;
use crate::model::{wipe, wipe_bytes, AccountIssue, AccountKind, AccountState, AccountSummary, AccountsView, CancelFlag, Error, ErrorCode, GameSession, QualityTarget, Result, Secret};
use crate::osproc;
use crate::paths::Paths;

/// Nombre del archivo dentro de `data/`.
pub const FILE: &str = "accounts.json";
/// Prefijo de la única línea de stdout del ayudante que se interpreta (protocolo §1.3).
pub const HELPER_PREFIX: &str = "VENUS-AUTH ";
/// Tiempo máximo que se espera al ayudante antes de matarlo (protocolo §1.5).
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(90);

/// Espera, una vez que el ayudante ya respondió, a que cierre su salida y a que termine. Los procesos auxiliares
/// de Chromium heredan el pipe y pueden tardar en salir: pasado este tiempo se usa la respuesta y se los mata.
const EXIT_GRACE: Duration = Duration::from_secs(3);
/// Cada cuánto se mira la cancelación mientras se espera al ayudante.
const CANCEL_POLL: Duration = Duration::from_millis(100);
/// Tope de la salida del ayudante que se guarda. La respuesta es una línea de pocos KB; con más que esto no es
/// el ayudante. El búfer tiene tamaño fijo para que nunca se reubique dejando copias del token sin borrar.
const MAX_OUTPUT: usize = 256 * 1024;
/// Largo máximo de un `code` del ayudante que se acepta como dato técnico.
const MAX_CODE_LEN: usize = 40;

const TIMEOUT_MESSAGE: &str = "El inicio de sesión con Microsoft tardó demasiado. Probá de nuevo.";

/// Una llamada al ayudante por vez (protocolo §1.1): dos renovaciones a la vez pueden invalidar el token de
/// renovación de la cuenta.
static HELPER_TURN: Mutex<()> = Mutex::new(());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------------------------------------------
// accounts.json
// ---------------------------------------------------------------------------------------------------------------

/// Lee `data/accounts.json`:
/// - archivo ausente o ilegible → vista vacía (Electron hace `readJson(FILE(), null) || {}`);
/// - `accounts`: se descartan las entradas sin `id` (accounts.js:76); `kind` = `Msa` si `type == "msa"`, si no `Offline`;
/// - `active`: índice de la cuenta cuyo `id` es `selected`; si ninguna coincide, 0; sin cuentas, `None`;
/// - `client_id`: `clientId` de la raíz si es un texto no vacío (lo que Electron toma con `data.clientId || …`);
/// - `expires_at` y `xuid` solo en cuentas Microsoft;
/// - `state` de una cuenta Microsoft: `needsLogin` verdadero → `NeedsQuality(NeedsLogin)`; sin `refresh` →
///   `NeedsQuality(NoRefreshToken)`; `refresh` o `token` con prefijo `mem:` → `NeedsQuality(SecretInMemory)`;
///   si no `Ready`. Las cuentas sin conexión siempre están `Ready`.
pub fn load(paths: &Paths) -> Result<AccountsView> {
    let Ok(Some(mut text)) = jsonio::read_text(&paths.data(FILE)) else {
        return Ok(AccountsView::default());
    };
    let parsed = jsonio::parse_text(&text);
    // Un archivo viejo puede traer secretos sin cifrar (`raw:` o texto plano, cipher.js:30-31): lo leído no se
    // deja en memoria sin borrar.
    wipe(&mut text);
    let Ok(mut data) = parsed else {
        return Ok(AccountsView::default());
    };
    let view = view_of(&data);
    scrub_secrets(&mut data);
    Ok(view)
}

fn view_of(data: &Value) -> AccountsView {
    let entries: Vec<&Value> = match data.get("accounts").and_then(Value::as_array) {
        Some(list) => list.iter().filter(|entry| entry.is_object() && scalar_text(entry.get("id")).is_some()).collect(),
        None => Vec::new(),
    };
    let selected = data.get("selected");
    let active = (!entries.is_empty()).then(|| entries.iter().position(|entry| selected.is_some_and(|id| strict_eq(&entry["id"], id))).unwrap_or(0));
    AccountsView { accounts: entries.iter().map(|entry| summary(entry)).collect(), active, client_id: scalar_text(data.get("clientId")) }
}

fn summary(account: &Value) -> AccountSummary {
    let text = |key: &str| account.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    let msa = account.get("type").and_then(Value::as_str) == Some("msa");
    AccountSummary {
        id: scalar_text(account.get("id")).unwrap_or_default(),
        kind: if msa { AccountKind::Msa } else { AccountKind::Offline },
        name: text("name"),
        uuid: text("uuid"),
        added_at: millis(account.get("addedAt")).unwrap_or(0),
        expires_at: if msa { millis(account.get("expiresAt")) } else { None },
        xuid: if msa { scalar_text(account.get("xuid")) } else { None },
        state: if msa { msa_state(account) } else { AccountState::Ready },
    }
}

/// Estado de una cuenta Microsoft. De `refresh` y `token` solo se mira si están y con qué prefijo.
fn msa_state(account: &Value) -> AccountState {
    let secret = |key: &str| account.get(key).and_then(Value::as_str).filter(|value| !value.is_empty());
    let in_memory = |key: &str| secret(key).is_some_and(|value| value.starts_with("mem:"));
    if truthy(account.get("needsLogin")) {
        AccountState::NeedsQuality(AccountIssue::NeedsLogin)
    } else if secret("refresh").is_none() {
        AccountState::NeedsQuality(AccountIssue::NoRefreshToken)
    } else if in_memory("refresh") || in_memory("token") {
        AccountState::NeedsQuality(AccountIssue::SecretInMemory)
    } else {
        AccountState::Ready
    }
}

/// Pone a cero `refresh` y `token` del JSON ya interpretado antes de soltarlo.
fn scrub_secrets(data: &mut Value) {
    let Some(list) = data.get_mut("accounts").and_then(Value::as_array_mut) else {
        return;
    };
    for account in list {
        for key in ["refresh", "token"] {
            if let Some(Value::String(secret)) = account.get_mut(key) {
                wipe(secret);
            }
        }
    }
}

/// Valor "truthy" de JavaScript.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

/// Texto de un valor que Electron usa con `valor || …` y `String(valor)`: un texto no vacío o un número distinto
/// de cero (accounts.js:450 admite un `xuid` numérico). Cualquier otra cosa vale como ausente.
fn scalar_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => match number.as_f64().filter(|f| *f != 0.0)? {
            // JavaScript escribe 7.0 como "7".
            float if float.fract() == 0.0 && float.abs() < 9.0e15 => Some(format!("{float:.0}")),
            _ => Some(number.to_string()),
        },
        _ => None,
    }
}

/// `a === b` de JavaScript entre valores escalares (accounts.js:104 compara `id` con `selected`).
fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        _ => false,
    }
}

/// Milisegundos de un número de JSON; `None` si falta o no es un número.
fn millis(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_number()?;
    number.as_i64().or_else(|| number.as_f64().map(|f| f as i64))
}

// ---------------------------------------------------------------------------------------------------------------
// Sesiones
// ---------------------------------------------------------------------------------------------------------------

/// Sesión de una cuenta sin conexión: `GameSession::offline` con `name` y `uuid` del archivo y el `client_id` de la
/// vista. Sin red ni Electron. `Err(InvalidData)` si la cuenta no es `Offline`.
pub fn offline_session(view: &AccountsView, account: &AccountSummary) -> Result<GameSession> {
    if account.kind != AccountKind::Offline {
        return Err(Error::new(ErrorCode::InvalidData, "La sesión de una cuenta de Microsoft se pide al modo Calidad.").with_detail(account.id.clone()));
    }
    Ok(GameSession::offline(&account.id, &account.name, &account.uuid, view.client_id.as_deref()))
}

/// Interpreta la salida estándar del ayudante (protocolo §1.3): busca la ÚLTIMA línea que empieza con
/// [`HELPER_PREFIX`] e ignora todas las demás (Chromium puede escribir ruido).
/// - Sin esa línea, JSON inválido o `v` distinto de 1 → `Err(HelperUnavailable)`.
/// - `{"v":1,"ok":true,"account":{id,type,name,uuid,accessToken,clientId,xuid},"expiresAt":<ms>}` → `GameSession`
///   (`kind = Msa` salvo que `type` sea `"offline"`; `xuid` y `clientId` vacíos → `"0"`; una sesión de Microsoft sin
///   `expiresAt` vale como vencida). Falta `accessToken`, `name` o `uuid` → `Err(HelperUnavailable)`.
/// - `{"v":1,"ok":false,"code":"..."}`, según `code`: `sessionExpired` y `keyringUnavailable` →
///   `Err(SessionExpired)` (hay que iniciar sesión en el modo Calidad); `noAccount` y `notFound` → `Err(NoAccount)`;
///   `timeout` → `Err(HelperTimeout)`; cualquier otro → `Err(AuthFailed)`. El `code` va en `Error::detail` (un
///   código ausente o que no parece un identificador vale `internal`); `message` del ayudante se ignora (el texto
///   para el usuario se arma acá, en español, según el código).
///
/// Ningún error incluye el contenido de la línea.
pub fn parse_helper_output(stdout: &str) -> Result<GameSession> {
    parse_output(stdout.as_bytes())
}

/// Contenido (sin el prefijo) de la última línea de respuesta del ayudante.
fn helper_line(output: &[u8]) -> Option<&[u8]> {
    let line = output.split(|byte| *byte == b'\n').rev().find_map(|line| line.strip_prefix(HELPER_PREFIX.as_bytes()))?;
    Some(line.strip_suffix(b"\r").unwrap_or(line))
}

/// Verdadero si la salida ya trae una línea de respuesta entera (terminada en salto de línea).
fn has_complete_line(output: &[u8]) -> bool {
    output.iter().rposition(|byte| *byte == b'\n').is_some_and(|end| helper_line(&output[..end]).is_some())
}

/// El ejecutable no tiene el ayudante o respondió otra cosa. `why` es un dato técnico fijo, nunca parte de la salida.
fn unavailable(why: &str) -> Error {
    Error::new(ErrorCode::HelperUnavailable, "El modo Calidad no respondió al pedido de sesión. Abrilo una vez y volvé a intentar.").with_detail(why)
}

fn parse_output(output: &[u8]) -> Result<GameSession> {
    let line = helper_line(output).ok_or_else(|| unavailable("sin línea VENUS-AUTH"))?;
    let mut json: Value = serde_json::from_slice(line).map_err(|_| unavailable("JSON inválido"))?;
    // El token pasa a un `Secret` antes de mirar nada más: cualquier salida temprana lo borra.
    let token = match json.get_mut("account").and_then(|account| account.get_mut("accessToken")).map(Value::take) {
        Some(Value::String(token)) => Secret::new(token),
        _ => Secret::new(""),
    };
    if json.get("v").and_then(Value::as_u64) != Some(1) {
        return Err(unavailable("versión de respuesta desconocida"));
    }
    match json.get("ok").and_then(Value::as_bool) {
        Some(true) => session_of(&json, token),
        Some(false) => Err(helper_error(json.get("code").and_then(Value::as_str))),
        None => Err(unavailable("respuesta sin resultado")),
    }
}

fn session_of(json: &Value, token: Secret) -> Result<GameSession> {
    let account = json.get("account").unwrap_or(&Value::Null);
    let field = |key: &str| account.get(key).and_then(Value::as_str).filter(|value| !value.is_empty());
    let (Some(name), Some(uuid), false) = (field("name"), field("uuid"), token.is_empty()) else {
        return Err(unavailable("respuesta incompleta"));
    };
    // El ayudante solo se usa con cuentas Microsoft; si devolviera una sin conexión se respeta su `type`, como launch.js:169-172.
    let kind = if field("type") == Some("offline") { AccountKind::Offline } else { AccountKind::Msa };
    Ok(GameSession {
        kind,
        account_id: field("id").unwrap_or_default().to_string(),
        name: name.to_string(),
        uuid: uuid.to_string(),
        access_token: token,
        client_id: scalar_text(account.get("clientId")).unwrap_or_else(|| "0".to_string()),
        xuid: scalar_text(account.get("xuid")).unwrap_or_else(|| "0".to_string()),
        // Sin `expiresAt` una sesión de Microsoft vale como vencida (`acc.expiresAt || 0`, accounts.js:429): no se reutiliza.
        expires_at: (kind == AccountKind::Msa).then(|| millis(json.get("expiresAt")).unwrap_or(0)),
    })
}

/// Error según el `code` del ayudante (protocolo §1.3). Un código ausente o con forma rara vale `internal`: así
/// nada de lo que escribió el ayudante llega a un mensaje sin pasar por este filtro.
fn helper_error(code: Option<&str>) -> Error {
    let well_formed = |code: &&str| !code.is_empty() && code.len() <= MAX_CODE_LEN && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let code = code.filter(well_formed).unwrap_or("internal");
    let error = match code {
        "sessionExpired" => Error::new(ErrorCode::SessionExpired, "La sesión de Microsoft venció. Iniciá sesión de nuevo en el modo Calidad."),
        "keyringUnavailable" => Error::new(ErrorCode::SessionExpired, "Este sistema no tiene un llavero donde guardar la sesión de Microsoft. Jugá con esta cuenta desde el modo Calidad."),
        "noAccount" => Error::new(ErrorCode::NoAccount, "No hay ninguna cuenta. Agregá una en el modo Calidad."),
        "notFound" => Error::new(ErrorCode::NoAccount, "Esa cuenta ya no existe. Elegí otra en el modo Calidad."),
        "timeout" => Error::new(ErrorCode::HelperTimeout, TIMEOUT_MESSAGE),
        other => Error::new(ErrorCode::AuthFailed, format!("{} (código: {other})", auth_failed_text(other))),
    };
    error.with_detail(code)
}

/// Texto de un error de inicio de sesión que se puede reintentar (los de src/main/i18n/es/accounts.js, sin los
/// datos variables que el ayudante no manda).
fn auth_failed_text(code: &str) -> &'static str {
    match code {
        "network" => "No se pudo conectar con los servidores de inicio de sesión. Revisá tu conexión a internet y probá de nuevo.",
        "refreshFailed" => "No se pudo renovar la sesión de Microsoft. Revisá tu conexión a internet y probá de nuevo.",
        "msUnavailable" => "Los servidores de Microsoft no responden. Probá de nuevo en unos minutos.",
        "msRejected" => "Microsoft rechazó el inicio de sesión. Probá de nuevo.",
        "xblFailed" | "xstsFailed" => "Xbox Live no aceptó la cuenta. Probá de nuevo en unos minutos.",
        "mcRateLimited" => "Hubo demasiados intentos de inicio de sesión. Esperá un minuto y probá de nuevo.",
        "mcLoginFailed" => "Minecraft rechazó el inicio de sesión. Probá de nuevo en unos minutos.",
        "profileFailed" => "No se pudo obtener tu perfil de Minecraft. Probá de nuevo en unos minutos.",
        "noGame" => "Esta cuenta de Microsoft no tiene Minecraft: Java Edition.",
        "noProfile" | "noProfileOrGame" => "Esta cuenta todavía no tiene un perfil de Minecraft: Java Edition. Elegí tu nombre de jugador en minecraft.net y volvé a intentar.",
        xbox if xbox.starts_with("xerr_") => "Xbox Live no permite jugar con esta cuenta. Abrí el modo Calidad para ver el motivo.",
        _ => "No se pudo iniciar sesión con Microsoft. Probá de nuevo.",
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ayudante del modo Calidad
// ---------------------------------------------------------------------------------------------------------------

/// Ejecuta el ayudante del modo Calidad (protocolo §1): `<quality.exec> <quality.args...> --venus-auth=<account_id>`
/// con `VENUS_DATA_DIR=<paths.root()>`, stdin nulo, stdout por pipe y stderr descartado, entorno limpio con
/// `osproc::clean_env` y grupo de procesos propio (`osproc::new_group`). Lee stdout completo en memoria, espera a
/// que termine y lo interpreta igual que [`parse_helper_output`]. Pasado [`HELPER_TIMEOUT`] mata el grupo
/// (`osproc::signal_group(pid, true)`) y devuelve `Err(HelperTimeout)`. Si no se puede ejecutar → `Err(Spawn)`.
/// El búfer con la salida se pone a cero antes de soltarlo.
///
/// - Una llamada por vez: una segunda espera a que termine la primera.
/// - Si el ayudante ya escribió su respuesta pero la salida sigue abierta (un proceso auxiliar de Chromium que
///   tarda en salir), a los [`EXIT_GRACE`] se usa la respuesta y se mata el grupo.
/// - Una respuesta con el `id` de otra cuenta → `Err(HelperUnavailable)`.
/// - `cancel` corta la espera (se consulta al menos cada 100 ms): se mata el grupo del ayudante y devuelve
///   `Err(Cancelled)`. Sin esto, Ctrl+C en la CLI o Cancelar en la ventana quedaban hasta 90 s sin efecto.
///
/// Quien llama (la fachada) ya comprobó que el modo Calidad no está abierto y que declara la capacidad
/// `authHelper`; esta función no vuelve a mirar `launchmode.json`.
pub fn helper_session(paths: &Paths, quality: &QualityTarget, account_id: &str, cancel: &CancelFlag) -> Result<GameSession> {
    run_helper(paths, quality, account_id, HELPER_TIMEOUT, EXIT_GRACE, cancel)
}

fn run_helper(paths: &Paths, quality: &QualityTarget, account_id: &str, timeout: Duration, grace: Duration, cancel: &CancelFlag) -> Result<GameSession> {
    if account_id.is_empty() {
        return Err(Error::new(ErrorCode::InvalidData, "Falta el identificador de la cuenta para pedir la sesión."));
    }
    let _turn = lock(&HELPER_TURN);
    cancel.check()?;
    let spawn_error = |err: &io::Error| Error::new(ErrorCode::Spawn, format!("No se pudo ejecutar el modo Calidad ({}): {err}", quality.exec.display())).with_detail(quality.exec.to_string_lossy());

    let root = std::path::absolute(paths.root()).unwrap_or_else(|_| paths.root().to_path_buf());
    let mut command = Command::new(&quality.exec);
    command.args(&quality.args).arg(format!("--venus-auth={account_id}")).env("VENUS_DATA_DIR", root);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    osproc::clean_env(&mut command);
    osproc::new_group(&mut command);
    let mut child = command.spawn().map_err(|err| spawn_error(&err))?;

    let capture = match child.stdout.take().map(Capture::start) {
        Some(Ok(capture)) => capture,
        Some(Err(err)) => {
            finish(&mut child, None);
            return Err(spawn_error(&err));
        }
        None => {
            finish(&mut child, None);
            return Err(spawn_error(&io::Error::other("sin acceso a la salida del proceso")));
        }
    };
    let outcome = capture.wait(timeout, grace, cancel);
    finish(&mut child, (outcome == Outcome::Closed).then_some(grace));
    match outcome {
        Outcome::TimedOut => return Err(Error::new(ErrorCode::HelperTimeout, TIMEOUT_MESSAGE)),
        // La respuesta que haya llegado a escribir se descarta con la captura.
        Outcome::Cancelled => return Err(Error::new(ErrorCode::Cancelled, "Operación cancelada.")),
        Outcome::Closed | Outcome::Answered => {}
    }
    let mut session = capture.session()?;
    // `getLaunchAccount` cae en silencio a otra cuenta si no encuentra la pedida: una sesión ajena no se usa.
    if session.account_id.is_empty() {
        session.account_id = account_id.to_string();
    } else if session.account_id != account_id {
        return Err(unavailable("respondió por otra cuenta"));
    }
    Ok(session)
}

/// Deja al ayudante terminado y recogido. Con `exit_grace` (ya cerró su salida: está saliendo) primero se le da
/// ese tiempo para terminar solo; si no termina, o sin plazo, se mata su grupo de procesos entero.
fn finish(child: &mut Child, exit_grace: Option<Duration>) {
    if let Some(grace) = exit_grace {
        let until = Instant::now() + grace;
        loop {
            match child.try_wait() {
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(20)),
                Ok(None) => break,
                // Terminó, o ya no es un hijo de este proceso: no queda nada a quien mandarle una señal.
                Ok(Some(_)) | Err(_) => return,
            }
        }
    }
    // El hijo todavía no se recogió con `wait`: su PID sigue reservado y la señal no le puede llegar a otro proceso.
    osproc::signal_group(child.id(), true);
    let _ = child.kill();
    let _ = child.wait();
}

/// Cómo terminó la espera de la salida del ayudante.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Cerró su salida.
    Closed,
    /// Escribió su respuesta pero algún proceso del grupo mantiene el pipe abierto.
    Answered,
    /// Se cumplió el plazo sin respuesta.
    TimedOut,
    /// Quien pidió la sesión canceló.
    Cancelled,
}

/// Salida del ayudante en memoria. Se pone a cero al descartarla y al soltarla.
struct Buffer {
    bytes: Vec<u8>,
    len: usize,
    /// Ya no se guarda nada: escribió más de [`MAX_OUTPUT`] (no es una respuesta) o la captura se soltó.
    rejecting: bool,
    /// El pipe se cerró.
    closed: bool,
}

impl Buffer {
    fn push(&mut self, data: &[u8]) {
        if self.rejecting {
            return;
        }
        if data.len() > self.bytes.len() - self.len {
            self.reject();
            return;
        }
        self.bytes[self.len..self.len + data.len()].copy_from_slice(data);
        self.len += data.len();
    }

    fn filled(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Borra lo guardado y deja de guardar.
    fn reject(&mut self) {
        wipe_bytes(&mut self.bytes);
        self.len = 0;
        self.rejecting = true;
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        wipe_bytes(&mut self.bytes);
    }
}

/// Lectura de la salida del ayudante en un hilo aparte, para poder esperarla con un plazo.
struct Capture(Arc<(Mutex<Buffer>, Condvar)>);

impl Capture {
    fn start(mut pipe: impl Read + Send + 'static) -> io::Result<Capture> {
        let shared = Arc::new((Mutex::new(Buffer { bytes: vec![0; MAX_OUTPUT], len: 0, rejecting: false, closed: false }), Condvar::new()));
        let writer = Arc::clone(&shared);
        thread::Builder::new().name("venus-auth".to_string()).spawn(move || {
            let (buffer, changed) = &*writer;
            let mut chunk = [0u8; 4096];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => lock(buffer).push(&chunk[..read]),
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
                changed.notify_all();
            }
            wipe_bytes(&mut chunk);
            lock(buffer).closed = true;
            changed.notify_all();
        })?;
        Ok(Capture(shared))
    }

    /// Espera a que el ayudante cierre su salida, como mucho `timeout`. Si ya escribió una respuesta entera y la
    /// salida sigue abierta, espera solo `grace` más. Mira `cancel` al menos cada [`CANCEL_POLL`].
    fn wait(&self, timeout: Duration, grace: Duration, cancel: &CancelFlag) -> Outcome {
        let (buffer, changed) = &*self.0;
        let deadline = Instant::now() + timeout;
        let mut answered_at: Option<Instant> = None;
        let mut guard = lock(buffer);
        loop {
            if cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            if guard.closed {
                return Outcome::Closed;
            }
            let now = Instant::now();
            if answered_at.is_none() && has_complete_line(guard.filled()) {
                answered_at = Some(now);
            }
            let limit = answered_at.map_or(deadline, |at| deadline.min(at + grace));
            if now >= limit {
                return if answered_at.is_some() { Outcome::Answered } else { Outcome::TimedOut };
            }
            guard = match changed.wait_timeout(guard, (limit - now).min(CANCEL_POLL)) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    /// Interpreta lo leído hasta ahora.
    fn session(&self) -> Result<GameSession> {
        let guard = lock(&self.0 .0);
        if guard.rejecting {
            return Err(unavailable("salida demasiado larga"));
        }
        parse_output(guard.filled())
    }
}

impl Drop for Capture {
    /// La salida se borra apenas nadie la espera, aunque el hilo lector siga vivo porque algún proceso retiene el pipe.
    fn drop(&mut self) {
        lock(&self.0 .0).reject();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::QualitySource;
    use crate::testutil::TempDir;
    use serde_json::json;
    use std::fs;

    /// Token inventado para las pruebas: no sale de ninguna cuenta real.
    const FAKE_TOKEN: &str = "ficticio.token-de-prueba.0123456789";

    fn fixture(label: &str, accounts: &Value) -> (TempDir, Paths) {
        let dir = TempDir::new(label);
        let paths = Paths::new(dir.path());
        fs::create_dir_all(dir.path().join("data")).unwrap();
        fs::write(paths.data(FILE), serde_json::to_string_pretty(accounts).unwrap()).unwrap();
        (dir, paths)
    }

    fn fake_accounts() -> Value {
        json!({
            "selected": "msa-bbbb",
            "clientId": "11111111-2222-4333-8444-555555555555",
            "accounts": [
                { "id": "offline-aaaa", "type": "offline", "name": "Probador", "uuid": "aaaa", "addedAt": 1000 },
                { "id": "msa-bbbb", "type": "msa", "msClient": "00000000402b5328", "name": "Inventada", "uuid": "bbbb", "addedAt": 2000,
                  "refresh": "enc:UkVGUkVTQ08tRkFMU08=", "token": "enc:VE9LRU4tRkFMU08=", "expiresAt": 1766800000000i64, "xuid": "2535400000000000", "entitled": true, "needsLogin": false }
            ]
        })
    }

    fn ok_line(account_id: &str) -> String {
        let payload = json!({
            "v": 1, "ok": true,
            "account": { "id": account_id, "type": "msa", "name": "Inventada", "uuid": "bbbb", "accessToken": FAKE_TOKEN, "clientId": "cliente-falso", "xuid": "2535400000000000" },
            "expiresAt": 1766800000000i64
        });
        format!("{HELPER_PREFIX}{payload}")
    }

    // ----- load ----------------------------------------------------------------------------------------------

    #[test]
    fn missing_or_unreadable_file_is_an_empty_view() {
        let dir = TempDir::new("accounts-missing");
        let paths = Paths::new(dir.path());
        assert_eq!(load(&paths).unwrap(), AccountsView::default());

        fs::create_dir_all(dir.path().join("data")).unwrap();
        for broken in ["", "{ \"accounts\": [", "null", "[1, 2]", "\"texto\"", "{ \"accounts\": { \"id\": \"x\" } }"] {
            fs::write(paths.data(FILE), broken).unwrap();
            let view = load(&paths).unwrap();
            assert!(view.accounts.is_empty() && view.active.is_none() && view.client_id.is_none(), "contenido: {broken}");
        }
    }

    #[test]
    fn reads_shapes_and_the_selected_account() {
        let (_dir, paths) = fixture("accounts-shapes", &fake_accounts());
        let view = load(&paths).unwrap();
        assert_eq!(view.client_id.as_deref(), Some("11111111-2222-4333-8444-555555555555"));
        assert_eq!(view.active, Some(1));
        assert_eq!(view.accounts.len(), 2);

        let offline = &view.accounts[0];
        assert_eq!((offline.id.as_str(), offline.kind, offline.name.as_str(), offline.uuid.as_str(), offline.added_at), ("offline-aaaa", AccountKind::Offline, "Probador", "aaaa", 1000));
        assert_eq!((offline.expires_at, offline.xuid.clone(), offline.state), (None, None, AccountState::Ready));

        let msa = view.active_account().unwrap();
        assert_eq!((msa.id.as_str(), msa.kind, msa.name.as_str(), msa.uuid.as_str(), msa.added_at), ("msa-bbbb", AccountKind::Msa, "Inventada", "bbbb", 2000));
        assert_eq!((msa.expires_at, msa.xuid.as_deref(), msa.state), (Some(1766800000000), Some("2535400000000000"), AccountState::Ready));
    }

    #[test]
    fn active_falls_back_to_the_first_account() {
        for selected in [json!("no-existe"), Value::Null, json!(""), json!(7), json!(["offline-aaaa"])] {
            let mut data = fake_accounts();
            data["selected"] = selected.clone();
            let (_dir, paths) = fixture("accounts-fallback", &data);
            assert_eq!(load(&paths).unwrap().active, Some(0), "selected: {selected}");
        }
        let (_dir, paths) = fixture("accounts-none", &json!({ "selected": "x", "clientId": "c", "accounts": [] }));
        let view = load(&paths).unwrap();
        assert_eq!((view.active, view.active_account()), (None, None));
        assert_eq!(view.client_id.as_deref(), Some("c"));
    }

    #[test]
    fn entries_without_id_are_dropped_before_choosing() {
        let data = json!({
            "selected": "offline-cccc",
            "clientId": "",
            "accounts": [
                null, "suelta", 5, ["offline-zzzz"],
                { "type": "offline", "name": "SinId", "uuid": "0000" },
                { "id": "", "type": "offline", "name": "IdVacio", "uuid": "0001" },
                { "id": null, "type": "offline", "name": "IdNulo", "uuid": "0002" },
                { "id": "offline-aaaa", "type": "offline", "name": "Primera", "uuid": "aaaa" },
                { "id": "offline-cccc", "name": "SinTipo", "uuid": "cccc", "expiresAt": 5, "xuid": "9", "needsLogin": true },
                { "id": "offline-cccc", "type": "offline", "name": "Repetida", "uuid": "dddd" }
            ]
        });
        let (_dir, paths) = fixture("accounts-noid", &data);
        let view = load(&paths).unwrap();
        assert_eq!(view.accounts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Primera", "SinTipo", "Repetida"]);
        assert_eq!(view.active, Some(1), "con ids repetidos gana la primera, como `find`");
        assert_eq!(view.client_id, None, "un clientId vacío vale como ausente");
        let untyped = &view.accounts[1];
        assert_eq!(untyped.kind, AccountKind::Offline, "todo lo que no es \"msa\" es sin conexión");
        assert_eq!((untyped.expires_at, untyped.xuid.clone(), untyped.state, untyped.added_at), (None, None, AccountState::Ready, 0));
    }

    #[test]
    fn numeric_ids_compare_like_javascript() {
        let data = json!({ "selected": 7, "accounts": [{ "id": "7", "name": "Texto" }, { "id": 7.0, "name": "Numero" }, { "id": 0, "name": "Cero" }] });
        let (_dir, paths) = fixture("accounts-numeric", &data);
        let view = load(&paths).unwrap();
        assert_eq!(view.accounts.len(), 2, "un id 0 es falsy");
        assert_eq!(view.accounts[1].id, "7", "como `String(7.0)`");
        assert_eq!(view.active, Some(1), "7 === 7.0 pero 7 !== \"7\"");
    }

    #[test]
    fn microsoft_account_states() {
        let state_of = |patch: Value| {
            let mut data = fake_accounts();
            let account = data["accounts"][1].as_object_mut().unwrap();
            for (key, value) in patch.as_object().unwrap() {
                if value.is_null() {
                    account.remove(key);
                } else {
                    account.insert(key.clone(), value.clone());
                }
            }
            let (_dir, paths) = fixture("accounts-states", &data);
            load(&paths).unwrap().accounts[1].state
        };
        let needs = AccountState::NeedsQuality;
        assert_eq!(state_of(json!({})), AccountState::Ready);
        assert_eq!(state_of(json!({ "token": null })), AccountState::Ready, "sin token guardado el ayudante renueva");
        assert_eq!(state_of(json!({ "needsLogin": true })), needs(AccountIssue::NeedsLogin));
        assert_eq!(state_of(json!({ "needsLogin": 1, "refresh": null })), needs(AccountIssue::NeedsLogin), "needsLogin manda");
        assert_eq!(state_of(json!({ "refresh": null })), needs(AccountIssue::NoRefreshToken));
        assert_eq!(state_of(json!({ "refresh": "" })), needs(AccountIssue::NoRefreshToken));
        assert_eq!(state_of(json!({ "refresh": 5 })), needs(AccountIssue::NoRefreshToken));
        assert_eq!(state_of(json!({ "refresh": "mem:0f0f0f0f" })), needs(AccountIssue::SecretInMemory));
        assert_eq!(state_of(json!({ "token": "mem:0f0f0f0f" })), needs(AccountIssue::SecretInMemory));
        assert_eq!(state_of(json!({ "refresh": "raw:Zm9v", "token": "plano" })), AccountState::Ready);
    }

    #[test]
    fn loading_never_exposes_secrets_nor_touches_the_file() {
        let (dir, paths) = fixture("accounts-readonly", &fake_accounts());
        let before = fs::read(paths.data(FILE)).unwrap();
        let modified = fs::metadata(paths.data(FILE)).unwrap().modified().unwrap();
        let view = load(&paths).unwrap();
        let shown = format!("{view:?}");
        for secret in ["UkVGUkVTQ08tRkFMU08", "VE9LRU4tRkFMU08", "enc:"] {
            assert!(!shown.contains(secret), "la vista no lleva nada de refresh ni token");
        }
        assert_eq!(fs::read(paths.data(FILE)).unwrap(), before);
        assert_eq!(fs::metadata(paths.data(FILE)).unwrap().modified().unwrap(), modified);
        let names: Vec<_> = fs::read_dir(dir.path().join("data")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [FILE], "no se crea ningún archivo al lado");
    }

    #[test]
    fn parsed_secrets_are_wiped() {
        let mut data = fake_accounts();
        scrub_secrets(&mut data);
        assert_eq!(data["accounts"][1]["refresh"], json!(""));
        assert_eq!(data["accounts"][1]["token"], json!(""));
        assert_eq!(data["accounts"][1]["name"], json!("Inventada"));
        let mut odd = json!({ "accounts": "no es una lista" });
        scrub_secrets(&mut odd);
    }

    // ----- Sesiones --------------------------------------------------------------------------------------------

    #[test]
    fn offline_session_is_built_from_the_file() {
        let (_dir, paths) = fixture("accounts-offline", &fake_accounts());
        let view = load(&paths).unwrap();
        let session = offline_session(&view, &view.accounts[0]).unwrap();
        assert_eq!((session.kind, session.account_id.as_str(), session.name.as_str(), session.uuid.as_str()), (AccountKind::Offline, "offline-aaaa", "Probador", "aaaa"));
        assert_eq!((session.access_token.expose(), session.xuid.as_str(), session.expires_at), ("0", "0", None));
        assert_eq!(session.client_id, "11111111-2222-4333-8444-555555555555");
        assert_eq!(session.auth_session(), "-");

        let without_client = AccountsView { client_id: None, ..view.clone() };
        assert_eq!(offline_session(&without_client, &view.accounts[0]).unwrap().client_id, "0");

        let err = offline_session(&view, &view.accounts[1]).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidData);
    }

    #[test]
    fn helper_success_line_becomes_a_session() {
        let stdout = format!("[1234:0101/000000.000000:ERROR:bus.cc] ruido de Chromium\n{}\n", ok_line("msa-bbbb"));
        let session = parse_helper_output(&stdout).unwrap();
        assert_eq!((session.kind, session.account_id.as_str(), session.name.as_str(), session.uuid.as_str()), (AccountKind::Msa, "msa-bbbb", "Inventada", "bbbb"));
        assert_eq!(session.access_token.expose(), FAKE_TOKEN);
        assert_eq!((session.client_id.as_str(), session.xuid.as_str(), session.expires_at), ("cliente-falso", "2535400000000000", Some(1766800000000)));
        assert_eq!(session.auth_session(), format!("token:{FAKE_TOKEN}:bbbb"));
        assert!(!format!("{session:?}").contains(FAKE_TOKEN));
    }

    #[test]
    fn helper_defaults_and_optional_fields() {
        let line = |account: Value, expires: Value| format!("{HELPER_PREFIX}{}", json!({ "v": 1, "ok": true, "account": account, "expiresAt": expires }));
        let bare = parse_helper_output(&line(json!({ "name": "Inventada", "uuid": "bbbb", "accessToken": FAKE_TOKEN, "clientId": "", "xuid": null }), Value::Null)).unwrap();
        assert_eq!((bare.kind, bare.account_id.as_str(), bare.client_id.as_str(), bare.xuid.as_str()), (AccountKind::Msa, "", "0", "0"));
        assert_eq!(bare.expires_at, Some(0), "una sesión de Microsoft sin vencimiento no se reutiliza");
        assert!(!bare.is_fresh(crate::model::now_ms()));

        let numeric =
            parse_helper_output(&line(json!({ "type": "msa", "name": "Inventada", "uuid": "bbbb", "accessToken": FAKE_TOKEN, "xuid": 2535400000000000u64 }), json!(1766800000000.0))).unwrap();
        assert_eq!((numeric.xuid.as_str(), numeric.expires_at), ("2535400000000000", Some(1766800000000)));

        let offline =
            parse_helper_output(&line(json!({ "id": "offline-aaaa", "type": "offline", "name": "Probador", "uuid": "aaaa", "accessToken": "0", "clientId": "c", "xuid": "0" }), Value::Null)).unwrap();
        assert_eq!((offline.kind, offline.expires_at, offline.auth_session().as_str()), (AccountKind::Offline, None, "-"));
    }

    #[test]
    fn only_the_last_helper_line_counts() {
        let failed = format!("{HELPER_PREFIX}{}", json!({ "v": 1, "ok": false, "code": "network" }));
        let then_ok = format!("{failed}\r\nruido\r\n{}\r\nmás ruido sin salto final", ok_line("msa-bbbb"));
        assert_eq!(parse_helper_output(&then_ok).unwrap().access_token.expose(), FAKE_TOKEN);

        let then_failed = format!("{}\n{failed}\n", ok_line("msa-bbbb"));
        assert_eq!(parse_helper_output(&then_failed).unwrap_err().code, ErrorCode::AuthFailed);

        let then_broken = format!("{}\n{HELPER_PREFIX}{{\"v\":1,\n", ok_line("msa-bbbb"));
        assert_eq!(parse_helper_output(&then_broken).unwrap_err().code, ErrorCode::HelperUnavailable);

        let indented = format!("  {}\n", ok_line("msa-bbbb"));
        assert_eq!(parse_helper_output(&indented).unwrap_err().code, ErrorCode::HelperUnavailable, "la línea tiene que empezar con el prefijo");
    }

    #[test]
    fn unexpected_helper_output_is_helper_unavailable() {
        let with = |edit: &dyn Fn(&mut Value)| {
            let mut payload: Value = serde_json::from_str(ok_line("msa-bbbb").strip_prefix(HELPER_PREFIX).unwrap()).unwrap();
            edit(&mut payload);
            format!("{HELPER_PREFIX}{payload}\n")
        };
        let cases = [
            String::new(),
            "Venus Launcher abrió su ventana normal\n".to_string(),
            "VENUS-AUTH\n".to_string(),
            format!("{HELPER_PREFIX}no es json\n"),
            format!("{HELPER_PREFIX}[1]\n"),
            with(&|p| p["v"] = json!(2)),
            with(&|p| p["v"] = json!("1")),
            with(&|p| {
                p.as_object_mut().unwrap().remove("v");
            }),
            with(&|p| {
                p.as_object_mut().unwrap().remove("ok");
            }),
            with(&|p| p["ok"] = json!("true")),
            with(&|p| {
                p.as_object_mut().unwrap().remove("account");
            }),
            with(&|p| p["account"]["accessToken"] = json!("")),
            with(&|p| p["account"]["accessToken"] = json!(12345)),
            with(&|p| p["account"]["name"] = Value::Null),
            with(&|p| {
                p["account"].as_object_mut().unwrap().remove("uuid");
            }),
        ];
        for stdout in cases {
            let err = parse_helper_output(&stdout).unwrap_err();
            assert_eq!(err.code, ErrorCode::HelperUnavailable, "salida: {}", stdout.replace(FAKE_TOKEN, "***"));
            assert!(err.needs_quality());
            assert!(!format!("{err:?} {err}").contains(FAKE_TOKEN), "el error no lleva el token");
        }
    }

    #[test]
    fn helper_error_codes_map_to_errors() {
        let error_of = |code: Value| parse_helper_output(&format!("{HELPER_PREFIX}{}\n", json!({ "v": 1, "ok": false, "code": code, "message": "texto del ayudante que no se usa" }))).unwrap_err();
        let expected = [
            ("sessionExpired", ErrorCode::SessionExpired),
            ("keyringUnavailable", ErrorCode::SessionExpired),
            ("noAccount", ErrorCode::NoAccount),
            ("notFound", ErrorCode::NoAccount),
            ("timeout", ErrorCode::HelperTimeout),
            ("network", ErrorCode::AuthFailed),
            ("refreshFailed", ErrorCode::AuthFailed),
            ("msUnavailable", ErrorCode::AuthFailed),
            ("msRejected", ErrorCode::AuthFailed),
            ("xblFailed", ErrorCode::AuthFailed),
            ("xstsFailed", ErrorCode::AuthFailed),
            ("xerr_2148916233", ErrorCode::AuthFailed),
            ("mcRateLimited", ErrorCode::AuthFailed),
            ("mcLoginFailed", ErrorCode::AuthFailed),
            ("profileFailed", ErrorCode::AuthFailed),
            ("noGame", ErrorCode::AuthFailed),
            ("noProfile", ErrorCode::AuthFailed),
            ("noProfileOrGame", ErrorCode::AuthFailed),
            ("internal", ErrorCode::AuthFailed),
            ("codigoNuevo", ErrorCode::AuthFailed),
        ];
        for (code, kind) in expected {
            let err = error_of(json!(code));
            assert_eq!((err.code, err.detail.as_deref()), (kind, Some(code)), "código {code}");
            assert!(!err.message.is_empty() && !err.message.contains("texto del ayudante"));
            if kind == ErrorCode::AuthFailed {
                assert!(err.message.contains(code), "el código queda a la vista: {}", err.message);
            }
        }
        assert!(error_of(json!("sessionExpired")).needs_quality());
        assert!(error_of(json!("keyringUnavailable")).needs_quality());
    }

    #[test]
    fn malformed_helper_codes_never_reach_the_error() {
        let long = "a".repeat(MAX_CODE_LEN + 1);
        for code in [Value::Null, json!(""), json!(404), json!(FAKE_TOKEN), json!("con espacios"), json!(long), json!("línea\nnueva")] {
            let stdout = format!("{HELPER_PREFIX}{}\n", json!({ "v": 1, "ok": false, "code": code, "account": { "accessToken": FAKE_TOKEN } }));
            let err = parse_helper_output(&stdout).unwrap_err();
            assert_eq!((err.code, err.detail.as_deref()), (ErrorCode::AuthFailed, Some("internal")));
            assert!(!format!("{err:?}").contains(FAKE_TOKEN));
        }
    }

    #[test]
    fn output_buffer_is_bounded_and_wiped() {
        let mut buffer = Buffer { bytes: vec![0; 8], len: 0, rejecting: false, closed: false };
        buffer.push(b"abcd");
        buffer.push(b"efgh");
        assert_eq!(buffer.filled(), b"abcdefgh");
        buffer.push(b"i");
        assert!(buffer.rejecting && buffer.filled().is_empty());
        assert_eq!(buffer.bytes, [0; 8], "al pasarse del tope se borra lo guardado");
        buffer.push(b"jk");
        assert!(buffer.filled().is_empty(), "después del tope no se guarda nada más");
    }

    #[test]
    fn dropping_the_capture_wipes_what_was_read() {
        let capture = Capture::start(io::Cursor::new(ok_line("msa-bbbb").into_bytes())).unwrap();
        assert_eq!(capture.wait(Duration::from_secs(60), Duration::from_secs(60), &CancelFlag::new()), Outcome::Closed);
        assert_eq!(capture.session().unwrap().access_token.expose(), FAKE_TOKEN);
        let shared = Arc::clone(&capture.0);
        drop(capture);
        let buffer = lock(&shared.0);
        assert!(buffer.rejecting && buffer.len == 0);
        assert!(buffer.bytes.iter().all(|byte| *byte == 0), "no queda nada de la salida en memoria");
    }

    #[test]
    fn complete_line_detection() {
        assert!(!has_complete_line(b""));
        assert!(!has_complete_line(b"ruido\n"));
        assert!(!has_complete_line(b"ruido\nVENUS-AUTH {\"v\":1"), "la línea todavía no terminó");
        assert!(has_complete_line(b"VENUS-AUTH {}\n"));
        assert!(has_complete_line(b"ruido\nVENUS-AUTH {}\r\nmas ruido"));
    }

    // ----- Ayudante (con un guion de shell que hace de Electron) ----------------------------------------------------

    #[cfg(unix)]
    mod helper {
        use super::*;
        use std::path::Path;

        const LONG: Duration = Duration::from_secs(60);
        const SHORT: Duration = Duration::from_millis(300);

        /// Ejecutable falso del modo Calidad: `sh <guion>`, como en desarrollo (`electron <carpeta de la app>`).
        fn fake_quality(dir: &Path, body: &str) -> QualityTarget {
            let script = dir.join("ayudante-falso.sh");
            fs::write(&script, body).unwrap();
            QualityTarget { exec: "/bin/sh".into(), args: vec![script.to_string_lossy().into_owned()], source: QualitySource::Argument }
        }

        fn read_pid(path: &Path) -> u32 {
            fs::read_to_string(path).unwrap().trim().parse().unwrap()
        }

        fn wait_until_dead(pid: u32) -> bool {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                if !osproc::pid_alive(pid) {
                    return true;
                }
                thread::sleep(Duration::from_millis(20));
            }
            false
        }

        #[test]
        fn runs_the_helper_and_reads_its_line() {
            let (dir, paths) = fixture("helper-ok", &fake_accounts());
            let before = fs::read(paths.data(FILE)).unwrap();
            // `cat` termina enseguida solo si stdin es nulo; lo que va a stderr se descarta.
            let body = format!(
                "cat > /dev/null\nprintf '%s\\n' \"$@\" > \"$VENUS_DATA_DIR/argumentos\"\ncut -d' ' -f5 /proc/$$/stat > \"$VENUS_DATA_DIR/grupo\"\necho $$ > \"$VENUS_DATA_DIR/pid\"\necho 'ruido en stderr' >&2\necho 'ruido en stdout'\nprintf '%s\\n' '{}'\nexit 0\n",
                ok_line("msa-bbbb")
            );
            let quality = fake_quality(dir.path(), &body);
            let session = run_helper(&paths, &quality, "msa-bbbb", LONG, LONG, &CancelFlag::new()).unwrap();
            assert_eq!((session.kind, session.account_id.as_str(), session.access_token.expose()), (AccountKind::Msa, "msa-bbbb", FAKE_TOKEN));

            let args = fs::read_to_string(dir.path().join("argumentos")).unwrap();
            assert_eq!(args, "--venus-auth=msa-bbbb\n", "después de los argumentos previos va solo el del ayudante, y VENUS_DATA_DIR es la raíz");
            let pid = read_pid(&dir.path().join("pid"));
            if cfg!(target_os = "linux") {
                assert_eq!(read_pid(&dir.path().join("grupo")), pid, "el ayudante es líder de su propio grupo");
            }
            assert!(wait_until_dead(pid));
            assert_eq!(fs::read(paths.data(FILE)).unwrap(), before, "accounts.json no se toca");
        }

        #[test]
        fn data_dir_is_passed_as_an_absolute_path() {
            let (dir, _paths) = fixture("helper-abs", &fake_accounts());
            let body = format!("printf '%s' \"$VENUS_DATA_DIR\" > '{}/raiz'\nprintf '%s\\n' '{}'\n", dir.path().display(), ok_line("msa-bbbb"));
            let quality = fake_quality(dir.path(), &body);
            run_helper(&Paths::new("carpeta/relativa"), &quality, "msa-bbbb", LONG, LONG, &CancelFlag::new()).unwrap();
            let seen = fs::read_to_string(dir.path().join("raiz")).unwrap();
            assert_eq!(Path::new(&seen), std::env::current_dir().unwrap().join("carpeta/relativa"));
        }

        #[test]
        fn the_line_rules_over_the_exit_code() {
            let (dir, paths) = fixture("helper-exit", &fake_accounts());
            let failed = format!("{HELPER_PREFIX}{}", json!({ "v": 1, "ok": false, "code": "sessionExpired" }));
            let err = run_helper(&paths, &fake_quality(dir.path(), &format!("printf '%s\\n' '{failed}'\nexit 1\n")), "msa-bbbb", LONG, LONG, &CancelFlag::new()).unwrap_err();
            assert_eq!((err.code, err.detail.as_deref()), (ErrorCode::SessionExpired, Some("sessionExpired")));

            let session = run_helper(&paths, &fake_quality(dir.path(), &format!("printf '%s\\n' '{}'\nexit 7\n", ok_line("msa-bbbb"))), "msa-bbbb", LONG, LONG, &CancelFlag::new());
            assert!(session.is_ok(), "con una línea válida el código de salida no cambia nada");
        }

        #[test]
        fn an_executable_without_the_helper_is_unavailable() {
            let (dir, paths) = fixture("helper-old", &fake_accounts());
            for body in ["exit 0\n", "echo 'ventana abierta'\nexit 0\n", "exit 3\n", "kill -9 $$\n"] {
                let err = run_helper(&paths, &fake_quality(dir.path(), body), "msa-bbbb", LONG, LONG, &CancelFlag::new()).unwrap_err();
                assert_eq!(err.code, ErrorCode::HelperUnavailable, "guion: {body}");
            }
        }

        #[test]
        fn a_session_for_another_account_is_rejected() {
            let (dir, paths) = fixture("helper-other", &fake_accounts());
            let quality = fake_quality(dir.path(), &format!("printf '%s\\n' '{}'\n", ok_line("msa-otra")));
            let err = run_helper(&paths, &quality, "msa-bbbb", LONG, LONG, &CancelFlag::new()).unwrap_err();
            assert_eq!(err.code, ErrorCode::HelperUnavailable);
            assert!(!format!("{err:?}").contains(FAKE_TOKEN));

            let without_id = ok_line("msa-bbbb").replace("\"id\":\"msa-bbbb\",", "");
            assert!(!without_id.contains("msa-bbbb"));
            let quality = fake_quality(dir.path(), &format!("printf '%s\\n' '{without_id}'\n"));
            assert_eq!(run_helper(&paths, &quality, "msa-bbbb", LONG, LONG, &CancelFlag::new()).unwrap().account_id, "msa-bbbb", "sin id en la respuesta vale el pedido");
        }

        #[test]
        fn a_silent_helper_is_killed_with_its_whole_group() {
            let (dir, paths) = fixture("helper-timeout", &fake_accounts());
            let body = "echo $$ > \"$VENUS_DATA_DIR/pid\"\nsleep 300 &\necho $! > \"$VENUS_DATA_DIR/hijo\"\necho 'ruido sin respuesta'\nwait\n";
            let started = Instant::now();
            let err = run_helper(&paths, &fake_quality(dir.path(), body), "msa-bbbb", SHORT, SHORT, &CancelFlag::new()).unwrap_err();
            assert_eq!(err.code, ErrorCode::HelperTimeout);
            assert!(started.elapsed() >= SHORT && started.elapsed() < Duration::from_secs(30));
            assert!(wait_until_dead(read_pid(&dir.path().join("pid"))), "el ayudante sigue vivo");
            assert!(wait_until_dead(read_pid(&dir.path().join("hijo"))), "un proceso de su grupo sigue vivo");
        }

        /// Cancelar (Ctrl+C en la CLI, el botón de la ventana) no espera los 90 s del ayudante: lo mata y vuelve.
        #[test]
        fn cancelling_kills_the_helper_and_returns_at_once() {
            let (dir, paths) = fixture("helper-cancel", &fake_accounts());
            let body = format!("echo $$ > \"$VENUS_DATA_DIR/pid\"\nsleep 300 &\necho $! > \"$VENUS_DATA_DIR/hijo\"\nsleep 2\nprintf '%s\\n' '{}'\nwait\n", ok_line("msa-bbbb"));
            let quality = fake_quality(dir.path(), &body);
            let cancel = CancelFlag::new();
            let trigger = cancel.clone();
            // Se cancela cuando el ayudante ya está corriendo (otras pruebas pueden demorar su turno).
            let child_file = dir.path().join("hijo");
            let canceller = thread::spawn(move || {
                let until = Instant::now() + Duration::from_secs(30);
                while !child_file.exists() && Instant::now() < until {
                    thread::sleep(Duration::from_millis(10));
                }
                let asked = Instant::now();
                trigger.cancel();
                asked
            });
            let err = run_helper(&paths, &quality, "msa-bbbb", LONG, LONG, &cancel).unwrap_err();
            let asked = canceller.join().unwrap();
            assert_eq!(err.code, ErrorCode::Cancelled);
            assert!(asked.elapsed() < Duration::from_millis(1500), "tardó {:?}: tenía que volver antes de que el ayudante respondiera", asked.elapsed());
            assert!(wait_until_dead(read_pid(&dir.path().join("pid"))), "el ayudante sigue vivo");
            assert!(wait_until_dead(read_pid(&dir.path().join("hijo"))), "un proceso de su grupo sigue vivo");

            // Ya cancelado no se llega ni a ejecutarlo.
            let never_run = fake_quality(dir.path(), "touch \"$VENUS_DATA_DIR/ejecutado\"\n");
            assert_eq!(run_helper(&paths, &never_run, "msa-bbbb", LONG, LONG, &cancel).unwrap_err().code, ErrorCode::Cancelled);
            assert!(!dir.path().join("ejecutado").exists());
        }

        #[test]
        fn an_answer_is_used_even_if_the_pipe_stays_open() {
            let (dir, paths) = fixture("helper-linger", &fake_accounts());
            // El hijo en segundo plano hereda stdout y lo deja abierto, como un proceso auxiliar de Chromium que tarda en salir.
            let body = format!("printf '%s\\n' '{}'\nsleep 300 &\necho $! > \"$VENUS_DATA_DIR/hijo\"\nexit 0\n", ok_line("msa-bbbb"));
            let started = Instant::now();
            let session = run_helper(&paths, &fake_quality(dir.path(), &body), "msa-bbbb", LONG, SHORT, &CancelFlag::new()).unwrap();
            assert_eq!(session.access_token.expose(), FAKE_TOKEN);
            assert!(started.elapsed() < Duration::from_secs(30), "no se espera el plazo entero");
            assert!(wait_until_dead(read_pid(&dir.path().join("hijo"))), "el proceso que retenía el pipe sigue vivo");
        }

        #[test]
        fn too_much_output_is_not_an_answer() {
            let (dir, paths) = fixture("helper-flood", &fake_accounts());
            let body = format!("head -c {} /dev/zero | tr '\\0' 'x'\necho\nprintf '%s\\n' '{}'\n", MAX_OUTPUT, ok_line("msa-bbbb"));
            let err = run_helper(&paths, &fake_quality(dir.path(), &body), "msa-bbbb", LONG, LONG, &CancelFlag::new()).unwrap_err();
            assert_eq!((err.code, err.detail.as_deref()), (ErrorCode::HelperUnavailable, Some("salida demasiado larga")));
        }

        #[test]
        fn spawn_failures_and_empty_ids_are_reported() {
            let (dir, paths) = fixture("helper-spawn", &fake_accounts());
            let missing = QualityTarget { exec: dir.path().join("no-existe"), args: Vec::new(), source: QualitySource::Argument };
            let err = run_helper(&paths, &missing, "msa-bbbb", LONG, LONG, &CancelFlag::new()).unwrap_err();
            assert_eq!(err.code, ErrorCode::Spawn);
            assert!(err.message.contains("no-existe"));

            let never_run = fake_quality(dir.path(), "touch \"$VENUS_DATA_DIR/ejecutado\"\n");
            assert_eq!(run_helper(&paths, &never_run, "", LONG, LONG, &CancelFlag::new()).unwrap_err().code, ErrorCode::InvalidData);
            assert!(!dir.path().join("ejecutado").exists());
        }
    }
}
