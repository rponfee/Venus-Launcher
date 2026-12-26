// Servidor MCP local (`venus mcp`): le da a Claude Code, Claude Desktop, Codex u otro cliente MCP acceso a las
// instancias de Venus Launcher con la IA de la cuenta de la persona. Habla JSON-RPC 2.0 por la entrada y la salida
// estándar, un mensaje por línea (transporte "stdio" de MCP): por la salida estándar solo salen respuestas.
//
// Es local y de alcance corto a propósito: no abre puertos ni túneles, no instala ni borra nada y no ve tokens.
// Lee instancias, cuenta, mods, registros y reportes de error, y puede abrir el juego (el cliente pide permiso antes
// de cada herramienta). Los registros se devuelven con los secretos tachados.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use serde_json::{json, Map, Value};
use venus_core::{AccountKind, AccountState, DoctorStatus, Engine, Instance, Playability};

/// Versiones del protocolo que se aceptan, de la más nueva a la más vieja. Si el cliente pide otra, se ofrece la
/// primera y el cliente decide si sigue.
const PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

const DEFAULT_LOG_LINES: usize = 150;
const MAX_LOG_LINES: usize = 400;
/// Tope de texto por respuesta: un registro entero no entra en el contexto de un modelo.
const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_MODS: usize = 500;

const INSTRUCTIONS: &str = "Venus Launcher es un launcher de Minecraft. Estas herramientas leen las instancias de la \
persona (versión, loader, mods, registros y reportes de error) y pueden abrir el juego. Para saber por qué se cerró \
el juego, leé primero venus_latest_crash y después venus_read_log de esa instancia. Instalar versiones o mods, \
iniciar sesión y cambiar ajustes se hace en la ventana de Venus Launcher (modo Calidad), no desde acá.";

/// Resultado de una herramienta: el texto que ve el modelo y si fue un error.
pub struct ToolOutput {
    pub text: String,
    pub is_error: bool,
}

impl ToolOutput {
    fn ok(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: false }
    }
    fn error(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: true }
    }
    fn json(value: &Value) -> Self {
        Self::ok(serde_json::to_string_pretty(value).unwrap_or_default())
    }
}

/// Lo que el protocolo necesita de quien implementa las herramientas (el núcleo de verdad, o uno falso en las pruebas).
pub trait Tools {
    /// Definiciones para `tools/list`.
    fn definitions(&self) -> Vec<Value>;
    /// `None` si la herramienta no existe.
    fn call(&self, name: &str, args: &Map<String, Value>) -> Option<ToolOutput>;
}

// ---------- Protocolo ----------

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
    let version = PROTOCOLS.iter().find(|v| **v == asked).copied().unwrap_or(PROTOCOLS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "venus-launcher", "title": "Venus Launcher", "version": venus_core::VERSION },
        "instructions": INSTRUCTIONS,
    })
}

fn call_tool(tools: &dyn Tools, params: &Value) -> Result<Value, (i64, String)> {
    let name = params.get("name").and_then(Value::as_str).ok_or((INVALID_PARAMS, "Falta el nombre de la herramienta".to_string()))?;
    let empty = Map::new();
    let args = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(map)) => map,
        Some(_) => return Err((INVALID_PARAMS, "Los argumentos tienen que ser un objeto".to_string())),
    };
    let out = tools.call(name, args).ok_or((INVALID_PARAMS, format!("Herramienta desconocida: {name}")))?;
    Ok(json!({ "content": [{ "type": "text", "text": out.text }], "isError": out.is_error }))
}

/// Atiende un mensaje. Devuelve la respuesta, o `None` si era un aviso (los avisos no se responden).
pub fn handle_message(tools: &dyn Tools, line: &str) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(_) => return Some(rpc_error(Value::Null, PARSE_ERROR, "El mensaje no es JSON válido")),
    };
    let Some(object) = message.as_object() else {
        // Los lotes (un arreglo de mensajes) no forman parte del protocolo actual.
        return Some(rpc_error(Value::Null, INVALID_REQUEST, "Se esperaba un solo mensaje JSON-RPC"));
    };
    let id = object.get("id").cloned();
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        // Una respuesta a algo que este servidor nunca pide, o un mensaje sin método: con id se rechaza.
        return id.filter(|_| !object.contains_key("result") && !object.contains_key("error")).map(|id| rpc_error(id, INVALID_REQUEST, "Falta el método"));
    };
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    let id = id?; // sin id es un aviso (notifications/initialized, notifications/cancelled...)
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools.definitions() })),
        "tools/call" => call_tool(tools, &params),
        other => Err((METHOD_NOT_FOUND, format!("Método desconocido: {other}"))),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => rpc_error(id, code, &message),
    })
}

/// Lee mensajes hasta que el cliente cierra la entrada. Si no se puede escribir la respuesta (el cliente se fue),
/// termina sin error.
pub fn serve(tools: &dyn Tools, input: impl BufRead, mut output: impl Write) {
    for line in input.lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(response) = handle_message(tools, line) {
            if writeln!(output, "{response}").and_then(|()| output.flush()).is_err() {
                break;
            }
        }
    }
}

// ---------- Textos de archivos ----------

/// Tacha lo que en un registro de Minecraft puede ser un token de sesión: "token:<token>:<uuid>" (lo escriben las
/// versiones 1.7 a 1.8.9), el valor que sigue a `--accessToken` y cualquier JWT.
pub fn redact(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut hide_next = false;
    for (index, word) in line.split(' ').enumerate() {
        if index > 0 {
            out.push(' ');
        }
        if hide_next {
            hide_next = false;
            out.push_str("<oculto>");
            continue;
        }
        if let Some(at) = word.find("token:") {
            out.push_str(&word[..at]);
            out.push_str("token:<oculto>");
            // Lo que cierra la frase después del token ("... token:abc:def)") se conserva.
            let tail: String = word.chars().rev().take_while(|c| matches!(c, ')' | ']' | '"' | '\'' | ',' | '.')).collect();
            out.extend(tail.chars().rev());
        } else if word.eq_ignore_ascii_case("--accessToken") || word.eq_ignore_ascii_case("accessToken:") {
            out.push_str(word);
            hide_next = true;
        } else if let Some(at) = word.to_ascii_lowercase().find("accesstoken=") {
            out.push_str(&word[..at + "accesstoken=".len()]);
            out.push_str("<oculto>");
        } else if word.len() > 40 && word.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).starts_with("eyJ") && word.matches('.').count() >= 2 {
            out.push_str("<oculto>");
        } else {
            out.push_str(word);
        }
    }
    out
}

/// Las últimas `lines` líneas de un texto, tachadas y con tope de tamaño (se conserva el final, que es lo reciente).
pub fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(lines.max(1));
    let mut kept: Vec<String> = all[start..].iter().map(|line| redact(line)).collect();
    let mut size: usize = kept.iter().map(|line| line.len() + 1).sum();
    while size > MAX_TEXT_BYTES && kept.len() > 1 {
        size -= kept.remove(0).len() + 1;
    }
    kept.join("\n")
}

/// El comienzo de un texto (los reportes de error traen la causa arriba), tachado y con tope de tamaño.
pub fn head(text: &str, lines: usize) -> String {
    let mut out = String::new();
    for line in text.lines().take(lines.max(1)) {
        let line = redact(line);
        if out.len() + line.len() + 1 > MAX_TEXT_BYTES {
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Lee un archivo de texto aunque no sea UTF-8 válido (los registros a veces mezclan codificaciones).
fn read_lossy(path: &Path) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

/// Mods de una instancia: nombre de archivo, tamaño y si está desactivado. Solo mira la carpeta `mods`.
pub fn list_mods(instance_dir: &Path) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(instance_dir.join("mods")) else {
        return Vec::new();
    };
    let mut mods: Vec<(String, u64, bool)> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            let disabled = lower.ends_with(".jar.disabled");
            (meta.is_file() && (lower.ends_with(".jar") || disabled)).then_some((name, meta.len(), disabled))
        })
        .collect();
    mods.sort_by_key(|m| m.0.to_ascii_lowercase());
    mods.truncate(MAX_MODS);
    mods.into_iter().map(|(file, size, disabled)| json!({ "file": file, "size": size, "disabled": disabled })).collect()
}

/// El reporte de error más nuevo de `crash-reports`, si hay alguno.
pub fn latest_crash(instance_dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(instance_dir.join("crash-reports")).ok()?;
    entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let is_report = meta.is_file() && entry.file_name().to_string_lossy().to_ascii_lowercase().ends_with(".txt");
            is_report.then(|| (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), entry.path()))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, path)| path)
}

// ---------- Herramientas sobre el núcleo ----------

fn tool(name: &str, title: &str, description: &str, properties: Value, required: &[&str], read_only: bool) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required, "additionalProperties": false },
        "annotations": { "title": title, "readOnlyHint": read_only, "destructiveHint": false, "idempotentHint": read_only, "openWorldHint": false },
    })
}

fn id_property() -> Value {
    json!({ "id": { "type": "string", "description": "Id de la instancia, tal como lo devuelve venus_list_instances" } })
}

/// Herramientas que trabajan sobre la carpeta de datos real.
pub struct EngineTools<'a> {
    engine: &'a Engine,
    /// Ejecutable de `venus` y opciones de carpeta de datos, para abrir el juego en un proceso aparte.
    play_command: Vec<String>,
}

impl<'a> EngineTools<'a> {
    pub fn new(engine: &'a Engine, play_command: Vec<String>) -> Self {
        Self { engine, play_command }
    }

    fn instance(&self, args: &Map<String, Value>) -> Result<Instance, ToolOutput> {
        let id = args.get("id").and_then(Value::as_str).map(str::trim).filter(|id| !id.is_empty()).ok_or_else(|| ToolOutput::error("Falta el id de la instancia."))?;
        // El id solo se usa para buscar entre las instancias que existen: nunca se arma una ruta con él.
        self.engine.instances().into_iter().find(|i| i.id == id).ok_or_else(|| ToolOutput::error(format!("No hay ninguna instancia con el id «{id}». Usá venus_list_instances para ver las que hay.")))
    }

    fn blocked(&self, instance: &Instance) -> Option<String> {
        match self.engine.playability(instance) {
            Playability::Ready => None,
            Playability::NeedsQuality(reason) => Some(reason.message()),
        }
    }

    fn list_instances(&self) -> ToolOutput {
        let list: Vec<Value> = self
            .engine
            .instances()
            .iter()
            .map(|i| {
                let reason = self.blocked(i);
                json!({
                    "id": i.id, "name": i.name, "loader": i.loader, "loaderVersion": i.loader_version, "mcVersion": i.mc_version,
                    "installed": i.installed, "favorite": i.favorite, "lastPlayed": i.last_played, "playtimeSeconds": i.playtime,
                    "launches": i.launches, "ready": reason.is_none(), "reason": reason,
                })
            })
            .collect();
        ToolOutput::json(&Value::Array(list))
    }

    fn account(&self) -> ToolOutput {
        let view = match self.engine.accounts() {
            Ok(view) => view,
            Err(err) => return ToolOutput::error(err.message),
        };
        let active = view.active_account().map(|a| {
            let kind = match a.kind {
                AccountKind::Msa => "microsoft",
                AccountKind::Offline => "offline",
            };
            json!({ "kind": kind, "name": a.name, "ready": a.state == AccountState::Ready })
        });
        ToolOutput::json(&json!({ "active": active, "count": view.accounts.len() }))
    }

    fn doctor(&self, only: Option<&str>) -> ToolOutput {
        let checks: Vec<Value> = self
            .engine
            .doctor(only)
            .iter()
            .map(|c| {
                let status = match c.status {
                    DoctorStatus::Ok => "ok",
                    DoctorStatus::Warning => "aviso",
                    DoctorStatus::Failed => "falla",
                };
                json!({ "name": c.name, "status": status, "detail": c.detail })
            })
            .collect();
        ToolOutput::json(&Value::Array(checks))
    }

    fn read_log(&self, instance: &Instance, args: &Map<String, Value>) -> ToolOutput {
        let lines = args.get("lines").and_then(Value::as_u64).map_or(DEFAULT_LOG_LINES, |n| (n as usize).clamp(1, MAX_LOG_LINES));
        match read_lossy(&instance.dir.join("logs").join("latest.log")) {
            Ok(text) if text.trim().is_empty() => ToolOutput::ok("El registro está vacío."),
            Ok(text) => ToolOutput::ok(tail(&text, lines)),
            Err(_) => ToolOutput::ok("Esta instancia todavía no tiene registro: no se jugó o se borró logs/latest.log."),
        }
    }

    fn crash(&self, instance: &Instance) -> ToolOutput {
        let Some(path) = latest_crash(&instance.dir) else {
            return ToolOutput::ok("Esta instancia no tiene reportes de error en crash-reports.");
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match read_lossy(&path) {
            Ok(text) => ToolOutput::ok(format!("Reporte: {name}\n\n{}", head(&text, 300))),
            Err(err) => ToolOutput::error(format!("No se pudo leer {name}: {}", err.kind())),
        }
    }

    /// Abre el juego en un proceso aparte (`venus play <id>`), para que la conversación no quede esperando toda la
    /// partida. Ese proceso respeta las mismas reglas que la línea de comandos (por ejemplo, no abre si el modo
    /// Calidad está usando la carpeta de datos).
    fn play(&self, instance: &Instance) -> ToolOutput {
        if let Some(reason) = self.blocked(instance) {
            return ToolOutput::error(format!("«{}» no se puede abrir desde acá: {reason} Abrí el modo Calidad para resolverlo.", instance.name));
        }
        if self.engine.running().contains(&instance.id) {
            return ToolOutput::error(format!("«{}» ya está abierta.", instance.name));
        }
        let Some((program, options)) = self.play_command.split_first() else {
            return ToolOutput::error("No se encontró el ejecutable de venus para abrir el juego.");
        };
        let mut command = Command::new(program);
        command.args(options).arg("play").arg(&instance.id).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        detach(&mut command);
        match command.spawn() {
            Ok(_) => ToolOutput::ok(format!("Se pidió abrir «{}». Si falta descargar algo, puede tardar un momento en aparecer la ventana del juego.", instance.name)),
            Err(err) => ToolOutput::error(format!("No se pudo abrir el juego: {}", err.kind())),
        }
    }
}

/// El juego tiene que seguir abierto aunque el cliente MCP cierre este servidor.
#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

#[cfg(not(any(unix, windows)))]
fn detach(_command: &mut Command) {}

impl Tools for EngineTools<'_> {
    fn definitions(&self) -> Vec<Value> {
        vec![
            tool("venus_list_instances", "Instancias de Venus", "Lista las instancias de Minecraft de Venus Launcher: id, nombre, versión, loader, tiempo jugado y si están listas para jugar.", json!({}), &[], true),
            tool("venus_account", "Cuenta activa", "Dice qué cuenta de Minecraft está activa (Microsoft o sin conexión) y si está lista para jugar. Nunca devuelve tokens ni identificadores.", json!({}), &[], true),
            tool("venus_doctor", "Revisión general", "Revisa la carpeta de datos, Java y los archivos de las instancias, y devuelve cada chequeo con su resultado.", json!({}), &[], true),
            tool("venus_check_instance", "Revisar una instancia", "Revisa una instancia: archivos que faltan, Java y si se puede abrir.", id_property(), &["id"], true),
            tool("venus_list_mods", "Mods de una instancia", "Lista los archivos de la carpeta mods de una instancia, con su tamaño y si están desactivados.", id_property(), &["id"], true),
            tool(
                "venus_read_log",
                "Registro del juego",
                "Devuelve las últimas líneas de logs/latest.log de una instancia, con los datos de sesión tachados.",
                json!({ "id": id_property()["id"], "lines": { "type": "integer", "minimum": 1, "maximum": MAX_LOG_LINES, "description": "Cantidad de líneas desde el final (150 si no se indica)" } }),
                &["id"],
                true,
            ),
            tool("venus_latest_crash", "Último reporte de error", "Devuelve el reporte de error más reciente de una instancia (crash-reports), con los datos de sesión tachados.", id_property(), &["id"], true),
            tool("venus_play", "Abrir el juego", "Abre Minecraft con una instancia. Solo funciona con instancias ya instaladas y con el modo Calidad cerrado. No espera a que termine la partida.", id_property(), &["id"], false),
        ]
    }

    fn call(&self, name: &str, args: &Map<String, Value>) -> Option<ToolOutput> {
        let with_instance = |run: &dyn Fn(&Instance) -> ToolOutput| match self.instance(args) {
            Ok(instance) => run(&instance),
            Err(output) => output,
        };
        Some(match name {
            "venus_list_instances" => self.list_instances(),
            "venus_account" => self.account(),
            "venus_doctor" => self.doctor(None),
            "venus_check_instance" => with_instance(&|i| self.doctor(Some(&i.id))),
            "venus_list_mods" => with_instance(&|i| ToolOutput::json(&Value::Array(list_mods(&i.dir)))),
            "venus_read_log" => with_instance(&|i| self.read_log(i, args)),
            "venus_latest_crash" => with_instance(&|i| self.crash(i)),
            "venus_play" => with_instance(&|i| self.play(i)),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Fake;
    impl Tools for Fake {
        fn definitions(&self) -> Vec<Value> {
            vec![tool("eco", "Eco", "Repite el texto", json!({ "texto": { "type": "string" } }), &["texto"], true)]
        }
        fn call(&self, name: &str, args: &Map<String, Value>) -> Option<ToolOutput> {
            match name {
                "eco" => Some(match args.get("texto").and_then(Value::as_str) {
                    Some(texto) => ToolOutput::ok(texto),
                    None => ToolOutput::error("Falta el texto"),
                }),
                _ => None,
            }
        }
    }

    fn ask(line: &str) -> Value {
        handle_message(&Fake, line).expect("tenía que responder")
    }

    #[test]
    fn initialize_keeps_a_known_version_and_offers_the_newest_otherwise() {
        let known = ask(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#);
        assert_eq!(known["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(known["result"]["serverInfo"]["name"], "venus-launcher");
        assert!(known["result"]["capabilities"]["tools"].is_object());
        let unknown = ask(r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2099-01-01"}}"#);
        assert_eq!(unknown["result"]["protocolVersion"], PROTOCOLS[0]);
        assert_eq!(unknown["id"], "a");
    }

    #[test]
    fn notifications_get_no_answer() {
        assert!(handle_message(&Fake, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(handle_message(&Fake, r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#).is_none());
        // Una respuesta del cliente a algo que nunca pedimos tampoco se contesta.
        assert!(handle_message(&Fake, r#"{"jsonrpc":"2.0","id":9,"result":{}}"#).is_none());
    }

    #[test]
    fn ping_and_tool_list() {
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)["result"], json!({}));
        let list = ask(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#);
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "eco");
        assert_eq!(tools[0]["inputSchema"]["type"], "object");
        assert_eq!(tools[0]["inputSchema"]["required"], json!(["texto"]));
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
    }

    #[test]
    fn tool_calls_return_text_and_flag_errors() {
        let ok = ask(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"eco","arguments":{"texto":"hola"}}}"#);
        assert_eq!(ok["result"]["content"][0], json!({ "type": "text", "text": "hola" }));
        assert_eq!(ok["result"]["isError"], false);
        // Un error de la herramienta es un resultado (el modelo lo lee), no un error del protocolo.
        let failed = ask(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"eco"}}"#);
        assert_eq!(failed["result"]["isError"], true);
        assert!(failed.get("error").is_none());
    }

    #[test]
    fn protocol_errors() {
        assert_eq!(ask("esto no es json")["error"]["code"], PARSE_ERROR);
        assert_eq!(ask("[]")["error"]["code"], INVALID_REQUEST);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":6,"method":"resources/list"}"#)["error"]["code"], METHOD_NOT_FOUND);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"otra"}}"#)["error"]["code"], INVALID_PARAMS);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"eco","arguments":[1]}}"#)["error"]["code"], INVALID_PARAMS);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":10}"#)["error"]["code"], INVALID_REQUEST);
    }

    #[test]
    fn serve_answers_line_by_line_and_skips_blank_lines() {
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n";
        let mut output = Vec::new();
        serve(&Fake, input.as_bytes(), &mut output);
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        // Cada respuesta va en una sola línea: es lo que pide el transporte.
        assert_eq!(serde_json::from_str::<Value>(lines[0]).unwrap()["id"], 1);
        assert_eq!(serde_json::from_str::<Value>(lines[1]).unwrap()["id"], 2);
    }

    #[test]
    fn redact_hides_session_tokens_and_keeps_the_rest() {
        assert_eq!(redact("[main/INFO]: (Session ID is token:abc123def:0123-4567)"), "[main/INFO]: (Session ID is token:<oculto>)");
        assert_eq!(redact("java --username Pepe --accessToken abcdef123 --version 1.8.9"), "java --username Pepe --accessToken <oculto> --version 1.8.9");
        assert_eq!(redact("launch accessToken=abc.def"), "launch accessToken=<oculto>");
        let jwt = format!("Authorization: Bearer eyJ{}.{}.{}", "a".repeat(20), "b".repeat(20), "c".repeat(20));
        assert_eq!(redact(&jwt), "Authorization: Bearer <oculto>");
        let plain = "[Render thread/INFO]: Loaded 1432 recipes  (con  dos espacios)";
        assert_eq!(redact(plain), plain);
    }

    #[test]
    fn tail_keeps_the_end_and_head_the_start() {
        let text = (1..=10).map(|n| format!("linea {n}")).collect::<Vec<_>>().join("\n");
        assert_eq!(tail(&text, 3), "linea 8\nlinea 9\nlinea 10");
        assert_eq!(tail(&text, 99).lines().count(), 10);
        assert_eq!(head(&text, 2), "linea 1\nlinea 2\n");
        // Con más texto que el tope se conserva lo más reciente.
        let long = (0..3000).map(|n| format!("{n} {}", "x".repeat(60))).collect::<Vec<_>>().join("\n");
        let kept = tail(&long, MAX_LOG_LINES * 10);
        assert!(kept.len() <= MAX_TEXT_BYTES);
        assert!(kept.ends_with(&format!("2999 {}", "x".repeat(60))));
    }

    static COUNTER: AtomicU32 = AtomicU32::new(0);
    fn temp_instance() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("venus-mcp-test-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mods_are_listed_sorted_and_only_jars() {
        let dir = temp_instance();
        fs::create_dir_all(dir.join("mods").join("carpeta.jar")).unwrap();
        fs::write(dir.join("mods").join("Sodium.jar"), b"12345").unwrap();
        fs::write(dir.join("mods").join("iris.jar.disabled"), b"1").unwrap();
        fs::write(dir.join("mods").join("notas.txt"), b"no es un mod").unwrap();
        let mods = list_mods(&dir);
        assert_eq!(mods, vec![json!({ "file": "iris.jar.disabled", "size": 1, "disabled": true }), json!({ "file": "Sodium.jar", "size": 5, "disabled": false })]);
        assert!(list_mods(&dir.join("no-existe")).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_newest_crash_report_wins() {
        let dir = temp_instance();
        assert!(latest_crash(&dir).is_none());
        let reports = dir.join("crash-reports");
        fs::create_dir_all(&reports).unwrap();
        fs::write(reports.join("crash-2026-01-01_10.00.00-client.txt"), b"viejo").unwrap();
        fs::write(reports.join("crash-2026-12-01_10.00.00-client.txt"), b"nuevo").unwrap();
        fs::write(reports.join("otro.log"), b"no cuenta").unwrap();
        // Los dos se escribieron recién: si la fecha de modificación empata, decide el nombre (que trae la fecha).
        let newest = latest_crash(&dir).unwrap();
        assert_eq!(newest.file_name().unwrap().to_string_lossy(), "crash-2026-12-01_10.00.00-client.txt");
        fs::remove_dir_all(dir).unwrap();
    }
}
