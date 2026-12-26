//! Lectura y escritura de los JSON que se comparten con el launcher de Electron.
//! Fuente: `readJson` / `writeJson` de src/main/core/util.js:27-117.
//!
//! Reglas:
//! - Se trabaja con `serde_json::Value` (con `preserve_order`): al reescribir se conservan el orden de las claves
//!   y todas las claves que este programa no conoce.
//! - La salida es idéntica a `JSON.stringify(data, null, 2)`: sangría de 2 espacios y sin salto de línea final.
//! - Escritura atómica: temporal `<archivo>.<pid>.<8 hex>.tmp` en la misma carpeta, `fsync`, `rename`.
//! - Un archivo que existe pero no se puede interpretar nunca se pisa: [`patch`] se niega a tocarlo; [`write`] y
//!   [`patch_or_reset`] lo apartan antes como `<archivo>.corrupt-<ms>`.
//! - Para modificar un archivo se usa [`patch`], que lo relee del disco justo antes de escribir.
//! - Se lee todo lo que `JSON.parse` lee: un sustituto UTF-16 suelto escrito como escape (`\ud83d` sin su pareja,
//!   lo que deja `texto.slice(0, 60)` al cortar un emoji) entra como U+FFFD en vez de dar el archivo por dañado.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::model::{now_ms, wipe, Error, ErrorCode, Result};

/// Intentos extra de lectura cuando otro programa tiene el archivo tomado (util.js:33-42).
const READ_RETRIES: u32 = 3;
const READ_RETRY_BASE_MS: u64 = 60;
/// Intentos extra del `rename` final (util.js:65-74).
const RENAME_RETRIES: u32 = 4;
const RENAME_RETRY_BASE_MS: u64 = 50;

/// Las escrituras de este proceso van de a una: `patch` es leer-modificar-escribir sin intercalarse con otro hilo.
static WRITE_LOCK: Mutex<()> = Mutex::new(());
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Errores que en Windows significan "otro programa lo tiene tomado un instante" (EBUSY, EPERM, EACCES).
fn is_lock_error(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::ResourceBusy)
}

fn retry<T>(retries: u32, base_ms: u64, mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut attempt = 0;
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(err) if attempt < retries && is_lock_error(&err) => {
                thread::sleep(Duration::from_millis(base_ms << attempt));
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

fn is_missing(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

fn corrupt(path: &Path, why: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::CorruptFile, format!("{} no se puede leer como JSON: {why}", path.display())).with_detail(path.to_string_lossy())
}

/// Texto crudo de un archivo, con reintentos. `Ok(None)` si no existe.
pub fn read_text(path: &Path) -> Result<Option<String>> {
    match retry(READ_RETRIES, READ_RETRY_BASE_MS, || fs::read(path)) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|e| corrupt(path, e)),
        Err(err) if is_missing(&err) => Ok(None),
        Err(err) => Err(Error::io(format!("leer {}", path.display()), &err)),
    }
}

/// Interpreta un texto JSON aceptando lo mismo que `JSON.parse`. serde_json rechaza un escape de sustituto UTF-16
/// suelto (`\ud83d` sin su pareja); Electron los escribe al cortar texto por unidades UTF-16 (`cleanName` de
/// instances.js:147-153, `group.slice(0, 40)`, los motivos de statsplus.js) y los vuelve a leer sin problema. Acá,
/// si la primera lectura falla, se reintenta con cada sustituto suelto cambiado por `\ufffd`.
pub fn parse_text(text: &str) -> std::result::Result<Value, serde_json::Error> {
    serde_json::from_str(text).or_else(|err| match replace_lone_surrogates(text) {
        Some(mut repaired) => {
            let parsed = serde_json::from_str(&repaired);
            // El texto puede ser el de accounts.json: la copia no se deja en memoria sin borrar.
            wipe(&mut repaired);
            parsed
        }
        None => Err(err),
    })
}

/// Unidad UTF-16 del escape `\uXXXX` que empieza en `at`, si lo hay.
fn escape_unit(bytes: &[u8], at: usize) -> Option<u16> {
    let escape = bytes.get(at..at + 6)?;
    if escape[0] != b'\\' || escape[1] != b'u' || !escape[2..].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u16::from_str_radix(std::str::from_utf8(&escape[2..]).ok()?, 16).ok()
}

/// Copia de `text` con cada escape de sustituto que no forma un par válido (`\uD800-\uDBFF` seguido de inmediato
/// por `\uDC00-\uDFFF`) reemplazado por `\ufffd`; `None` si no hay ninguno. Los escapes se consumen enteros, así
/// que en `\\ud83d` (una barra invertida escrita y después texto común) no se toca nada.
fn replace_lone_surrogates(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut repaired: Option<Vec<u8>> = None;
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'\\' {
            at += 1;
            continue;
        }
        match escape_unit(bytes, at) {
            // `\\`, `\"`, `\n`...: el carácter que sigue es parte del escape.
            None => at += 2,
            Some(high) if (0xD800..=0xDBFF).contains(&high) && escape_unit(bytes, at + 6).is_some_and(|low| (0xDC00..=0xDFFF).contains(&low)) => at += 12,
            Some(unit) if (0xD800..=0xDFFF).contains(&unit) => {
                repaired.get_or_insert_with(|| bytes.to_vec())[at + 2..at + 6].copy_from_slice(b"fffd");
                at += 6;
            }
            Some(_) => at += 6,
        }
    }
    // Solo se cambiaron dígitos ASCII por otros: sigue siendo UTF-8 válido.
    repaired.and_then(|bytes| String::from_utf8(bytes).ok())
}

/// Lee un JSON. `Ok(None)` si el archivo no existe; `Err(CorruptFile)` si existe pero no es JSON válido.
pub fn read_opt(path: &Path) -> Result<Option<Value>> {
    match read_text(path)? {
        Some(text) => parse_text(&text).map(Some).map_err(|e| corrupt(path, e)),
        None => Ok(None),
    }
}

/// Lee un JSON que tiene que existir: `Err(NotFound)` si falta.
pub fn read(path: &Path) -> Result<Value> {
    read_opt(path)?.ok_or_else(|| Error::new(ErrorCode::NotFound, format!("No existe {}", path.display())).with_detail(path.to_string_lossy()))
}

/// Escribe `value` de forma atómica. Si en el destino hay un archivo no vacío que no se puede interpretar,
/// primero lo aparta como `<archivo>.corrupt-<ms>` (util.js:79-87).
pub fn write(path: &Path, value: &Value) -> Result<()> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_aside_if_corrupt(path)?;
    write_atomic(path, value)
}

/// Leer-modificar-escribir: relee el archivo del disco, le pasa el valor a `edit` y, si `edit` devuelve `true`,
/// lo escribe de forma atómica. Devuelve el valor final.
///
/// - Si el archivo no existe, `edit` recibe `Value::Null`.
/// - Si el archivo existe pero no se puede interpretar, devuelve `Err(CorruptFile)` y no escribe nada.
/// - Si `edit` devuelve `Ok(false)` o un error, no se escribe nada.
pub fn patch(path: &Path, edit: impl FnOnce(&mut Value) -> Result<bool>) -> Result<Value> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut value = read_opt(path)?.unwrap_or(Value::Null);
    if edit(&mut value)? {
        write_atomic(path, &value)?;
    }
    Ok(value)
}

/// Como [`patch`], pero un archivo que no se puede interpretar no corta la operación: `edit` recibe `Value::Null`,
/// como si faltara, y antes de escribir ese archivo se aparta como `<archivo>.corrupt-<ms>` (salvo que esté vacío).
/// Todo dentro de la misma sección crítica y sin releer: lo que se aparta es lo que no se pudo interpretar, nunca
/// un archivo que otro programa dejó sano entre una lectura y la siguiente (igual que stats.js:180-187).
/// Si `edit` devuelve `Ok(false)` o un error no se escribe ni se aparta nada.
pub fn patch_or_reset(path: &Path, edit: impl FnOnce(&mut Value) -> Result<bool>) -> Result<Value> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (mut value, unreadable) = match read_opt(path) {
        Ok(value) => (value.unwrap_or(Value::Null), false),
        Err(err) if err.code == ErrorCode::CorruptFile => (Value::Null, true),
        Err(err) => return Err(err),
    };
    if edit(&mut value)? {
        if unreadable {
            set_aside(path)?;
        }
        write_atomic(path, &value)?;
    }
    Ok(value)
}

fn set_aside_if_corrupt(path: &Path) -> Result<()> {
    match read_opt(path) {
        Ok(_) => Ok(()),
        Err(err) if err.code == ErrorCode::CorruptFile => set_aside(path),
        Err(err) => Err(err),
    }
}

/// Renombra un archivo ilegible a `<archivo>.corrupt-<ms>`. Uno vacío (o lo que no es un archivo) se deja: no hay
/// nada que conservar y la escritura que sigue lo reemplaza.
fn set_aside(path: &Path) -> Result<()> {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
        return Ok(());
    }
    let aside = with_suffix(path, &format!(".corrupt-{}", now_ms()));
    retry(RENAME_RETRIES, RENAME_RETRY_BASE_MS, || fs::rename(path, &aside)).map_err(|e| Error::io(format!("apartar {}", path.display()), &e))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// 8 hexadecimales distintos en cada llamada (no hace falta que sean impredecibles: solo que no choquen).
fn temp_tag() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(0);
    let count = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mixed = (nanos ^ count.wrapping_mul(0x9E37_79B9)).wrapping_mul(0x85EB_CA6B) as u32;
    format!("{mixed:08x}")
}

fn write_atomic(path: &Path, value: &Value) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| Error::io(format!("crear {}", parent.display()), &e))?;
    }
    let tmp = with_suffix(path, &format!(".{}.{}.tmp", std::process::id(), temp_tag()));
    let result = (|| -> io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(stringify(value).as_bytes())?;
        // A disco antes de renombrar: con un corte de luz no queda un archivo vacío. Si falla se sigue (util.js:94).
        let _ = file.sync_all();
        drop(file);
        retry(RENAME_RETRIES, RENAME_RETRY_BASE_MS, || fs::rename(&tmp, path))
    })();
    result.map_err(|err| {
        let _ = fs::remove_file(&tmp);
        Error::io(format!("escribir {}", path.display()), &err)
    })
}

/// Verdadero si el nombre es un resto de una escritura (`*.tmp`) o un archivo apartado (`*.corrupt-<ms>`):
/// no son datos y hay que ignorarlos al recorrer `data/` o `instances/`.
pub fn is_leftover(file_name: &str) -> bool {
    file_name.ends_with(".tmp") || file_name.rsplit_once(".corrupt-").is_some_and(|(_, ms)| !ms.is_empty() && ms.bytes().all(|b| b.is_ascii_digit()))
}

/// Igual que `JSON.stringify(value, null, 2)`.
pub fn stringify(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0);
    out
}

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

fn write_value(out: &mut String, value: &Value, level: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number_to_js(n)),
        Value::String(s) => write_string(out, s),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Array(items) => {
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                push_indent(out, level + 1);
                write_value(out, item, level + 1);
            }
            out.push('\n');
            push_indent(out, level);
            out.push(']');
        }
        Value::Object(map) if map.is_empty() => out.push_str("{}"),
        Value::Object(map) => {
            out.push_str("{\n");
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                push_indent(out, level + 1);
                write_string(out, key);
                out.push_str(": ");
                write_value(out, item, level + 1);
            }
            out.push('\n');
            push_indent(out, level);
            out.push('}');
        }
    }
}

/// Escapes de `JSON.stringify`: comillas, barra invertida y caracteres de control; el resto va tal cual.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Un número como lo escribe JavaScript: los enteros sin decimales y los demás con la notación de
/// `Number.prototype.toString` (exponente con signo desde 1e21 y por debajo de 1e-6).
fn number_to_js(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    match n.as_f64() {
        Some(f) => float_to_js(f),
        None => n.to_string(),
    }
}

fn float_to_js(f: f64) -> String {
    if f == 0.0 {
        return "0".into();
    }
    // `{:e}` da los dígitos más cortos que vuelven a leerse como el mismo número: "1.2345e-7", "5e0".
    let sci = format!("{:e}", f.abs());
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let k = digits.len() as i32;
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let sign = if n - 1 < 0 { '-' } else { '+' };
        let exp = (n - 1).abs();
        if k == 1 {
            format!("{digits}e{sign}{exp}")
        } else {
            format!("{}.{}e{sign}{exp}", &digits[..1], &digits[1..])
        }
    };
    if f < 0.0 {
        format!("-{body}")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use serde_json::json;

    /// Salida real de `JSON.stringify(valor, null, 2)` en Node para este mismo documento.
    const NODE_OUTPUT: &str = "{\n  \"id\": \"fabric-26.2\",\n  \"name\": \"Señor \\\"Ñandú\\\" \\\\ ✓\",\n  \"preset\": null,\n  \"installed\": true,\n  \"memory\": {\n    \"override\": false,\n    \"min\": 1024,\n    \"max\": 4096\n  },\n  \"tags\": [],\n  \"modrinth\": {\n    \"projects\": {},\n    \"pack\": null\n  },\n  \"notes\": {\n    \"text\": \"línea 1\\nlínea 2\\ttab\\u0001\",\n    \"tasks\": [\n      {\n        \"id\": \"a\",\n        \"done\": false\n      },\n      1,\n      [\n        2\n      ]\n    ]\n  },\n  \"claveDesconocida\": {\n    \"z\": 1,\n    \"a\": 2\n  },\n  \"playtime\": 1234567890123\n}";

    #[test]
    fn stringify_matches_json_stringify() {
        let value: Value = serde_json::from_str(NODE_OUTPUT).unwrap();
        assert_eq!(stringify(&value), NODE_OUTPUT);
    }

    #[test]
    fn numbers_are_written_like_javascript() {
        let cases: [(f64, &str); 14] = [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-42.0, "-42"),
            (1.5, "1.5"),
            (0.1, "0.1"),
            (-0.000123, "-0.000123"),
            (0.000001, "0.000001"),
            (0.0000001, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (1e21, "1e+21"),
            (1.2345e25, "1.2345e+25"),
            (123456789012345680000.0, "123456789012345680000"),
            (4096.25, "4096.25"),
        ];
        for (input, expected) in cases {
            assert_eq!(float_to_js(input), expected, "{input:e}");
        }
        assert_eq!(stringify(&json!({"a": 1.0, "b": 9007199254740993u64, "c": -7})), "{\n  \"a\": 1,\n  \"b\": 9007199254740993,\n  \"c\": -7\n}");
        assert_eq!(stringify(&json!([])), "[]");
        assert_eq!(stringify(&json!("x")), "\"x\"");
    }

    #[test]
    fn write_then_read_keeps_order_and_unknown_keys() {
        let tmp = TempDir::new("jsonio-orden");
        let file = tmp.path().join("sub").join("venus-instance.json");
        let original = r#"{"zeta":1,"id":"x","alfa":{"b":true,"a":[3,2,1]},"look":{"desconocida":"sí"}}"#;
        let value: Value = serde_json::from_str(original).unwrap();
        write(&file, &value).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(!text.ends_with('\n'));
        assert_eq!(text, "{\n  \"zeta\": 1,\n  \"id\": \"x\",\n  \"alfa\": {\n    \"b\": true,\n    \"a\": [\n      3,\n      2,\n      1\n    ]\n  },\n  \"look\": {\n    \"desconocida\": \"sí\"\n  }\n}");
        assert_eq!(read(&file).unwrap(), value);
        let leftovers: Vec<_> = fs::read_dir(file.parent().unwrap()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| is_leftover(n)).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn patch_rereads_and_touches_only_what_it_changes() {
        let tmp = TempDir::new("jsonio-patch");
        let file = tmp.path().join("venus-instance.json");
        fs::write(&file, "{\n  \"id\": \"x\",\n  \"launches\": 2,\n  \"share\": {\n    \"code\": \"abc\"\n  },\n  \"playtime\": 10\n}").unwrap();
        let result = patch(&file, |v| {
            v["launches"] = json!(v["launches"].as_i64().unwrap_or(0) + 1);
            v["lastPlayed"] = json!(99);
            Ok(true)
        })
        .unwrap();
        assert_eq!(result["launches"], 3);
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\n  \"id\": \"x\",\n  \"launches\": 3,\n  \"share\": {\n    \"code\": \"abc\"\n  },\n  \"playtime\": 10,\n  \"lastPlayed\": 99\n}");

        let before = fs::read_to_string(&file).unwrap();
        patch(&file, |v| {
            v["launches"] = json!(100);
            Ok(false)
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), before, "sin cambios no se escribe");
        let err = patch(&file, |_| Err(Error::new(ErrorCode::InvalidData, "no"))).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidData);
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
    }

    #[test]
    fn patch_on_missing_file_starts_from_null() {
        let tmp = TempDir::new("jsonio-nuevo");
        let file = tmp.path().join("data").join("stats.json");
        patch(&file, |v| {
            assert!(v.is_null());
            *v = json!({"version": 2, "sessions": []});
            Ok(true)
        })
        .unwrap();
        assert_eq!(read(&file).unwrap()["version"], 2);
    }

    #[test]
    fn missing_and_corrupt_are_different() {
        let tmp = TempDir::new("jsonio-lectura");
        let missing = tmp.path().join("no-existe.json");
        assert_eq!(read_opt(&missing).unwrap(), None);
        assert_eq!(read(&missing).unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(read_opt(&tmp.path().join("no-existe").join("x.json")).unwrap(), None);

        let broken = tmp.path().join("roto.json");
        fs::write(&broken, "{ \"a\": ").unwrap();
        assert_eq!(read_opt(&broken).unwrap_err().code, ErrorCode::CorruptFile);
        let empty = tmp.path().join("vacio.json");
        fs::write(&empty, "").unwrap();
        assert_eq!(read_opt(&empty).unwrap_err().code, ErrorCode::CorruptFile);
    }

    /// Con la forma en que `JSON.stringify` de Node escribe un nombre de 59 letras + emoji pasado por
    /// `slice(0, 60)` (`"name"`), más un sustituto bajo suelto, un par válido escrito con escapes, una barra
    /// invertida escrita y un sustituto alto seguido de un emoji sin escapar.
    const NODE_LONE_SURROGATES: &str = "{\n  \"name\": \"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\\ud83d\",\n  \"lone\": \"\\udc00 a\",\n  \"pair\": \"\\ud83d\\ude00\",\n  \"esc\": \"\\\\ud83d\",\n  \"mix\": \"\\ud83d😀\"\n}";

    #[test]
    fn lone_surrogate_escapes_are_read_like_json_parse_does() {
        assert!(serde_json::from_str::<Value>(NODE_LONE_SURROGATES).is_err(), "serde_json solo no lo acepta");
        let value = parse_text(NODE_LONE_SURROGATES).unwrap();
        assert_eq!(value["name"], format!("{}\u{fffd}", "x".repeat(59)));
        assert_eq!(value["lone"], "\u{fffd} a");
        assert_eq!(value["pair"], "😀", "un par válido no se toca");
        assert_eq!(value["esc"], "\\ud83d", "una barra invertida escrita no es un escape");
        assert_eq!(value["mix"], "\u{fffd}😀");

        // Solo se reintenta lo que falló por eso: un JSON roto sigue roto y uno sano no se copia.
        assert_eq!(replace_lone_surrogates(r#"{"a": "\ud83d\ude00 \u00e9 \\ud83d"}"#), None);
        assert_eq!(replace_lone_surrogates(r#"["\ud83d\ud83d\ude00\ude00"]"#).as_deref(), Some(r#"["\ufffd\ud83d\ude00\ufffd"]"#));
        assert_eq!(replace_lone_surrogates(r#"["\uD83D", "\uDFFF", "\ud83"]"#).as_deref(), Some(r#"["\ufffd", "\ufffd", "\ud83"]"#));
        assert!(parse_text(r#"{"name": "\ud83d", "#).is_err());
        assert!(parse_text(r#"{"name": "\ud83"}"#).is_err());
    }

    /// Lo que pasaba antes: stats.json con ese nombre se apartaba como dañado y se perdía el historial, y la
    /// instancia desaparecía de la lista.
    #[test]
    fn files_with_a_lone_surrogate_are_not_corrupt() {
        let tmp = TempDir::new("jsonio-sustituto");
        let file = tmp.path().join("stats.json");
        fs::write(&file, "{\n  \"version\": 2,\n  \"sessions\": [\n    {\n      \"name\": \"Mi pack \\ud83d\",\n      \"ms\": 5\n    }\n  ]\n}").unwrap();
        assert_eq!(read(&file).unwrap()["sessions"][0]["name"], "Mi pack \u{fffd}");
        patch(&file, |value| {
            value["sessions"].as_array_mut().unwrap().push(json!({"name": "otra", "ms": 7}));
            Ok(true)
        })
        .unwrap();
        write(&file, &read(&file).unwrap()).unwrap();
        let names: Vec<_> = fs::read_dir(tmp.path()).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["stats.json"], "nada se aparta como .corrupt-<ms>");
        assert_eq!(read(&file).unwrap()["sessions"].as_array().unwrap().len(), 2, "el historial sigue entero");
    }

    #[test]
    fn a_file_that_failed_to_parse_is_never_overwritten() {
        let tmp = TempDir::new("jsonio-corrupto");
        let file = tmp.path().join("stats.json");
        let garbage = "{ \"sessions\": [ 1, 2";
        fs::write(&file, garbage).unwrap();

        let err = patch(&file, |v| {
            *v = json!({});
            Ok(true)
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::CorruptFile);
        assert_eq!(fs::read_to_string(&file).unwrap(), garbage, "patch no toca un archivo ilegible");

        write(&file, &json!({"version": 2})).unwrap();
        assert_eq!(read(&file).unwrap()["version"], 2);
        let aside: Vec<_> = fs::read_dir(tmp.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("stats.json.corrupt-")).collect();
        assert_eq!(aside.len(), 1, "el original queda apartado");
        assert_eq!(fs::read_to_string(tmp.path().join(&aside[0])).unwrap(), garbage);
        assert!(is_leftover(&aside[0]));
    }

    #[test]
    fn patch_or_reset_sets_the_unreadable_file_aside_in_one_step() {
        let tmp = TempDir::new("jsonio-reinicio");
        let file = tmp.path().join("stats.json");
        let aside = |dir: &Path| -> Vec<String> { fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".corrupt-")).collect() };

        // Archivo ausente y archivo sano: igual que `patch`.
        patch_or_reset(&file, |value| {
            assert!(value.is_null());
            *value = json!({"n": 1});
            Ok(true)
        })
        .unwrap();
        let result = patch_or_reset(&file, |value| {
            value["n"] = json!(value["n"].as_i64().unwrap() + 1);
            Ok(true)
        })
        .unwrap();
        assert_eq!(result["n"], 2);
        assert!(aside(tmp.path()).is_empty(), "un archivo sano nunca se aparta");

        // Archivo ilegible: `edit` arranca de cero y el original queda al lado.
        let garbage = "{ \"n\": 2, ";
        fs::write(&file, garbage).unwrap();
        patch_or_reset(&file, |_| Ok(false)).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), garbage, "sin nada que escribir no se toca");
        assert_eq!(patch_or_reset(&file, |_| Err(Error::new(ErrorCode::InvalidData, "no"))).unwrap_err().code, ErrorCode::InvalidData);
        assert!(aside(tmp.path()).is_empty());
        patch_or_reset(&file, |value| {
            assert!(value.is_null());
            *value = json!({"n": 0});
            Ok(true)
        })
        .unwrap();
        assert_eq!(read(&file).unwrap()["n"], 0);
        let kept = aside(tmp.path());
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read_to_string(tmp.path().join(&kept[0])).unwrap(), garbage);

        // Vacío: se reemplaza sin dejar copia.
        let empty = tmp.path().join("vacio.json");
        fs::write(&empty, "").unwrap();
        patch_or_reset(&empty, |value| {
            *value = json!([]);
            Ok(true)
        })
        .unwrap();
        assert_eq!(aside(tmp.path()).len(), 1);
    }

    #[test]
    fn empty_file_is_replaced_without_keeping_a_copy() {
        let tmp = TempDir::new("jsonio-vacio");
        let file = tmp.path().join("perf.json");
        fs::write(&file, "").unwrap();
        write(&file, &json!({"a": 1})).unwrap();
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn leftover_names() {
        assert!(is_leftover("settings.json.1234.a1b2c3d4.tmp"));
        assert!(is_leftover("stats.json.corrupt-1766700000000"));
        assert!(!is_leftover("settings.json"));
        assert!(!is_leftover("mi.corrupt-nombre.json"));
        assert!(!is_leftover("x.corrupt-"));
    }

    #[test]
    fn concurrent_patches_do_not_lose_updates() {
        let tmp = TempDir::new("jsonio-hilos");
        let file = tmp.path().join("contador.json");
        write(&file, &json!({"n": 0})).unwrap();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let file = file.clone();
                thread::spawn(move || {
                    for _ in 0..10 {
                        patch(&file, |v| {
                            v["n"] = json!(v["n"].as_i64().unwrap() + 1);
                            Ok(true)
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(read(&file).unwrap()["n"], 80);
    }
}
