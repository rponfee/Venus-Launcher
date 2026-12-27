// Venus Launcher X - línea de comandos del modo Rendimiento (binario `venus`).
// Solo analiza argumentos y muestra resultados: todo el trabajo lo hace la fachada `venus_core::Engine`.

mod interrupt;
mod mcp;
mod output;

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use venus_core::{
    format_playtime, AccountKind, AccountState, CancelFlag, DoctorStatus, Engine, Error, ErrorCode, Event, Events, HandoverArgs, Instance, LogLevel, Playability, Result, Stage,
};

use output::{err, out};

const HELP: &str = "\
venus - Venus Launcher X, modo Rendimiento

Uso: venus [opciones] <comando>

Comandos:
  list                    Lista las instancias
  account                 Muestra la cuenta activa
  play <id> [--dry-run]   Lanza una instancia y espera a que el juego termine (Ctrl+C lo cierra).
                          Con --dry-run solo muestra la carpeta de trabajo, el Java y los
                          argumentos, uno por línea y con el token oculto
  doctor [id]             Revisa la carpeta de datos, el entorno y los archivos de las instancias
                          (o de una sola)
  mcp                     Servidor MCP por entrada y salida estándar: conecta las instancias con
                          Claude Code, Claude Desktop o Codex (lo abre ese programa, no una persona)
  help                    Muestra esta ayuda
  version                 Muestra la versión

Opciones:
  --json                  Salida en JSON (list, account, doctor y play --dry-run)
  --data-dir=<ruta>       Carpeta de datos (por defecto, la misma que usa el modo Calidad)
  --quality-exec=<ruta>   Ejecutable del modo Calidad
  --quality-arg=<valor>   Argumento previo de ese ejecutable (se puede repetir)
  --wait-pid=<pid>        Espera a que ese proceso termine antes de escribir datos
  --lang=<código>         Idioma

Códigos de salida:
  0  todo bien                 3   hay que usar el modo Calidad (instalar, reparar o iniciar sesión)
  1  error                     4   el modo Calidad u otra copia del modo Rendimiento están abiertos
  2  argumentos incorrectos    10  el juego terminó con error
                               130 se canceló antes de abrir el juego";

/// Código de salida cuando el juego terminó con error.
const EXIT_GAME_CRASHED: u8 = 10;
/// Código de salida cuando se canceló la preparación con Ctrl+C (128 + SIGINT, como hace un shell).
const EXIT_CANCELLED: u8 = 130;
/// Cada cuánto se mira si llegó un Ctrl+C mientras hay una partida.
const INTERRUPT_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
enum Command {
    List,
    Account,
    Play { id: String, dry_run: bool },
    Doctor { id: Option<String> },
    Mcp,
    Help,
    Version,
}

/// Lo que se pidió por línea de comandos, además de las opciones de traspaso.
#[derive(Debug, PartialEq, Eq)]
struct Invocation {
    command: Command,
    json: bool,
}

fn usage(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::Usage, message)
}

/// Separa las opciones de traspaso y `--json` (van en cualquier lugar) y reconoce el comando. Sin comando se
/// muestra la ayuda.
fn parse(args: &[String]) -> Result<(HandoverArgs, Invocation)> {
    let (handover, rest) = HandoverArgs::parse(args)?;
    let json = rest.iter().any(|word| word == "--json");
    let mut words = rest.iter().map(String::as_str).filter(|word| *word != "--json");
    let command = match words.next() {
        None | Some("help" | "--help" | "-h") => Command::Help,
        Some("version" | "--version" | "-V") => Command::Version,
        Some("list") => Command::List,
        Some("account") => Command::Account,
        Some("mcp") => Command::Mcp,
        Some("doctor") => Command::Doctor { id: words.next().map(|id| plain_word("doctor", id)).transpose()? },
        Some("play") => {
            let mut id = None;
            let mut dry_run = false;
            for word in words.by_ref() {
                match word {
                    "--dry-run" => dry_run = true,
                    value if id.is_none() => id = Some(plain_word("play", value)?),
                    extra => return Err(usage(format!("Sobra un argumento: {extra}"))),
                }
            }
            Command::Play { id: id.ok_or_else(|| usage("Falta el id de la instancia: venus play <id> [--dry-run]"))?, dry_run }
        }
        Some(other) => return Err(usage(format!("Comando desconocido: {other}"))),
    };
    if let Some(extra) = words.next() {
        return Err(usage(format!("Sobra un argumento: {extra}")));
    }
    if json && matches!(command, Command::Play { dry_run: false, .. }) {
        return Err(usage("--json no se puede usar al jugar: solo con play --dry-run"));
    }
    Ok((handover, Invocation { command, json }))
}

/// Un id de instancia: cualquier palabra que no parezca una opción.
fn plain_word(command: &str, word: &str) -> Result<String> {
    if word.starts_with("--") {
        Err(usage(format!("Opción desconocida para {command}: {word}")))
    } else {
        Ok(word.to_string())
    }
}

/// Código de salida de un error (ver la ayuda).
fn exit_code(err: &Error) -> u8 {
    match err.code {
        ErrorCode::Usage => 2,
        ErrorCode::QualityRunning | ErrorCode::LockBusy => 4,
        ErrorCode::Cancelled => EXIT_CANCELLED,
        _ if err.needs_quality() => 3,
        _ => 1,
    }
}

fn print_json(value: &Value) {
    // `Value` siempre se puede escribir como texto: no hay claves que no sean cadenas.
    out(serde_json::to_string_pretty(value).unwrap_or_default());
}

fn pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    format!("{text}{}", " ".repeat(width.saturating_sub(len)))
}

fn loader_label(loader: &str) -> &str {
    match loader {
        "" | "vanilla" => "Vanilla",
        "fabric" => "Fabric",
        "quilt" => "Quilt",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        other => other,
    }
}

/// Por qué una instancia no se puede lanzar acá; `None` si está lista.
fn blocked_reason(engine: &Engine, instance: &Instance) -> Option<String> {
    match engine.playability(instance) {
        Playability::Ready => None,
        Playability::NeedsQuality(reason) => Some(reason.message()),
    }
}

fn cmd_list(engine: &Engine, json: bool) -> Result<u8> {
    let instances = engine.instances();
    if json {
        let list: Vec<Value> = instances
            .iter()
            .map(|i| {
                let reason = blocked_reason(engine, i);
                json!({
                    "id": i.id,
                    "name": i.name,
                    "loader": i.loader,
                    "mcVersion": i.mc_version,
                    "versionId": i.version_id,
                    "installed": i.installed,
                    "favorite": i.favorite,
                    "lastPlayed": i.last_played,
                    "playtime": i.playtime,
                    "launches": i.launches,
                    "ready": reason.is_none(),
                    "reason": reason,
                })
            })
            .collect();
        print_json(&Value::Array(list));
        return Ok(0);
    }
    if instances.is_empty() {
        out("No hay instancias todavía. Creá una en el modo Calidad.");
        return Ok(0);
    }
    let id_width = instances.iter().map(|i| i.id.chars().count()).max().unwrap_or(0).max(2);
    let name_width = instances.iter().map(|i| i.name.chars().count()).max().unwrap_or(0).max(6);
    out(format!("  {}  {}  {}  {}  ESTADO", pad("ID", id_width), pad("NOMBRE", name_width), pad("VERSIÓN", 20), pad("JUGADO", 12)));
    for instance in &instances {
        let version = format!("{} {}", loader_label(&instance.loader), instance.mc_version);
        let played = if instance.last_played > 0 { format_playtime(instance.playtime) } else { "sin jugar".to_string() };
        let state = blocked_reason(engine, instance).map_or("lista".to_string(), |reason| format!("modo Calidad: {reason}"));
        let star = if instance.favorite { "*" } else { " " };
        out(format!("{star} {}  {}  {}  {}  {state}", pad(&instance.id, id_width), pad(&instance.name, name_width), pad(&version, 20), pad(&played, 12)));
    }
    Ok(0)
}

/// Solo el tipo y el nombre visible de la cuenta activa: nada de identificadores ni vencimientos.
fn cmd_account(engine: &Engine, json: bool) -> Result<u8> {
    let view = engine.accounts()?;
    let Some(active) = view.active_account() else {
        if json {
            print_json(&json!({ "active": null, "count": 0 }));
        } else {
            out("No hay ninguna cuenta. Agregá una en el modo Calidad.");
        }
        return Ok(3);
    };
    let ready = active.state == AccountState::Ready;
    if json {
        let kind = match active.kind {
            AccountKind::Msa => "msa",
            AccountKind::Offline => "offline",
        };
        print_json(&json!({ "active": { "kind": kind, "name": active.name, "ready": ready }, "count": view.accounts.len() }));
        return Ok(0);
    }
    let kind = match active.kind {
        AccountKind::Msa => "Microsoft",
        AccountKind::Offline => "sin conexión",
    };
    out(format!("Cuenta activa: {} ({kind})", active.name));
    if ready {
        out("Estado: lista para jugar");
    } else {
        out("Estado: necesita iniciar sesión de nuevo en el modo Calidad");
    }
    if view.accounts.len() > 1 {
        out(format!("Otras cuentas: {} (se cambia de cuenta en el modo Calidad)", view.accounts.len() - 1));
    }
    Ok(0)
}

fn cmd_dry_run(engine: &Engine, id: &str, json: bool) -> Result<u8> {
    let plan = engine.dry_run(id)?;
    let args = plan.redacted_args();
    if json {
        print_json(&json!({
            "cwd": plan.cwd.to_string_lossy(),
            "java": plan.java.to_string_lossy(),
            "javaMajor": plan.java_major,
            "memory": { "min": plan.heap.min, "max": plan.heap.max },
            "args": args,
        }));
        return Ok(0);
    }
    out(format!("carpeta: {}", plan.cwd.display()));
    out(format!("java: {}", plan.java.display()));
    out(format!("versión de Java: {}", plan.java_major.map_or("desconocida".to_string(), |major| major.to_string())));
    out(format!("memoria: -Xms{}M -Xmx{}M", plan.heap.min, plan.heap.max));
    out(format!("argumentos ({}):", args.len()));
    for arg in args {
        out(format!("  {arg}"));
    }
    Ok(0)
}

fn stage_text(stage: Stage) -> &'static str {
    match stage {
        Stage::Resolving => "Leyendo la instancia y la versión",
        Stage::Verifying => "Comprobando archivos",
        Stage::Downloading => "Bajando lo que falta",
        Stage::Java => "Eligiendo Java",
        Stage::Account => "Preparando la cuenta",
        Stage::Natives => "Preparando la carpeta del juego",
        Stage::Starting => "Abriendo el juego",
    }
}

/// Los eventos van a stderr y el log del juego a stdout, para poder redirigir cada uno por separado. Todo pasa por
/// `output`: si la terminal se cerró o la tubería se rompió, se deja de escribir y la partida sigue hasta quedar
/// registrada.
fn print_event(event: Event) {
    match event {
        Event::Stage(stage) => err(format!("[venus] {}...", stage_text(stage))),
        Event::Progress(p) if p.done_files == p.total_files => err(format!("[venus] {}: {} archivos", p.label, p.total_files)),
        Event::Progress(_) => {}
        Event::Warning(text) => err(format!("[venus] Aviso: {text}")),
        Event::Started { pid, .. } => err(format!("[venus] Juego en marcha (pid {pid})")),
        Event::Log(line) => match line.level {
            LogLevel::Error | LogLevel::Fatal | LogLevel::Warn => err(line.text),
            LogLevel::Info | LogLevel::Debug => out(line.text),
        },
        Event::Exited(exit) => match exit.code {
            Some(code) => err(format!("[venus] El juego terminó (código {code})")),
            None => err("[venus] El juego terminó por una señal"),
        },
    }
}

/// Lanza la instancia y, mientras tanto, atiende los pedidos de cierre (`interrupts` dice cuántos van): el primero
/// corta la preparación o pide al juego que cierre; el segundo lo fuerza. Así la partida siempre queda registrada
/// y el juego no sigue abierto sin nadie que lea su salida.
fn play_watching(engine: &Engine, id: &str, events: &Events, interrupts: &(dyn Fn() -> u32 + Sync)) -> Result<u8> {
    let cancel = CancelFlag::new();
    let finished = AtomicBool::new(false);
    let exit = std::thread::scope(|scope| {
        scope.spawn(|| {
            // 0 = nada pedido, 1 = cierre amable enviado, 2 = cierre forzado enviado.
            let mut sent = 0;
            while !finished.load(Ordering::SeqCst) {
                let wanted = interrupts().min(2);
                if wanted > 0 {
                    cancel.cancel();
                }
                // `stop` da falso mientras se prepara: se reintenta hasta que el juego exista o la partida termine.
                if wanted > sent && engine.stop(id, wanted > 1) {
                    err(format!("[venus] {}", if wanted > 1 { "Forzando el cierre del juego..." } else { "Cerrando el juego (Ctrl+C otra vez para forzarlo)..." }));
                    sent = wanted;
                }
                std::thread::sleep(INTERRUPT_POLL);
            }
        });
        let result = engine.play(id, events, &cancel);
        finished.store(true, Ordering::SeqCst);
        result
    })?;
    Ok(if exit.crashed { EXIT_GAME_CRASHED } else { 0 })
}

fn cmd_play(engine: &Engine, id: &str) -> Result<u8> {
    interrupt::install();
    play_watching(engine, id, &Events::new(print_event), &interrupt::count)
}

fn cmd_doctor(engine: &Engine, id: Option<&str>, json: bool) -> Result<u8> {
    let checks = engine.doctor(id);
    let failed = checks.iter().any(|c| c.status == DoctorStatus::Failed);
    if json {
        let list: Vec<Value> = checks.iter().map(|c| json!({ "name": c.name, "status": c.status.as_str(), "detail": c.detail })).collect();
        print_json(&Value::Array(list));
    } else {
        let width = checks.iter().map(|c| c.name.chars().count()).max().unwrap_or(0);
        for check in &checks {
            let mark = match check.status {
                DoctorStatus::Ok => "[ ok  ]",
                DoctorStatus::Warning => "[aviso]",
                DoctorStatus::Failed => "[falla]",
            };
            out(format!("{mark} {}  {}", pad(&check.name, width), check.detail));
        }
    }
    Ok(u8::from(failed))
}

/// Cómo abre el servidor MCP una partida: este mismo ejecutable, sobre la misma carpeta de datos.
fn mcp_play_command(handover: &HandoverArgs) -> Vec<String> {
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let mut command = vec![exe.to_string_lossy().into_owned()];
    if let Some(dir) = &handover.data_dir {
        command.push(format!("--data-dir={}", dir.display()));
    }
    command
}

fn run(args: &[String]) -> Result<u8> {
    let (handover, Invocation { command, json }) = parse(args)?;
    match command {
        Command::Help => {
            out(HELP);
            Ok(0)
        }
        Command::Version => {
            out(format!("venus {}", venus_core::VERSION));
            Ok(0)
        }
        command => {
            let play_command = mcp_play_command(&handover);
            let engine = Engine::open(handover);
            let code = match &command {
                Command::List => cmd_list(&engine, json),
                Command::Account => cmd_account(&engine, json),
                Command::Play { id, dry_run: true } => cmd_dry_run(&engine, id, json),
                Command::Play { id, dry_run: false } => cmd_play(&engine, id),
                Command::Doctor { id } => cmd_doctor(&engine, id.as_deref(), json),
                Command::Mcp => {
                    let tools = mcp::EngineTools::new(&engine, play_command);
                    mcp::serve(&tools, std::io::stdin().lock(), std::io::stdout().lock());
                    Ok(0)
                }
                Command::Help | Command::Version => Ok(0),
            };
            engine.leave_performance();
            code
        }
    }
}

fn main() -> ExitCode {
    // Durante una partida este proceso tiene la sesión de la cuenta en memoria: que un fallo no la vuelque a disco.
    venus_core::osproc::harden_process();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            err(format!("venus: {} [{}]", error.message, error.code.as_str()));
            if error.code == ErrorCode::Usage {
                err("Probá «venus help».");
            } else if error.needs_quality() {
                err("Abrí el modo Calidad para resolverlo.");
            }
            ExitCode::from(exit_code(&error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn command(list: &[&str]) -> Command {
        parse(&args(list)).unwrap().1.command
    }

    #[test]
    fn commands_are_recognized() {
        assert_eq!(command(&[]), Command::Help);
        assert_eq!(command(&["--help"]), Command::Help);
        assert_eq!(command(&["version"]), Command::Version);
        assert_eq!(command(&["list"]), Command::List);
        assert_eq!(command(&["account"]), Command::Account);
        assert_eq!(command(&["doctor"]), Command::Doctor { id: None });
        assert_eq!(command(&["doctor", "fabric-26.2"]), Command::Doctor { id: Some("fabric-26.2".into()) });
        assert_eq!(command(&["play", "fabric-26.2"]), Command::Play { id: "fabric-26.2".into(), dry_run: false });
        assert_eq!(command(&["play", "--dry-run", "fabric-26.2"]), Command::Play { id: "fabric-26.2".into(), dry_run: true });
    }

    #[test]
    fn options_can_go_anywhere() {
        let (handover, invocation) = parse(&args(&["--data-dir=/datos", "play", "--json", "x", "--wait-pid=7", "--dry-run"])).unwrap();
        assert_eq!(handover.data_dir.as_deref(), Some(std::path::Path::new("/datos")));
        assert_eq!(handover.wait_pid, Some(7));
        assert_eq!(invocation, Invocation { command: Command::Play { id: "x".into(), dry_run: true }, json: true });
        assert!(parse(&args(&["--json", "list"])).unwrap().1.json);
        assert!(!parse(&args(&["list"])).unwrap().1.json);
    }

    #[test]
    fn bad_arguments_are_usage_errors() {
        let cases: [&[&str]; 9] =
            [&["play"], &["play", "a", "b"], &["play", "a", "--rapido"], &["play", "a", "--json"], &["list", "sobra"], &["doctor", "a", "b"], &["doctor", "--todo"], &["bailar"], &["--wait-pid=x", "list"]];
        for bad in cases {
            let err = parse(&args(bad)).unwrap_err();
            assert_eq!(err.code, ErrorCode::Usage, "{bad:?}");
            assert_eq!(exit_code(&err), 2);
        }
    }

    /// Ctrl+C con el juego abierto: se le pide que cierre, la partida queda registrada como cerrada por el
    /// launcher y la CLI termina bien. El "juego" es un script que duerme.
    #[cfg(unix)]
    #[test]
    fn an_interrupt_closes_the_game_and_the_session_is_still_recorded() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::AtomicU32;
        use std::sync::Arc;
        use venus_core::jsonio;

        let root = std::env::temp_dir().join(format!("venus-cli-interrupcion-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let engine = Engine::with_paths(venus_core::Paths::new(&root), HandoverArgs::default());
        let paths = engine.paths();
        let java = root.join("java-falso");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&java, "#!/bin/sh\nif [ \"$1\" = \"-version\" ]; then exit 0; fi\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
        jsonio::write(&paths.version_json("v1"), &json!({"id": "v1", "mainClass": "juego.Main", "minecraftArguments": "", "libraries": []})).unwrap();
        std::fs::write(paths.version_jar("v1"), b"jar").unwrap();
        let instance = json!({"name": "Prueba", "loader": "vanilla", "mcVersion": "1.0", "versionId": "v1", "installed": true, "java": {"path": java.to_string_lossy()}});
        jsonio::write(&paths.instance_meta("prueba"), &instance).unwrap();
        jsonio::write(&paths.data("accounts.json"), &json!({"accounts": [{"id": "offline-1", "type": "offline", "name": "Jugador", "uuid": "00000000000000000000000000000001"}]})).unwrap();

        // El pedido de cierre "llega" cuando el juego ya está en marcha.
        let interrupts = Arc::new(AtomicU32::new(0));
        let on_started = Arc::clone(&interrupts);
        let events = Events::new(move |event| {
            if matches!(event, Event::Started { .. }) {
                on_started.store(1, Ordering::SeqCst);
            }
        });
        let code = play_watching(&engine, "prueba", &events, &|| interrupts.load(Ordering::SeqCst)).unwrap();
        assert_eq!(code, 0, "cerrado a pedido no es un error del juego");

        let stats = jsonio::read(&paths.data("stats.json")).unwrap();
        assert_eq!(stats["sessions"][0]["killed"], true);
        assert_eq!(stats["sessions"][0]["crashed"], false);
        assert_eq!(engine.instance("prueba").unwrap().launches, 1);
        drop(engine);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exit_codes_follow_the_help() {
        assert_eq!(exit_code(&Error::new(ErrorCode::NeedsQuality, "x")), 3);
        assert_eq!(exit_code(&Error::new(ErrorCode::SessionExpired, "x")), 3);
        assert_eq!(exit_code(&Error::new(ErrorCode::QualityRunning, "x")), 4);
        assert_eq!(exit_code(&Error::new(ErrorCode::LockBusy, "x")), 4);
        assert_eq!(exit_code(&Error::new(ErrorCode::Cancelled, "x")), 130);
        assert_eq!(exit_code(&Error::new(ErrorCode::Download, "x")), 1);
    }
}
