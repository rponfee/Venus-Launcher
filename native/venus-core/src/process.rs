//! El proceso del juego: arranque, captura del log, prioridad, cierre y código de salida.
//! Fuente: `LogParser` y `spawnGame` de src/main/core/launch.js:222-303, src/main/core/game.js (prioridad: 67-72,
//! 271-277; búfer de log: 35, 74-79; salida: 230-236; stop: 285-304), `stopProcess` de
//! src/main/core/platform.js:95-130 y docs/contrato/lanzamiento.md §4-6.
//!
//! El token de la sesión está en `plan.args`: esos argumentos solo se pasan a `Command::args`; nunca se imprimen,
//! se registran ni se incluyen en un error (para mostrar se usa `LaunchPlan::redacted_args`). Tampoco sale por el
//! log del juego: Minecraft 1.7 a 1.8.9 escribe `(Session ID is token:<token>:<uuid>)` al arrancar, así que cada
//! línea se tacha con los secretos del plan antes de guardarla o de emitirla.

use std::collections::VecDeque;
use std::fmt;
use std::io::{ErrorKind, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::model::{now_ms, wipe, Error, ErrorCode, Event, Events, ExitInfo, LaunchPlan, LogLevel, LogLine, Priority, Result, Secret, REDACTED};
use crate::osproc;
use crate::rules::is_js_whitespace;

/// Líneas de log que se conservan en memoria por partida (Electron guarda 5000; acá menos, para gastar poca RAM).
pub const LOG_TAIL_LINES: usize = 400;
/// Milisegundos entre el cierre amable y el forzado (platform.js: `graceMs = 4000`).
pub const STOP_GRACE_MS: u64 = 4000;

/// Cuánto espera `wait`, ya con el juego cerrado, a que los hilos lectores entreguen el final del log. Lo normal
/// es que terminen al instante; el tope cubre a un proceso nieto que heredó la salida y la deja abierta.
const LOG_DRAIN_MS: u64 = 2000;

const EVENT_OPEN: &str = "<log4j:Event";
const EVENT_CLOSE: &str = "</log4j:Event>";
const MESSAGE_OPEN: &str = "<log4j:Message><![CDATA[";
const MESSAGE_CLOSE: &str = "]]></log4j:Message>";
const THROWABLE_OPEN: &str = "<log4j:Throwable><![CDATA[";
const THROWABLE_CLOSE: &str = "]]></log4j:Throwable>";

/// Tope del búfer del parser y lo que se conserva al pasarlo, en unidades UTF-16 como `String.length` de JS.
const BUFFER_LIMIT: usize = 1_000_000;
const BUFFER_KEEP: usize = 100_000;

/// Último milisegundo que `new Date(ms)` de JS acepta como fecha válida.
const MAX_DATE_MS: u64 = 8_640_000_000_000_000;

// ---------------------------------------------------------------------------------------------------------------
// Parser del log
// ---------------------------------------------------------------------------------------------------------------

/// Parser del log de Minecraft (`LogParser`): acepta el XML de log4j (`<log4j:Event ...>`) y texto plano, por
/// trozos arbitrarios de bytes ya decodificados.
#[derive(Debug, Default)]
pub struct LogParser {
    buffer: String,
}

impl LogParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Agrega un trozo y devuelve las líneas completas que salieron, con las reglas de launch.js:228-270:
    /// - evento XML: nivel de `level="..."` (por defecto INFO), hilo de `thread="..."`, hora local `HH:MM:SS` de
    ///   `timestamp="<ms>"`, mensaje y traza de los CDATA; texto `[HH:MM:SS] [<hilo>/<NIVEL>]: <mensaje>` más
    ///   `\n<traza>` si hay;
    /// - texto plano: nivel por `/(ERROR|WARN|INFO|DEBUG|FATAL)]` o `[(ERROR|WARN|SEVERE|WARNING)]`
    ///   (SEVERE → Error, WARNING → Warn; por defecto Info); una línea que empieza con `at `, `Caused by:` o
    ///   `Exception in thread` es Error; las líneas en blanco se descartan;
    /// - si el búfer pasa de 1 000 000 de caracteres se conservan los últimos 100 000.
    ///
    /// Lo que queda sin un salto de línea (o un evento sin cerrar) espera al próximo trozo. Nunca falla.
    pub fn push(&mut self, chunk: &str) -> Result<Vec<LogLine>> {
        self.buffer.push_str(chunk);
        let mut out = Vec::new();
        let mut done = 0; // bytes del búfer ya interpretados
        loop {
            let rest = &self.buffer[done..];
            match rest.find(EVENT_OPEN) {
                None => {
                    if let Some(newline) = rest.rfind('\n') {
                        plain_lines(&rest[..newline], &mut out);
                        done += newline + 1;
                    }
                    break;
                }
                Some(0) => {
                    let Some(close) = rest.find(EVENT_CLOSE) else { break };
                    let end = close + EVENT_CLOSE.len();
                    out.push(event_line(&rest[..end]));
                    done += end;
                }
                Some(start) => {
                    plain_lines(&rest[..start], &mut out);
                    done += start;
                }
            }
        }
        self.buffer.drain(..done);
        self.trim_buffer();
        Ok(out)
    }

    /// `if (buf.length > 1_000_000) buf = buf.slice(-100_000)`, midiendo en unidades UTF-16.
    fn trim_buffer(&mut self) {
        // Los bytes nunca son menos que las unidades UTF-16: casi siempre alcanza con esta comparación.
        if self.buffer.len() <= BUFFER_LIMIT {
            return;
        }
        let units: usize = self.buffer.chars().map(char::len_utf16).sum();
        if units <= BUFFER_LIMIT {
            return;
        }
        let mut kept = 0;
        let mut cut = self.buffer.len();
        for (at, c) in self.buffer.char_indices().rev() {
            if kept + c.len_utf16() > BUFFER_KEEP {
                break;
            }
            kept += c.len_utf16();
            cut = at;
        }
        self.buffer.drain(..cut);
    }
}

/// `text.split(/\r?\n/)` sin las líneas en blanco. Igual que en JS, un `\r` solo se quita si lo sigue un `\n`
/// dentro de `text`: el de la última parte queda en la línea.
fn plain_lines(text: &str, out: &mut Vec<LogLine>) {
    let mut pieces = text.split('\n').peekable();
    while let Some(piece) = pieces.next() {
        let line = if pieces.peek().is_some() { piece.strip_suffix('\r').unwrap_or(piece) } else { piece };
        if !line.trim_matches(is_js_whitespace).is_empty() {
            out.push(plain_line(line));
        }
    }
}

/// Una línea de texto plano con su nivel (`plainLine`).
fn plain_line(line: &str) -> LogLine {
    let start = line.trim_start_matches(is_js_whitespace);
    let level = if start.starts_with("at ") || start.starts_with("Caused by:") || start.starts_with("Exception in thread") {
        LogLevel::Error
    } else {
        tagged_level(line, '/', &["ERROR", "WARN", "INFO", "DEBUG", "FATAL"])
            .or_else(|| tagged_level(line, '[', &["ERROR", "WARN", "SEVERE", "WARNING"]))
            .map_or(LogLevel::Info, LogLevel::from_name)
    };
    LogLine { level, text: line.to_string() }
}

/// El primer `<open><NIVEL>]` de la línea, con el nivel entre los de `names`.
fn tagged_level(line: &str, open: char, names: &[&'static str]) -> Option<&'static str> {
    line.match_indices(open).find_map(|(at, _)| {
        let rest = &line[at + open.len_utf8()..];
        names.iter().copied().find(|name| rest.strip_prefix(name).is_some_and(|after| after.starts_with(']')))
    })
}

/// Un evento `<log4j:Event ...>...</log4j:Event>` completo convertido en una línea.
fn event_line(xml: &str) -> LogLine {
    let level = attribute(xml, "level=\"").unwrap_or("INFO");
    let thread = attribute(xml, "thread=\"").unwrap_or("");
    let message = between(xml, MESSAGE_OPEN, MESSAGE_CLOSE).unwrap_or("");
    let mut text = format!("[{}] [{thread}/{level}]: {message}", event_time(xml));
    if let Some(trace) = between(xml, THROWABLE_OPEN, THROWABLE_CLOSE).filter(|trace| !trace.is_empty()) {
        text.push('\n');
        text.push_str(trace);
    }
    LogLine { level: LogLevel::from_name(level), text }
}

/// `xml.match(/<opening>([^"]+)"/)`: el primer valor no vacío que sigue a `opening` (que termina en la comilla).
fn attribute<'a>(xml: &'a str, opening: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(at) = xml[from..].find(opening) {
        let value = &xml[from + at + opening.len()..];
        match value.find('"') {
            // Valor vacío: la expresión no coincide acá y sigue buscando más adelante.
            Some(0) => from += at + opening.len(),
            Some(end) => return Some(&value[..end]),
            None => return None,
        }
    }
    None
}

/// `xml.match(/<open>([\s\S]*?)<close>/)`: lo que hay entre el primer `open` y el primer `close` que lo sigue.
fn between<'a>(xml: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let rest = &xml[xml.find(open)? + open.len()..];
    rest.find(close).map(|end| &rest[..end])
}

/// La hora del evento: `new Date(Number(timestamp) || Date.now()).toTimeString().slice(0, 8)`.
fn event_time(xml: &str) -> String {
    // /timestamp="(\d+)"/: solo dígitos y la comilla de cierre justo después.
    let digits = xml.match_indices("timestamp=\"").find_map(|(at, opening)| {
        let value = &xml[at + opening.len()..];
        let end = value.find(|c: char| !c.is_ascii_digit())?;
        (end > 0 && value[end..].starts_with('"')).then(|| &value[..end])
    });
    let ms = match digits.map(str::parse::<u64>) {
        None | Some(Ok(0)) => now_ms(),
        Some(Ok(ms)) if ms <= MAX_DATE_MS => ms as i64,
        // Fuera del rango de `Date`: JS escribe "Invalid Date" y se queda con los primeros 8 caracteres.
        Some(_) => return "Invalid ".to_string(),
    };
    local_time(ms)
}

/// `HH:MM:SS` en la hora local del sistema. Si no se puede averiguar la zona horaria, en UTC.
fn local_time(ms: i64) -> String {
    let (hour, minute, second) = osproc::local_clock(ms);
    format!("{hour:02}:{minute:02}:{second:02}")
}

/// Decodifica UTF-8 por trozos como `setEncoding('utf8')` de Node: un carácter partido entre dos lecturas se
/// completa con la siguiente y los bytes inválidos salen como U+FFFD.
#[derive(Default)]
struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    fn decode(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::with_capacity(self.pending.len());
        let mut rest = self.pending.as_slice();
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    out.push_str(text);
                    rest = &[];
                }
                Err(err) => {
                    let (valid, after) = rest.split_at(err.valid_up_to());
                    out.push_str(&String::from_utf8_lossy(valid));
                    match err.error_len() {
                        Some(invalid) => {
                            out.push(char::REPLACEMENT_CHARACTER);
                            rest = &after[invalid..];
                        }
                        // Carácter cortado al final del trozo: espera a la próxima lectura.
                        None => {
                            rest = after;
                            break;
                        }
                    }
                }
            }
        }
        let consumed = self.pending.len() - rest.len();
        self.pending.drain(..consumed);
        out
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Proceso
// ---------------------------------------------------------------------------------------------------------------

/// Lo que comparten la partida, los hilos lectores y el hilo del cierre forzado.
#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// Avisa cuando termina un lector o el juego.
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// Búfer circular con las últimas líneas del log.
    tail: VecDeque<LogLine>,
    /// Hilos lectores que todavía no terminaron.
    readers: usize,
    /// El launcher pidió cerrar el juego (game.js: `r.killed`).
    killed: bool,
    /// Ya hay un cierre forzado en espera.
    kill_scheduled: bool,
    /// Cómo terminó el juego; `None` mientras corre. Con el valor puesto no se le mandan más señales.
    outcome: Option<Result<ExitInfo>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Espera un aviso como mucho `timeout`.
    fn wait_changed<'a>(&self, state: MutexGuard<'a, State>, timeout: Duration) -> MutexGuard<'a, State> {
        self.changed.wait_timeout(state, timeout).unwrap_or_else(PoisonError::into_inner).0
    }

    /// Guarda una línea en el búfer circular (game.js `pushLogs`, con [`LOG_TAIL_LINES`] en vez de 5000).
    fn remember(&self, line: LogLine) {
        let mut state = self.lock();
        if state.tail.len() >= LOG_TAIL_LINES {
            state.tail.pop_front();
        }
        state.tail.push_back(line);
    }
}

/// Cuenta un hilo lector mientras vive; al soltarse (aunque el hilo termine por un pánico) lo descuenta y avisa.
struct ReaderSlot(Arc<Shared>);

impl ReaderSlot {
    fn new(shared: &Arc<Shared>) -> Self {
        shared.lock().readers += 1;
        ReaderSlot(Arc::clone(shared))
    }
}

impl Drop for ReaderSlot {
    fn drop(&mut self) {
        self.0.lock().readers -= 1;
        self.0.changed.notify_all();
    }
}

/// Una partida en curso. Se comparte entre hilos (`Send + Sync`): uno espera con [`GameProcess::wait`] mientras
/// otro puede llamar a [`GameProcess::stop`].
pub struct GameProcess {
    pid: u32,
    started_at: i64,
    /// El proceso hijo, hasta que `wait` lo toma para esperarlo.
    child: Mutex<Option<Child>>,
    shared: Arc<Shared>,
}

impl fmt::Debug for GameProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GameProcess").field("pid", &self.pid).field("started_at", &self.started_at).finish_non_exhaustive()
    }
}

impl GameProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Momento del arranque (`model::now_ms()` justo antes de lanzar).
    pub fn started_at(&self) -> i64 {
        self.started_at
    }

    /// Pide cerrar el juego (game.js `stop`): marca la partida como cerrada por el launcher (`killed`), manda el
    /// cierre amable al grupo (`osproc::signal_group(pid, false)`) y, si `force` y sigue vivo a los
    /// [`STOP_GRACE_MS`], el forzado. En Windows, con `force` va directo `taskkill /T /F`, como en platform.js.
    /// Devuelve si se pudo mandar la orden; `false` (sin marcar nada) si el juego ya había terminado. No bloquea.
    pub fn stop(&self, force: bool) -> bool {
        let mut state = self.shared.lock();
        if state.outcome.is_some() {
            return false;
        }
        state.killed = true;
        if cfg!(unix) {
            let sent = osproc::signal_group(self.pid, false);
            if sent && force && !state.kill_scheduled {
                let shared = Arc::clone(&self.shared);
                let pid = self.pid;
                state.kill_scheduled = thread::Builder::new().name("venus-cierre".into()).spawn(move || kill_after_grace(&shared, pid)).is_ok();
            }
            sent
        } else {
            osproc::signal_group(self.pid, force)
        }
    }

    /// Espera a que el juego termine y devuelve cómo terminó (`ExitInfo::new`): código de salida (`None` si lo mató
    /// una señal), si lo cerró el launcher y los tiempos. Antes de volver espera a que los hilos lectores hayan
    /// entregado todo el log (como mucho `LOG_DRAIN_MS`, por si otro proceso se quedó con la salida abierta).
    /// Una segunda llamada, incluso desde otro hilo, devuelve el mismo resultado.
    pub fn wait(&self) -> Result<ExitInfo> {
        let child = self.child.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(mut child) = child else {
            let mut state = self.shared.lock();
            loop {
                if let Some(outcome) = &state.outcome {
                    return outcome.clone();
                }
                state = self.shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };

        // Con el proceso terminado pero sin recoger, el cerrojo se toma ANTES de recogerlo: así `stop` y el
        // cierre forzado nunca mandan una señal a un PID que el sistema ya pudo darle a otro programa.
        let (status, mut state) = if wait_unreaped(self.pid) {
            let state = self.shared.lock();
            (child.wait(), state)
        } else {
            let status = child.wait();
            (status, self.shared.lock())
        };
        let ended_at = now_ms();
        let outcome = match status {
            Ok(status) => Ok(ExitInfo::new(status.code(), state.killed, self.started_at, ended_at)),
            Err(err) => Err(Error::io("esperar a que el juego termine", &err)),
        };
        state.outcome = Some(outcome.clone());
        self.shared.changed.notify_all();

        let deadline = Instant::now() + Duration::from_millis(LOG_DRAIN_MS);
        while state.readers > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self.shared.wait_changed(state, left);
        }
        outcome
    }

    /// Las últimas líneas del log (hasta [`LOG_TAIL_LINES`]), para mostrar por qué se cerró.
    pub fn log_tail(&self) -> Vec<LogLine> {
        self.shared.lock().tail.iter().cloned().collect()
    }
}

/// Espera [`STOP_GRACE_MS`] y, si el juego sigue vivo, manda el cierre forzado al grupo. Termina antes si el juego
/// se cierra solo.
fn kill_after_grace(shared: &Shared, pid: u32) {
    let deadline = Instant::now() + Duration::from_millis(STOP_GRACE_MS);
    let mut state = shared.lock();
    while state.outcome.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            osproc::signal_group(pid, true);
            return;
        }
        state = shared.wait_changed(state, left);
    }
}

/// Bloquea hasta que el proceso hijo termina, pero lo deja sin recoger (`WNOWAIT`): mientras siga así el sistema
/// no reutiliza su PID. `false` si no se pudo esperar de esta forma.
#[cfg(unix)]
fn wait_unreaped(pid: u32) -> bool {
    loop {
        // SAFETY: `siginfo_t` es una estructura de C de salida (todo ceros es válido) y `waitid` solo escribe en
        // ella; con `WNOWAIT` no cambia el estado del hijo.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) } == 0 {
            return true;
        }
        if std::io::Error::last_os_error().kind() != ErrorKind::Interrupted {
            return false;
        }
    }
}

#[cfg(not(unix))]
fn wait_unreaped(_pid: u32) -> bool {
    false
}

/// El valor "nice" que Node usa para cada prioridad (`os.constants.priority` en Unix: BELOW_NORMAL 10,
/// ABOVE_NORMAL -7, HIGH -14). `None` = no tocar.
fn nice_value(priority: Priority) -> Option<i32> {
    match priority {
        Priority::Normal => None,
        Priority::Low => Some(10),
        Priority::Above => Some(-7),
        Priority::High => Some(-14),
    }
}

/// `os.setPriority(pid, valor)` de game.js:271-277. Si el sistema no lo permite (subir la prioridad suele pedir
/// permisos) se ignora.
fn set_priority(pid: u32, priority: Priority) {
    let Some(nice) = nice_value(priority) else { return };
    #[cfg(unix)]
    // SAFETY: llamada al sistema sin punteros; si falla solo devuelve -1.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice);
    }
    #[cfg(not(unix))]
    let _ = (pid, nice);
}

/// Reemplaza cada aparición de un secreto por [`REDACTED`]. El parser entrega líneas y eventos completos, así que
/// un token no puede quedar partido entre dos llamadas.
fn redact(text: &mut String, secrets: &[Secret]) {
    for secret in secrets {
        if text.contains(secret.expose()) {
            let clean = text.replace(secret.expose(), REDACTED);
            wipe(text);
            *text = clean;
        }
    }
}

/// Lee una salida del juego hasta que se cierra: decodifica, interpreta, tacha los secretos y reparte cada línea.
fn pump(mut pipe: impl Read, is_stderr: bool, shared: &Shared, events: &Events, secrets: &[Secret]) {
    let mut parser = LogParser::new();
    let mut decoder = Utf8Decoder::default();
    let mut chunk = [0u8; 8192];
    loop {
        let read = match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let text = decoder.decode(&chunk[..read]);
        for mut line in parser.push(&text).unwrap_or_default() {
            redact(&mut line.text, secrets);
            // launch.js:291-293: en stderr, una línea de nivel INFO se muestra como aviso.
            if is_stderr && line.level == LogLevel::Info {
                line.level = LogLevel::Warn;
            }
            shared.remember(line.clone());
            events.emit(Event::Log(line));
        }
    }
}

/// Arranca el hilo que lee una salida del juego. Si el hilo no se puede crear, el pipe se cierra y esa salida se
/// pierde, pero el juego sigue. La copia de los secretos vive mientras el hilo lea y se pone a cero al soltarla.
fn start_reader(pipe: impl Read + Send + 'static, is_stderr: bool, shared: &Arc<Shared>, events: &Events, secrets: &Arc<[Secret]>) {
    let slot = ReaderSlot::new(shared);
    let events = events.clone();
    let secrets = Arc::clone(secrets);
    let name = if is_stderr { "venus-log-err" } else { "venus-log-out" };
    let _ = thread::Builder::new().name(name.into()).spawn(move || pump(pipe, is_stderr, &slot.0, &events, &secrets));
}

/// Lanza el juego (`spawnGame`): `plan.java` con `plan.args`, directorio de trabajo `plan.cwd`, stdin nulo, stdout y
/// stderr por pipe, grupo de procesos propio (`osproc::new_group`) y el entorno heredado pasado por
/// `osproc::clean_env`. Sin shell.
/// - Dos hilos leen stdout y stderr como UTF-8 (con pérdida) y los pasan por un [`LogParser`] cada uno; cada línea
///   se emite como `Event::Log` y se guarda en el búfer circular. En stderr, el nivel Info pasa a Warn.
/// - En cada línea, los secretos sensibles de `plan.secrets` (el token de la sesión) se reemplazan por
///   `model::REDACTED` antes de guardarla y de emitirla: ni la CLI, ni la ventana, ni `log_tail` ven el token.
/// - Prioridad (game.js:271-277): si no es `Normal`, se aplica al PID tras lanzar con los valores de Node
///   (`low` = 10, `above` = -7, `high` = -14 en Unix); si falla se ignora. Fuera de Unix no se cambia.
/// - Si Java no se puede ejecutar → `Err(Spawn)` con el motivo del sistema (sin argumentos); el mismo texto sale
///   antes como una línea de log de nivel Error, igual que en launch.js:295-301.
///
/// No emite `Event::Started` ni `Event::Exited`: eso lo hace la fachada.
pub fn spawn(plan: &LaunchPlan, priority: Priority, events: &Events) -> Result<GameProcess> {
    let mut command = Command::new(&plan.java);
    command.args(&plan.args).current_dir(&plan.cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    osproc::new_group(&mut command);
    osproc::clean_env(&mut command);

    let started_at = now_ms();
    let mut child = command.spawn().map_err(|err| {
        let message = format!("No se pudo iniciar Java: {err}");
        events.emit(Event::Log(LogLine { level: LogLevel::Error, text: message.clone() }));
        Error::new(ErrorCode::Spawn, message).with_detail(plan.java.display().to_string())
    })?;
    let pid = child.id();
    set_priority(pid, priority);

    let shared = Arc::new(Shared::default());
    let secrets: Arc<[Secret]> = plan.secrets.iter().filter(|secret| secret.is_sensitive()).cloned().collect();
    if let Some(stdout) = child.stdout.take() {
        start_reader(stdout, false, &shared, events, &secrets);
    }
    if let Some(stderr) = child.stderr.take() {
        start_reader(stderr, true, &shared, events, &secrets);
    }
    Ok(GameProcess { pid, started_at, child: Mutex::new(Some(child)), shared })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(lines: &[LogLine]) -> Vec<LogLevel> {
        lines.iter().map(|line| line.level).collect()
    }

    fn texts(lines: &[LogLine]) -> Vec<&str> {
        lines.iter().map(|line| line.text.as_str()).collect()
    }

    /// Un evento de log4j como los que escribe Minecraft con la configuración de `logging.client`.
    fn event(attributes: &str, body: &str) -> String {
        format!("<log4j:Event logger=\"net.minecraft.Prueba\" {attributes}>\n{body}\n</log4j:Event>\n")
    }

    fn message(text: &str) -> String {
        format!("  <log4j:Message><![CDATA[{text}]]></log4j:Message>")
    }

    /// El texto de una línea salida de un evento, sin la hora del principio (`[HH:MM:SS] `).
    fn without_time(line: &LogLine) -> &str {
        let bytes = line.text.as_bytes();
        assert!(bytes[0] == b'[' && bytes[3] == b':' && bytes[6] == b':' && &bytes[9..11] == b"] ", "sin hora: {}", line.text);
        &line.text[11..]
    }

    #[test]
    fn plain_text_levels() {
        let mut parser = LogParser::new();
        let input = concat!(
            "[12:00:01] [main/INFO]: Cargando\n",
            "[12:00:02] [Render thread/WARN]: Aviso\n",
            "[12:00:03] [Server thread/ERROR]: Error\n",
            "[12:00:04] [main/FATAL]: Fatal\n",
            "[12:00:05] [main/DEBUG]: Depuración\n",
            "[WARNING] aviso viejo\n",
            "[SEVERE] grave viejo\n",
            "[ERROR] error viejo\n",
            "[WARN] aviso corto\n",
            "sin marca\n",
            "ruta/WARNING] no es un nivel\n",
            "[INFO] entre corchetes no cuenta\n",
            "x/INFO] gana la barra [ERROR]\n",
        );
        let lines = parser.push(input).unwrap();
        use LogLevel::*;
        assert_eq!(levels(&lines), [Info, Warn, Error, Fatal, Debug, Warn, Error, Error, Warn, Info, Info, Info, Info]);
        assert_eq!(lines[0].text, "[12:00:01] [main/INFO]: Cargando");
        assert_eq!(lines[12].text, "x/INFO] gana la barra [ERROR]");
    }

    #[test]
    fn stack_trace_lines_are_errors() {
        let mut parser = LogParser::new();
        let input = concat!(
            "java.lang.RuntimeException: boom\n",
            "\tat net.minecraft.Main.main(Main.java:1)\n",
            "   at otro.Marco(Otro.java:2)\n",
            "Caused by: java.io.IOException\n",
            "Exception in thread \"main\" java.lang.Error\n",
            "[12:00:00] [main/INFO]: at no va al principio\n",
            "\u{A0}at con espacio duro\n",
        );
        let lines = parser.push(input).unwrap();
        use LogLevel::*;
        assert_eq!(levels(&lines), [Info, Error, Error, Error, Error, Info, Error]);
        assert_eq!(lines[1].text, "\tat net.minecraft.Main.main(Main.java:1)", "la sangría se conserva");
    }

    #[test]
    fn blank_lines_are_dropped_and_partial_lines_wait() {
        let mut parser = LogParser::new();
        assert_eq!(parser.push("\n\n   \n\t\n\u{FEFF}\n").unwrap(), []);
        assert_eq!(parser.push("mitad de ").unwrap(), []);
        assert_eq!(parser.push("línea").unwrap(), []);
        assert_eq!(texts(&parser.push("\notra sin terminar").unwrap()), ["mitad de línea"]);
        assert_eq!(texts(&parser.push("\n").unwrap()), ["otra sin terminar"]);
        // U+0085 no es espacio para JS: la línea no cuenta como en blanco.
        assert_eq!(texts(&parser.push("\u{85}\n").unwrap()), ["\u{85}"]);
    }

    #[test]
    fn carriage_returns_follow_the_js_split() {
        let mut parser = LogParser::new();
        // split(/\r?\n/) sobre lo que hay antes del último salto: el \r de la última línea del trozo queda.
        assert_eq!(texts(&parser.push("uno\r\ndos\r\n").unwrap()), ["uno", "dos\r"]);
        assert_eq!(texts(&parser.push("tres\r\r\ncuatro\n").unwrap()), ["tres\r", "cuatro"]);
    }

    #[test]
    fn xml_event_becomes_one_line() {
        let mut parser = LogParser::new();
        let xml = event("timestamp=\"1700000000123\" level=\"WARN\" thread=\"Render thread\"", &message("Hola mundo"));
        let lines = parser.push(&xml).unwrap();
        assert_eq!(lines.len(), 1, "el salto de línea que sigue al evento no es una línea");
        assert_eq!(lines[0].level, LogLevel::Warn);
        assert_eq!(without_time(&lines[0]), "[Render thread/WARN]: Hola mundo");
    }

    #[test]
    fn xml_event_with_throwable_and_multiline_message() {
        let mut parser = LogParser::new();
        let body = format!("{}\n  <log4j:Throwable><![CDATA[java.lang.Error: x\n\tat a.b(C.java:1)\n]]></log4j:Throwable>", message("Reventó\nen dos líneas con ]] y <x>"));
        let lines = parser.push(&event("timestamp=\"1700000000000\" level=\"ERROR\" thread=\"main\"", &body)).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].level, LogLevel::Error);
        assert_eq!(without_time(&lines[0]), "[main/ERROR]: Reventó\nen dos líneas con ]] y <x>\njava.lang.Error: x\n\tat a.b(C.java:1)\n");

        // Una traza vacía no agrega el salto de línea.
        let body = format!("{}\n  <log4j:Throwable><![CDATA[]]></log4j:Throwable>", message(""));
        let lines = parser.push(&event("timestamp=\"1700000000000\" level=\"FATAL\" thread=\"main\"", &body)).unwrap();
        assert_eq!(lines[0].level, LogLevel::Fatal);
        assert_eq!(without_time(&lines[0]), "[main/FATAL]: ");
    }

    #[test]
    fn xml_event_defaults() {
        let mut parser = LogParser::new();
        let lines = parser.push(&event("timestamp=\"1700000000000\"", "  sin mensaje")).unwrap();
        assert_eq!(lines[0].level, LogLevel::Info);
        assert_eq!(without_time(&lines[0]), "[/INFO]: ");

        // Un atributo vacío no coincide con la expresión de JS: se toma el siguiente con contenido.
        let lines = parser.push(&event("timestamp=\"1700000000000\" level=\"\" thread=\"\" level=\"DEBUG\" thread=\"tardío\"", &message("m"))).unwrap();
        assert_eq!(lines[0].level, LogLevel::Debug);
        assert_eq!(without_time(&lines[0]), "[tardío/DEBUG]: m");

        // Nivel que el modelo no distingue: el texto lo conserva.
        let lines = parser.push(&event("timestamp=\"1700000000000\" level=\"TRACE\" thread=\"t\"", &message("m"))).unwrap();
        assert_eq!(lines[0].level, LogLevel::Debug);
        assert_eq!(without_time(&lines[0]), "[t/TRACE]: m");
    }

    #[test]
    fn xml_split_in_arbitrary_chunks() {
        let stream = format!(
            "[12:00:00] [main/INFO]: antes\n{}texto pegado {}cola\n",
            event("timestamp=\"1700000000000\" level=\"INFO\" thread=\"ñandú\"", &message("uno 日本語")),
            event("timestamp=\"1700000001000\" level=\"ERROR\" thread=\"t\"", &message("dos")),
        );
        let whole = LogParser::new().push(&stream).unwrap();
        assert_eq!(levels(&whole), [LogLevel::Info, LogLevel::Info, LogLevel::Info, LogLevel::Error, LogLevel::Info]);
        assert_eq!(whole[0].text, "[12:00:00] [main/INFO]: antes");
        assert_eq!(without_time(&whole[1]), "[ñandú/INFO]: uno 日本語");
        assert_eq!(whole[2].text, "texto pegado ", "lo que precede a un evento sale como texto plano");
        assert_eq!(whole[4].text, "cola");

        let mut parser = LogParser::new();
        let mut by_char = Vec::new();
        for c in stream.chars() {
            by_char.extend(parser.push(c.encode_utf8(&mut [0; 4])).unwrap());
        }
        assert_eq!(by_char, whole, "partir el flujo carácter por carácter da lo mismo");
        assert!(parser.buffer.is_empty());
    }

    #[test]
    fn unfinished_event_waits_for_its_end() {
        let mut parser = LogParser::new();
        assert_eq!(parser.push("<log4j:Event timestamp=\"1700000000000\" level=\"INFO\" thread=\"t\">\n  <log4j:Message><![CDATA[a\nb").unwrap(), []);
        assert_eq!(parser.push("\nc]]></log4j:Message>\n").unwrap(), [], "los saltos de línea de adentro no cortan el evento");
        let lines = parser.push("</log4j:Event>").unwrap();
        assert_eq!(without_time(&lines[0]), "[t/INFO]: a\nb\nc");
    }

    #[test]
    fn event_time_is_local_and_follows_the_js_fallbacks() {
        // 1700000000 s = 22:13:20 UTC. La hora local difiere en un múltiplo de 15 minutos, así que los segundos
        // coinciden y los minutos caen en 13, 28, 43 o 58 sea cual sea la zona horaria de la máquina.
        let time = event_time("timestamp=\"1700000000123\"");
        assert_eq!(time.len(), 8);
        assert_eq!(&time[5..], ":20");
        assert!(["13", "28", "43", "58"].contains(&&time[3..5]), "{time}");
        assert_eq!(event_time("timestamp=\"12x\" timestamp=\"1700000000123\""), time, "el primero con solo dígitos");

        // Sin timestamp (o en cero) se usa la hora actual.
        for xml in ["", "timestamp=\"0\"", "timestamp=\"abc\"", "timestamp=\"123"] {
            let now = event_time(xml);
            assert!(now.len() == 8 && now.as_bytes()[2] == b':' && now.as_bytes()[5] == b':', "{now}");
        }
        // Fuera del rango de Date: los primeros 8 caracteres de "Invalid Date".
        assert_eq!(event_time("timestamp=\"8640000000000001\""), "Invalid ");
        assert_eq!(event_time("timestamp=\"99999999999999999999999\""), "Invalid ");
        assert_ne!(event_time("timestamp=\"8640000000000000\""), "Invalid ");
    }

    #[test]
    fn buffer_is_capped_like_js() {
        let mut parser = LogParser::new();
        assert_eq!(parser.push(&"x".repeat(BUFFER_LIMIT)).unwrap(), []);
        assert_eq!(parser.buffer.len(), BUFFER_LIMIT, "justo en el tope no se recorta");
        assert_eq!(parser.push("y").unwrap(), []);
        assert_eq!(parser.buffer.len(), BUFFER_KEEP);
        assert!(parser.buffer.ends_with("xy"));
        let lines = parser.push("\n").unwrap();
        assert_eq!(lines[0].text.len(), BUFFER_KEEP);

        // El tope se mide en unidades UTF-16: 400 000 "€" son 1,2 MB en UTF-8 pero no llegan al millón.
        let mut parser = LogParser::new();
        parser.push(&"€".repeat(400_000)).unwrap();
        assert_eq!(parser.buffer.len(), 1_200_000);
        // Cada "😀" son dos unidades: 500 001 pasan el tope y quedan 50 000.
        let mut parser = LogParser::new();
        parser.push(&"😀".repeat(500_001)).unwrap();
        assert_eq!(parser.buffer.chars().count(), 50_000);
    }

    #[test]
    fn utf8_decoder_joins_split_characters() {
        let mut decoder = Utf8Decoder::default();
        let bytes = "aé日😀z".as_bytes();
        let mut out = String::new();
        for byte in bytes {
            out.push_str(&decoder.decode(&[*byte]));
        }
        assert_eq!(out, "aé日😀z");
        assert!(decoder.pending.is_empty());

        // Bytes inválidos: un U+FFFD por cada secuencia rota, sin perder lo que sigue.
        assert_eq!(decoder.decode(b"a\xFFb\xC3(c"), "a\u{FFFD}b\u{FFFD}(c");
        // Un carácter cortado queda pendiente hasta la próxima lectura.
        assert_eq!(decoder.decode(b"fin \xE2\x82"), "fin ");
        assert_eq!(decoder.decode(b"\xAC!"), "€!");
    }

    #[test]
    fn node_priority_values() {
        assert_eq!(nice_value(Priority::Normal), None);
        assert_eq!(nice_value(Priority::Low), Some(10));
        assert_eq!(nice_value(Priority::Above), Some(-7));
        assert_eq!(nice_value(Priority::High), Some(-14));
    }

    #[test]
    fn game_process_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<GameProcess>();
    }

    /// Pruebas con un "Java" de mentira: `/bin/sh` ejecutando un script escrito en una carpeta temporal. Nunca se
    /// lanza Minecraft.
    #[cfg(unix)]
    mod game {
        use super::*;
        use crate::model::{MemoryMb, Secret};
        use crate::testutil::TempDir;
        use std::fs;
        use std::path::{Path, PathBuf};

        /// Plan que ejecuta `script` con `/bin/sh` (el script va como primer argumento, seguido de `args`), con
        /// una carpeta `instancia` propia como directorio de trabajo.
        fn fake_java(dir: &Path, script: &str, args: &[&str]) -> LaunchPlan {
            let script_path = dir.join("java-falso.sh");
            fs::write(&script_path, script).unwrap();
            let cwd = dir.join("instancia");
            fs::create_dir_all(&cwd).unwrap();
            let mut all = vec![script_path.to_string_lossy().into_owned()];
            all.extend(args.iter().map(|arg| arg.to_string()));
            LaunchPlan {
                java: PathBuf::from("/bin/sh"),
                java_major: None,
                args: all,
                cwd,
                heap: MemoryMb { min: 256, max: 512 },
                natives_dir: dir.join("natives"),
                secrets: vec![Secret::new("token-super-secreto-123")],
            }
        }

        /// Destino de eventos que guarda las líneas de log.
        fn collector() -> (Events, Arc<Mutex<Vec<LogLine>>>) {
            let lines = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&lines);
            let events = Events::new(move |event| {
                if let Event::Log(line) = event {
                    sink.lock().unwrap().push(line);
                }
            });
            (events, lines)
        }

        /// Espera (hasta 20 s) a que el log tenga una línea que empiece con `prefix` y devuelve lo que sigue.
        fn wait_for_line(game: &GameProcess, prefix: &str) -> String {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(line) = game.log_tail().iter().find(|line| line.text.starts_with(prefix)) {
                    return line.text[prefix.len()..].to_string();
                }
                assert!(Instant::now() < deadline, "el script no escribió «{prefix}»");
                thread::sleep(Duration::from_millis(20));
            }
        }

        /// Verdadero si el proceso ya no corre (no existe o quedó zombi esperando a que lo recojan).
        fn gone(pid: u32) -> bool {
            !osproc::pid_alive(pid) || fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| stat.contains(") Z "))
        }

        fn wait_until_gone(pid: u32) -> bool {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !gone(pid) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            gone(pid)
        }

        #[test]
        fn runs_and_captures_both_outputs() {
            let dir = TempDir::new("process-salidas");
            let script = r#"echo "cwd=$(pwd -P)"
echo "args=$#"
echo "arg1=$1"
if read linea; then echo "stdin=abierto"; else echo "stdin=vacío"; fi
printf '<log4j:Event logger="x" timestamp="1700000000000" level="INFO" thread="Render thread">\n  <log4j:Message><![CDATA[desde xml]]></log4j:Message>\n</log4j:Event>\n'
echo "[12:00:00] [main/INFO]: info por stderr" >&2
echo "[12:00:01] [main/ERROR]: error por stderr" >&2
echo "[12:00:02] [main/DEBUG]: debug por stderr" >&2
exit 3
"#;
            let plan = fake_java(dir.path(), script, &["-DFabricMcEmu= net.minecraft.client.main.Main ", "--accessToken"]);
            let (events, seen) = collector();
            let before = now_ms();
            let game = spawn(&plan, Priority::Normal, &events).unwrap();
            assert!(game.pid() > 0);
            assert!(game.started_at() >= before);

            let exit = game.wait().unwrap();
            assert_eq!(exit.code, Some(3));
            assert!(exit.crashed && !exit.killed);
            assert_eq!(exit.started_at, game.started_at());
            assert!(exit.ended_at >= exit.started_at);

            let seen = seen.lock().unwrap().clone();
            let find = |start: &str| seen.iter().find(|line| line.text.contains(start)).unwrap_or_else(|| panic!("falta «{start}»")).clone();
            assert_eq!(find("cwd=").text, format!("cwd={}", fs::canonicalize(&plan.cwd).unwrap().display()));
            assert_eq!(find("args=").text, "args=2");
            assert_eq!(find("arg1=").text, "arg1=-DFabricMcEmu= net.minecraft.client.main.Main ", "un argumento con espacios llega entero");
            assert_eq!(find("stdin=").text, "stdin=vacío", "la entrada estándar es nula");
            let xml = find("desde xml");
            assert_eq!((xml.level, without_time(&xml)), (LogLevel::Info, "[Render thread/INFO]: desde xml"));
            // stderr: Info pasa a Warn (el texto no cambia); los demás niveles quedan.
            assert_eq!(find("info por stderr"), LogLine { level: LogLevel::Warn, text: "[12:00:00] [main/INFO]: info por stderr".into() });
            assert_eq!(find("error por stderr").level, LogLevel::Error);
            assert_eq!(find("debug por stderr").level, LogLevel::Debug);
            assert_eq!(seen.len(), 8);

            // El búfer tiene las mismas líneas; cada salida conserva su orden.
            let tail = game.log_tail();
            assert_eq!(tail.len(), 8);
            let stdout_order: Vec<&LogLine> = tail.iter().filter(|line| !line.text.contains("stderr")).collect();
            assert!(stdout_order[0].text.starts_with("cwd=") && stdout_order[4].text.ends_with("desde xml"));
            assert!(seen.iter().all(|line| tail.contains(line)));

            // Ya terminó: otra espera devuelve lo mismo y no hay nada que cerrar.
            assert_eq!(game.wait().unwrap(), exit);
            assert!(!game.stop(true));
            assert!(!format!("{game:?}").contains("java-falso"), "Debug no muestra argumentos");
        }

        /// Minecraft 1.7 a 1.8.9 escribe el token al arrancar: "(Session ID is token:<token>:<uuid>)".
        #[test]
        fn the_session_token_never_reaches_the_log() {
            let dir = TempDir::new("process-token");
            let script = r#"token="$2"
echo "[12:00:00] [Client thread/INFO]: (Session ID is token:$token:0123456789abcdef0123456789abcdef)"
echo "[12:00:01] [main/INFO]: argumentos: --accessToken $token --version 1.8.9" >&2
printf '<log4j:Event logger="x" timestamp="1700000000000" level="INFO" thread="main">\n  <log4j:Message><![CDATA[dos veces %s y %s]]></log4j:Message>\n</log4j:Event>\n' "$token" "$token"
echo "línea común"
"#;
            let plan = fake_java(dir.path(), script, &["--accessToken", "token-super-secreto-123"]);
            assert!(plan.args.iter().any(|arg| arg == "token-super-secreto-123"), "Java sí recibe el token real");
            let (events, seen) = collector();
            let game = spawn(&plan, Priority::Normal, &events).unwrap();
            assert_eq!(game.wait().unwrap().code, Some(0));

            let seen = seen.lock().unwrap().clone();
            let tail = game.log_tail();
            assert_eq!((seen.len(), tail.len()), (4, 4));
            for line in seen.iter().chain(&tail) {
                assert!(!line.text.contains("super-secreto"), "el token salió por el log: {}", line.text);
            }
            let find = |part: &str| seen.iter().find(|line| line.text.contains(part)).unwrap_or_else(|| panic!("falta «{part}»")).text.clone();
            assert_eq!(find("Session ID"), format!("[12:00:00] [Client thread/INFO]: (Session ID is token:{REDACTED}:0123456789abcdef0123456789abcdef)"));
            assert_eq!(find("argumentos"), format!("[12:00:01] [main/INFO]: argumentos: --accessToken {REDACTED} --version 1.8.9"));
            assert!(find("dos veces").ends_with(&format!("dos veces {REDACTED} y {REDACTED}")));
            assert_eq!(find("línea común"), "línea común");
        }

        /// Un token de relleno ("0", cuentas sin conexión) no es un secreto: no se tacha cada cero del log.
        #[test]
        fn placeholder_tokens_are_not_redacted() {
            let dir = TempDir::new("process-token-relleno");
            let mut plan = fake_java(dir.path(), "echo \"cargados 100 de 200 mods\"\n", &[]);
            plan.secrets = vec![Secret::new("0")];
            let game = spawn(&plan, Priority::Normal, &Events::none()).unwrap();
            game.wait().unwrap();
            assert_eq!(texts(&game.log_tail()), ["cargados 100 de 200 mods"]);
        }

        #[test]
        fn log_tail_keeps_the_last_lines() {
            let dir = TempDir::new("process-bufer");
            let total = LOG_TAIL_LINES + 50;
            let script = format!("i=0\nwhile [ $i -lt {total} ]; do echo \"línea $i\"; i=$((i+1)); done\n");
            let (events, seen) = collector();
            let game = spawn(&fake_java(dir.path(), &script, &[]), Priority::Normal, &events).unwrap();
            let exit = game.wait().unwrap();
            assert_eq!((exit.code, exit.crashed), (Some(0), false));

            assert_eq!(seen.lock().unwrap().len(), total, "los eventos llevan todas las líneas");
            let tail = game.log_tail();
            assert_eq!(tail.len(), LOG_TAIL_LINES);
            assert_eq!(tail[0].text, "línea 50");
            assert_eq!(tail[LOG_TAIL_LINES - 1].text, format!("línea {}", total - 1));
        }

        #[test]
        fn graceful_stop_reaches_the_whole_group() {
            let dir = TempDir::new("process-grupo");
            let game = Arc::new(spawn(&fake_java(dir.path(), "sleep 60 &\necho \"hijo=$!\"\nwait\n", &[]), Priority::Normal, &Events::none()).unwrap());
            let grandchild: u32 = wait_for_line(&game, "hijo=").parse().unwrap();

            // Grupo de procesos propio, con el juego como líder.
            let pid = game.pid() as libc::pid_t;
            // SAFETY: consultas sin efectos.
            let (group, own_group) = unsafe { (libc::getpgid(pid), libc::getpgid(0)) };
            assert_eq!(group, pid);
            assert_ne!(group, own_group);

            // Un hilo espera mientras otro pide el cierre.
            let waiter = {
                let game = Arc::clone(&game);
                thread::spawn(move || game.wait())
            };
            thread::sleep(Duration::from_millis(100));
            assert!(game.stop(false));
            let exit = waiter.join().unwrap().unwrap();
            assert_eq!(exit.code, None, "lo terminó la señal");
            assert!(exit.killed && !exit.crashed);
            assert!(wait_until_gone(grandchild), "el cierre llega a los procesos hijos del juego");
            assert!(!game.stop(false), "ya terminó");
        }

        #[test]
        fn exit_code_after_stop_is_not_a_crash() {
            let dir = TempDir::new("process-143");
            // Como Java: al recibir SIGTERM sale con 143.
            let script = "trap 'exit 143' TERM\necho listo\nwhile :; do sleep 0.05; done\n";
            let game = spawn(&fake_java(dir.path(), script, &[]), Priority::Normal, &Events::none()).unwrap();
            wait_for_line(&game, "listo");
            let asked = Instant::now();
            assert!(game.stop(true));
            let exit = game.wait().unwrap();
            assert_eq!(exit.code, Some(143));
            assert!(exit.killed && !exit.crashed);
            assert!(asked.elapsed() < Duration::from_millis(STOP_GRACE_MS), "se cerró solo, sin esperar al cierre forzado");
        }

        #[test]
        fn forced_stop_kills_after_the_grace_period() {
            let dir = TempDir::new("process-forzado");
            let game = spawn(&fake_java(dir.path(), "trap '' TERM\necho listo\nsleep 60\n", &[]), Priority::Normal, &Events::none()).unwrap();
            wait_for_line(&game, "listo");
            // El cierre amable no programa el forzado (control parental: SIGTERM sin SIGKILL).
            assert!(game.stop(false));
            assert!(!game.shared.lock().kill_scheduled);
            let asked = Instant::now();
            assert!(game.stop(true));
            assert!(game.stop(true), "repetir la orden no molesta");
            assert!(game.shared.lock().kill_scheduled);
            let exit = game.wait().unwrap();
            let elapsed = asked.elapsed();
            assert_eq!(exit.code, None);
            assert!(exit.killed && !exit.crashed);
            assert!(elapsed >= Duration::from_millis(STOP_GRACE_MS - 200), "el cierre forzado llegó antes de tiempo: {elapsed:?}");
            assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
        }

        #[test]
        fn wait_does_not_hang_on_an_inherited_pipe() {
            let dir = TempDir::new("process-nieto");
            // El proceso de fondo hereda la salida y la deja abierta después de que el "juego" termina.
            let game = spawn(&fake_java(dir.path(), "sleep 60 &\necho \"hijo=$!\"\nexit 0\n", &[]), Priority::Normal, &Events::none()).unwrap();
            let started = Instant::now();
            let exit = game.wait().unwrap();
            let elapsed = started.elapsed();
            let grandchild: libc::pid_t = wait_for_line(&game, "hijo=").parse().unwrap();
            // SAFETY: señal a un proceso que lanzó esta misma prueba.
            unsafe { libc::kill(grandchild, libc::SIGKILL) };
            assert_eq!((exit.code, exit.crashed), (Some(0), false));
            assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
        }

        #[test]
        fn spawn_failure_reports_without_arguments() {
            let dir = TempDir::new("process-sin-java");
            let mut plan = fake_java(dir.path(), "exit 0\n", &["--accessToken", "token-super-secreto-123"]);
            plan.java = dir.path().join("no-existe").join("java");
            let (events, seen) = collector();
            let err = spawn(&plan, Priority::High, &events).unwrap_err();
            assert_eq!(err.code, ErrorCode::Spawn);
            assert!(err.message.starts_with("No se pudo iniciar Java: "), "{}", err.message);
            assert_eq!(err.detail.as_deref(), Some(plan.java.to_string_lossy().as_ref()));
            assert!(!format!("{err:?}").contains("secreto") && !format!("{err:?}").contains("accessToken"));
            // launch.js:295-301: el motivo también sale como una línea de log de error.
            assert_eq!(*seen.lock().unwrap(), [LogLine { level: LogLevel::Error, text: err.message.clone() }]);
        }

        #[test]
        fn priority_is_applied_to_the_new_process() {
            let dir = TempDir::new("process-prioridad");
            let game = spawn(&fake_java(dir.path(), "echo listo\nsleep 60\n", &[]), Priority::Low, &Events::none()).unwrap();
            // SAFETY: consultas sin efectos.
            let (inherited, applied) = unsafe { (libc::getpriority(libc::PRIO_PROCESS, 0), libc::getpriority(libc::PRIO_PROCESS, game.pid() as libc::id_t)) };
            // Bajar la prioridad siempre se puede; subirla (si las pruebas ya corren con menos de 10) depende de
            // los permisos y, si el sistema se niega, se ignora.
            assert!(applied == 10 || (inherited > 10 && applied == inherited), "heredada {inherited}, aplicada {applied}");
            assert!(game.stop(true));
            assert_eq!(game.wait().unwrap().code, None);
        }
    }
}
