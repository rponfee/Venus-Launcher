//! Ajustes globales: vista de solo lectura de `data/settings.json`.
//! Fuente: src/main/core/settings.js (defaults: 21-60; deepMerge: 62-72), src/main/core/http.js:44-56
//! (`normalizeConfig`) y docs/contrato/datos-raiz.md §3-4.
//!
//! El modo Rendimiento NUNCA escribe settings.json: Electron lo guarda en memoria y lo reescribe entero, así que
//! cualquier cambio externo se perdería. Tampoco guarda `selectedInstance`.

use serde_json::{Map, Value};

use crate::jsonio;
use crate::model::{AfterLaunch, DownloadSettings, DownloadWindow, LaunchSettings, MemoryMb, MemoryMode, Priority, Result, WindowSettings};
use crate::paths::Paths;
use crate::rules::is_js_whitespace;

/// Nombre del archivo dentro de `data/`.
pub const FILE: &str = "settings.json";

/// Tope de `downloads.maxKBps` (http.js:28).
const MAX_KBPS: f64 = 1024.0 * 1024.0;
/// Tope de `downloads.concurrency` (http.js:29).
const MAX_CONCURRENCY: f64 = 64.0;
/// Franja por defecto de las descargas programadas, 02:00 a 08:00 (downloadschedule/window.js:7).
const SCHEDULE_FROM: u16 = 2 * 60;
const SCHEDULE_TO: u16 = 8 * 60;

/// Memoria por defecto según la RAM total (`recommendedMemory`, settings.js:10-16).
/// `total_mb` es `os.totalmem() / 1048576` (se compara su parte entera).
pub fn recommended_memory(total_mb: f64) -> MemoryMb {
    let total = total_mb.floor();
    if total >= 15000.0 {
        MemoryMb { min: 1024, max: 6144 }
    } else if total >= 7500.0 {
        MemoryMb { min: 1024, max: 4096 }
    } else if total >= 5500.0 {
        MemoryMb { min: 1024, max: 3072 }
    } else {
        MemoryMb { min: 512, max: 2048 }
    }
}

/// Aplica los valores por defecto sobre lo guardado, como `deepMerge(defaults(), guardado)`:
/// - `saved` ausente, nulo o que no es un objeto → todos los valores por defecto;
/// - `memory`, `window` y `downloads` se mezclan campo a campo si lo guardado es un objeto; si es otra cosa
///   (nulo, texto, lista) lo reemplaza entero y sus campos quedan "sin dato" (0 / `false`);
/// - números de memoria y ventana: [`whole_positive`], la misma regla que `wholeNumber` de launch.js (un número o
///   un texto numérico mayor que 0, sin su parte decimal); cualquier otro valor → 0 ("sin dato"; launch.js usa
///   `|| 1024`, `|| 4096`, `|| 854`);
/// - `window.fullscreen`: verdadero con cualquier valor que JavaScript considere verdadero (launch.js:211);
/// - `memoryMode`: solo `"manual"` es manual; `jvmPreset` y `jvmArgs` que no son texto → `"auto"` y `""`;
/// - `priority` y `afterLaunch`: con `Priority::from_name` / `AfterLaunch::from_name`; sin la clave valen
///   `normal` y `minimize`, y con un valor que no es texto `normal` y `keep` (Electron no hace nada con él);
/// - `language` y `selectedInstance`: texto no vacío, si no `None`;
/// - `downloads` normalizado como http.js:44-56 (`maxKBps` y `concurrency` redondeados, > 0 y con tope, si no 0;
///   `offline === true`; `schedule` como downloadschedule/window.js: `Some` solo con `enabled === true`).
///
/// Valores por defecto: memory = `recommended_memory(total_mb)`, memoryMode auto, jvmPreset "auto", jvmArgs "",
/// priority normal, window 0×0 sin pantalla completa, afterLaunch minimize, language y selectedInstance `None`,
/// downloads 0/0/false y sin franja horaria.
pub fn from_value(saved: Option<&Value>, total_mb: f64) -> Result<LaunchSettings> {
    let empty = Map::new();
    let saved = saved.and_then(Value::as_object).unwrap_or(&empty);
    Ok(LaunchSettings {
        language: non_empty_text(saved.get("language")),
        memory: memory(saved.get("memory"), recommended_memory(total_mb)),
        memory_mode: match saved.get("memoryMode").and_then(Value::as_str) {
            Some("manual") => MemoryMode::Manual,
            _ => MemoryMode::Auto,
        },
        jvm_preset: match saved.get("jvmPreset") {
            Some(Value::String(preset)) => preset.clone(),
            _ => "auto".to_string(),
        },
        jvm_args: saved.get("jvmArgs").and_then(Value::as_str).unwrap_or_default().to_string(),
        priority: saved.get("priority").and_then(Value::as_str).map_or(Priority::Normal, Priority::from_name),
        window: window(saved.get("window")),
        after_launch: match saved.get("afterLaunch") {
            None => AfterLaunch::Minimize,
            Some(Value::String(name)) => AfterLaunch::from_name(name),
            Some(_) => AfterLaunch::Keep,
        },
        selected_instance: non_empty_text(saved.get("selectedInstance")),
        downloads: downloads(saved.get("downloads")),
    })
}

/// Lee `data/settings.json`. Si el archivo falta o no se puede leer o interpretar se devuelven los valores por
/// defecto (Electron hace lo mismo: `readJson(FILE(), {})`); nunca se escribe ni se aparta nada.
pub fn load(paths: &Paths, total_mb: f64) -> Result<LaunchSettings> {
    let saved = jsonio::read_opt(&paths.data(FILE)).unwrap_or(None);
    from_value(saved.as_ref(), total_mb)
}

/// `settings.memory` después de `deepMerge`: sin la clave vale la recomendada; un objeto pisa solo los campos
/// que trae; cualquier otra cosa la reemplaza y game.js:198 ya no encuentra `min` ni `max`.
fn memory(saved: Option<&Value>, recommended: MemoryMb) -> MemoryMb {
    match saved {
        None => recommended,
        Some(Value::Object(patch)) => MemoryMb {
            min: patch.get("min").map_or(recommended.min, whole_positive),
            max: patch.get("max").map_or(recommended.max, whole_positive),
        },
        Some(_) => MemoryMb::default(),
    }
}

/// `settings.window`: los valores por defecto son 0/0/`false`, así que un campo ausente y uno sin dato dan lo mismo.
fn window(saved: Option<&Value>) -> WindowSettings {
    let patch = saved.and_then(Value::as_object);
    let field = |key: &str| patch.and_then(|p| p.get(key));
    WindowSettings {
        width: field("width").map_or(0, whole_positive),
        height: field("height").map_or(0, whole_positive),
        fullscreen: field("fullscreen").is_some_and(truthy),
    }
}

/// `normalizeConfig(settings.downloads)` de http.js:44-56 sobre la configuración inicial 0/0/`false`.
fn downloads(saved: Option<&Value>) -> DownloadSettings {
    let patch = saved.and_then(Value::as_object);
    let limit = |key: &str, cap: f64| {
        let rounded = patch.and_then(|p| p.get(key)).map_or(0.0, |value| round_half_up(to_number(value)));
        if rounded.is_finite() && rounded > 0.0 {
            rounded.min(cap) as u32
        } else {
            0
        }
    };
    DownloadSettings {
        max_kbps: limit("maxKBps", MAX_KBPS),
        concurrency: limit("concurrency", MAX_CONCURRENCY),
        offline: patch.and_then(|p| p.get("offline")) == Some(&Value::Bool(true)),
        schedule: schedule(patch.and_then(|p| p.get("schedule"))),
    }
}

/// `normalize(settings.downloads.schedule)` de downloadschedule/window.js:26-36: activada solo con
/// `enabled === true`; `from` y `to` como `HH:MM` (por defecto 02:00 y 08:00). `None` si no está activada.
fn schedule(saved: Option<&Value>) -> Option<DownloadWindow> {
    let saved = saved.and_then(Value::as_object)?;
    if saved.get("enabled") != Some(&Value::Bool(true)) {
        return None;
    }
    let clock = |key: &str, fallback: u16| saved.get(key).and_then(Value::as_str).and_then(parse_clock).unwrap_or(fallback);
    Some(DownloadWindow { from: clock("from", SCHEDULE_FROM), to: clock("to", SCHEDULE_TO) })
}

/// `parseClock` de window.js:11-17: `/^\s*(\d{1,2}):(\d{2})\s*$/` con hora hasta 23 y minutos hasta 59, en minutos
/// desde la medianoche.
fn parse_clock(text: &str) -> Option<u16> {
    let (hours, minutes) = text.trim_matches(is_js_whitespace).split_once(':')?;
    let digits = |part: &str, sizes: std::ops::RangeInclusive<usize>| (sizes.contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse::<u16>().ok()).flatten();
    let (hours, minutes) = (digits(hours, 1..=2)?, digits(minutes, 2..=2)?);
    (hours <= 23 && minutes <= 59).then_some(hours * 60 + minutes)
}

/// Texto no vacío; `null`, `""` y lo que no es texto dan `None` (Electron los trata igual: `s.language || 'es'`,
/// y un `selectedInstance` que no coincide con ninguna instancia).
fn non_empty_text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_string)
}

/// Megabytes o píxeles, con la regla de `wholeNumber` de launch.js (la misma en los dos modos): un número, o un
/// texto numérico, mayor que 0; se le quita la parte decimal (ni Java ni Minecraft aceptan `-Xmx4096.5M` o
/// `--width 1280.5`) y no pasa de `u32::MAX`. Todo lo demás es 0 ("sin dato").
pub(crate) fn whole_positive(value: &Value) -> u32 {
    let number = match value {
        Value::Number(_) | Value::String(_) => to_number(value).trunc(),
        _ => f64::NAN,
    };
    if number.is_finite() && number > 0.0 {
        number.min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// Verdadero o falso como en un `if` de JavaScript.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `Number(valor)` de JavaScript para lo que puede venir en un JSON; lo que no es un número da NaN.
fn to_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => {
            let text = text.trim_matches(is_js_whitespace);
            let radix = |digits: &str, radix: u32| u64::from_str_radix(digits, radix).map_or(f64::NAN, |number| number as f64);
            let prefixed = |lower: &str, upper: &str| text.strip_prefix(lower).or_else(|| text.strip_prefix(upper)).filter(|digits| !digits.starts_with(['+', '-']));
            if text.is_empty() {
                0.0
            } else if let Some(digits) = prefixed("0x", "0X") {
                radix(digits, 16)
            } else if let Some(digits) = prefixed("0o", "0O") {
                radix(digits, 8)
            } else if let Some(digits) = prefixed("0b", "0B") {
                radix(digits, 2)
            } else if text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E')) {
                // Solo decimales: sin este filtro `parse` aceptaría también "inf" y "nan".
                text.parse().unwrap_or(f64::NAN)
            } else {
                f64::NAN
            }
        }
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

/// `Math.round`: las mitades van hacia arriba (2.5 → 3, -2.5 → -2).
fn round_half_up(number: f64) -> f64 {
    let floor = number.floor();
    if number - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::testutil::TempDir;

    /// RAM total de la máquina de prueba: cae en el tramo 1024/4096.
    const TOTAL_MB: f64 = 8000.0;

    fn parse(saved: Value) -> LaunchSettings {
        from_value(Some(&saved), TOTAL_MB).unwrap()
    }

    fn defaults() -> LaunchSettings {
        LaunchSettings {
            language: None,
            memory: MemoryMb { min: 1024, max: 4096 },
            memory_mode: MemoryMode::Auto,
            jvm_preset: "auto".to_string(),
            jvm_args: String::new(),
            priority: Priority::Normal,
            window: WindowSettings { width: 0, height: 0, fullscreen: false },
            after_launch: AfterLaunch::Minimize,
            selected_instance: None,
            downloads: DownloadSettings { max_kbps: 0, concurrency: 0, offline: false, schedule: None },
        }
    }

    fn write_settings(root: &TempDir, text: &str) -> Paths {
        let paths = Paths::new(root.path());
        fs::create_dir_all(root.path().join("data")).unwrap();
        fs::write(paths.data(FILE), text).unwrap();
        paths
    }

    #[test]
    fn recommended_memory_tiers() {
        assert_eq!(recommended_memory(31954.5), MemoryMb { min: 1024, max: 6144 });
        assert_eq!(recommended_memory(15000.0), MemoryMb { min: 1024, max: 6144 });
        assert_eq!(recommended_memory(14999.9), MemoryMb { min: 1024, max: 4096 });
        assert_eq!(recommended_memory(7500.0), MemoryMb { min: 1024, max: 4096 });
        assert_eq!(recommended_memory(5500.0), MemoryMb { min: 1024, max: 3072 });
        assert_eq!(recommended_memory(3900.0), MemoryMb { min: 512, max: 2048 });
    }

    #[test]
    fn nothing_saved_gives_defaults() {
        assert_eq!(from_value(None, TOTAL_MB).unwrap(), defaults());
        for saved in [json!(null), json!({}), json!([{ "jvmArgs": "-Xss2M" }]), json!("manual"), json!(7), json!(true)] {
            assert_eq!(parse(saved), defaults());
        }
    }

    #[test]
    fn default_memory_follows_total_ram() {
        assert_eq!(from_value(None, 32000.0).unwrap().memory, MemoryMb { min: 1024, max: 6144 });
        assert_eq!(from_value(None, 4000.0).unwrap().memory, MemoryMb { min: 512, max: 2048 });
    }

    #[test]
    fn saved_values_replace_defaults() {
        let settings = parse(json!({
            "language": "en",
            "memory": { "min": 2048, "max": 8192 },
            "memoryMode": "manual",
            "jvmPreset": "zgc",
            "jvmArgs": "-Dfoo=\"a b\" -Xss2M",
            "priority": "high",
            "window": { "width": 1280, "height": 720, "fullscreen": true },
            "afterLaunch": "hide",
            "selectedInstance": "mi-instancia",
            "downloads": { "maxKBps": 500, "concurrency": 8, "offline": true }
        }));
        assert_eq!(
            settings,
            LaunchSettings {
                language: Some("en".to_string()),
                memory: MemoryMb { min: 2048, max: 8192 },
                memory_mode: MemoryMode::Manual,
                jvm_preset: "zgc".to_string(),
                jvm_args: "-Dfoo=\"a b\" -Xss2M".to_string(),
                priority: Priority::High,
                window: WindowSettings { width: 1280, height: 720, fullscreen: true },
                after_launch: AfterLaunch::Hide,
                selected_instance: Some("mi-instancia".to_string()),
                downloads: DownloadSettings { max_kbps: 500, concurrency: 8, offline: true, schedule: None },
            }
        );
    }

    #[test]
    fn keys_of_other_modules_are_ignored() {
        let settings = parse(json!({
            "onboarded": true,
            "openConsoleOnLaunch": true,
            "ai": { "enabled": false },
            "voice": { "inputDevice": "default", "pushToTalk": true },
            "privacy": { "decided": true, "wiki": false },
            "appearance": { "accent": "violet" },
            "perf": { "manualMax": 6144 },
            "rewards": { "claimed": { "a": ["b"] } }
        }));
        assert_eq!(settings, defaults());
    }

    #[test]
    fn memory_merges_field_by_field() {
        assert_eq!(parse(json!({ "memory": { "max": 8192 } })).memory, MemoryMb { min: 1024, max: 8192 });
        assert_eq!(parse(json!({ "memory": { "min": 512 } })).memory, MemoryMb { min: 512, max: 4096 });
        assert_eq!(parse(json!({ "memory": {} })).memory, MemoryMb { min: 1024, max: 4096 });
        // Un campo guardado como nulo pisa el valor por defecto y queda sin dato.
        assert_eq!(parse(json!({ "memory": { "min": null } })).memory, MemoryMb { min: 0, max: 4096 });
    }

    #[test]
    fn memory_replaced_by_a_non_object_has_no_data() {
        for memory in [json!(null), json!(4096), json!("4096"), json!([1024, 4096]), json!(false)] {
            assert_eq!(parse(json!({ "memory": memory })).memory, MemoryMb { min: 0, max: 0 });
        }
    }

    #[test]
    fn memory_and_window_numbers_follow_whole_number_of_launch_js() {
        for bad in [json!(-2048), json!(0), json!(0.9), json!("mucho"), json!({ "mb": 2048 }), json!([2048]), json!(false), json!(true), json!(null), json!(""), json!("-5"), json!("Infinity")] {
            let settings = parse(json!({ "memory": { "min": bad, "max": bad }, "window": { "width": bad, "height": bad } }));
            assert_eq!(settings.memory, MemoryMb { min: 0, max: 0 }, "memoria con {bad}");
            assert_eq!(settings.window, WindowSettings { width: 0, height: 0, fullscreen: false }, "ventana con {bad}");
        }
        // Un entero escrito con decimales o como texto vale igual que en JavaScript.
        let settings = parse(json!({ "memory": { "min": 2048.0, "max": " 4096 " }, "window": { "width": "1920", "height": 1.08e3 } }));
        assert_eq!(settings.memory, MemoryMb { min: 2048, max: 4096 });
        assert_eq!(settings.window, WindowSettings { width: 1920, height: 1080, fullscreen: false });
        assert_eq!(parse(json!({ "memory": { "max": 1e300 } })).memory.max, u32::MAX);
        // La parte decimal se descarta (la interfaz puede guardar 1600.9): es lo que hace launch.js en el modo Calidad.
        let settings = parse(json!({ "memory": { "min": 3000.5, "max": "6144.9" }, "window": { "width": 1600.9, "height": 900.25 } }));
        assert_eq!(settings.memory, MemoryMb { min: 3000, max: 6144 });
        assert_eq!(settings.window, WindowSettings { width: 1600, height: 900, fullscreen: false });
    }

    #[test]
    fn to_number_reads_text_like_the_number_function_of_javascript() {
        for (text, expected) in [("42", 42.0), (" 12.5 ", 12.5), ("\u{feff}7\u{a0}", 7.0), ("1e3", 1000.0), (".5", 0.5), ("5.", 5.0), ("+3", 3.0), ("", 0.0), ("  ", 0.0), ("0x10", 16.0), ("0B101", 5.0), ("0o17", 15.0)] {
            assert_eq!(to_number(&json!(text)), expected, "{text:?}");
        }
        for text in ["mucho", "1,5", "1e", ".", "+", "inf", "NaN", "0x", "0x-1", "-0x10", "12px", "7\u{85}"] {
            assert!(to_number(&json!(text)).is_nan(), "{text:?}");
        }
    }

    #[test]
    fn window_merges_and_survives_bad_shapes() {
        assert_eq!(parse(json!({ "window": { "fullscreen": true } })).window, WindowSettings { width: 0, height: 0, fullscreen: true });
        assert_eq!(parse(json!({ "window": { "width": 1280 } })).window, WindowSettings { width: 1280, height: 0, fullscreen: false });
        assert!(!parse(json!({ "window": { "width": 1280 } })).window.has_custom_resolution());
        for window in [json!(null), json!("1280x720"), json!([1280, 720]), json!(1280)] {
            assert_eq!(parse(json!({ "window": window })).window, WindowSettings::default());
        }
    }

    #[test]
    fn fullscreen_follows_javascript_truthiness() {
        for (value, expected) in [
            (json!(true), true),
            (json!(1), true),
            (json!("no"), true),
            (json!({}), true),
            (json!([]), true),
            (json!(false), false),
            (json!(0), false),
            (json!(""), false),
            (json!(null), false),
        ] {
            assert_eq!(parse(json!({ "window": { "fullscreen": value } })).window.fullscreen, expected, "fullscreen = {value}");
        }
    }

    #[test]
    fn memory_mode_is_manual_only_with_the_exact_word() {
        assert_eq!(parse(json!({ "memoryMode": "manual" })).memory_mode, MemoryMode::Manual);
        for mode in [json!("auto"), json!("Manual"), json!(""), json!(null), json!(true), json!(["manual"])] {
            assert_eq!(parse(json!({ "memoryMode": mode })).memory_mode, MemoryMode::Auto);
        }
    }

    #[test]
    fn jvm_preset_and_args_keep_text_only() {
        let settings = parse(json!({ "jvmPreset": "desconocido", "jvmArgs": "  -Xss2M  " }));
        assert_eq!(settings.jvm_preset, "desconocido");
        assert_eq!(settings.jvm_args, "  -Xss2M  ");
        for bad in [json!(null), json!(3), json!(true), json!(["-Xss2M"]), json!({ "a": 1 })] {
            let settings = parse(json!({ "jvmPreset": bad, "jvmArgs": bad }));
            assert_eq!(settings.jvm_preset, "auto");
            assert_eq!(settings.jvm_args, "");
        }
    }

    #[test]
    fn priority_names() {
        for (name, expected) in [("low", Priority::Low), ("normal", Priority::Normal), ("above", Priority::Above), ("high", Priority::High), ("realtime", Priority::Normal), ("", Priority::Normal)] {
            assert_eq!(parse(json!({ "priority": name })).priority, expected, "priority = {name}");
        }
        for bad in [json!(null), json!(2), json!(["high"])] {
            assert_eq!(parse(json!({ "priority": bad })).priority, Priority::Normal);
        }
    }

    #[test]
    fn after_launch_defaults_to_minimize_and_unknown_values_do_nothing() {
        assert_eq!(parse(json!({})).after_launch, AfterLaunch::Minimize);
        for (name, expected) in [("keep", AfterLaunch::Keep), ("minimize", AfterLaunch::Minimize), ("hide", AfterLaunch::Hide), ("performance", AfterLaunch::Hide), ("cerrar", AfterLaunch::Keep), ("", AfterLaunch::Keep)] {
            assert_eq!(parse(json!({ "afterLaunch": name })).after_launch, expected, "afterLaunch = {name}");
        }
        for bad in [json!(null), json!(false), json!(1)] {
            assert_eq!(parse(json!({ "afterLaunch": bad })).after_launch, AfterLaunch::Keep);
        }
    }

    #[test]
    fn language_and_selected_instance_need_non_empty_text() {
        let settings = parse(json!({ "language": "pt-BR", "selectedInstance": "abc123" }));
        assert_eq!(settings.language.as_deref(), Some("pt-BR"));
        assert_eq!(settings.selected_instance.as_deref(), Some("abc123"));
        for bad in [json!(null), json!(""), json!(5), json!(["es"]), json!({ "id": "abc123" })] {
            let settings = parse(json!({ "language": bad, "selectedInstance": bad }));
            assert_eq!(settings.language, None);
            assert_eq!(settings.selected_instance, None);
        }
    }

    #[test]
    fn downloads_are_normalised_like_http_js() {
        let get = |downloads: Value| parse(json!({ "downloads": downloads })).downloads;
        assert_eq!(get(json!({ "maxKBps": 512, "concurrency": 4 })), DownloadSettings { max_kbps: 512, concurrency: 4, offline: false, schedule: None });
        // Topes: 1024 * 1024 KB/s y 64 descargas a la vez.
        assert_eq!(get(json!({ "maxKBps": 5_000_000, "concurrency": 500 })), DownloadSettings { max_kbps: 1_048_576, concurrency: 64, offline: false, schedule: None });
        // Math.round: las mitades hacia arriba; lo que redondea a 0 o menos es "sin límite" / "automático".
        assert_eq!(get(json!({ "maxKBps": 2.5, "concurrency": 3.4 })), DownloadSettings { max_kbps: 3, concurrency: 3, offline: false, schedule: None });
        assert_eq!(get(json!({ "maxKBps": 0.5, "concurrency": 0.49 })), DownloadSettings { max_kbps: 1, concurrency: 0, offline: false, schedule: None });
        assert_eq!(get(json!({ "maxKBps": -300, "concurrency": -0.5 })), DownloadSettings::default());
        // Number(): texto numérico, booleanos y nulo se convierten; lo demás es NaN y queda en 0.
        assert_eq!(get(json!({ "maxKBps": "750", "concurrency": " 12.5 " })), DownloadSettings { max_kbps: 750, concurrency: 13, offline: false, schedule: None });
        assert_eq!(get(json!({ "maxKBps": true, "concurrency": null })), DownloadSettings { max_kbps: 1, concurrency: 0, offline: false, schedule: None });
        assert_eq!(get(json!({ "maxKBps": "rápido", "concurrency": { "n": 4 } })), DownloadSettings::default());
        assert_eq!(get(json!({ "maxKBps": "inf", "concurrency": "NaN" })), DownloadSettings::default());
        assert_eq!(get(json!({ "maxKBps": "", "concurrency": "1e1" })), DownloadSettings { max_kbps: 0, concurrency: 10, offline: false, schedule: None });
    }

    #[test]
    fn download_schedule_is_normalised_like_window_js() {
        let get = |schedule: Value| parse(json!({ "downloads": { "schedule": schedule } })).downloads.schedule;
        assert_eq!(get(json!({ "enabled": true, "from": "22:30", "to": "06:00" })), Some(DownloadWindow { from: 22 * 60 + 30, to: 6 * 60 }));
        assert_eq!(get(json!({ "enabled": true })), Some(DownloadWindow { from: 120, to: 480 }), "por defecto, de 02:00 a 08:00");
        assert_eq!(get(json!({ "enabled": true, "from": " 7:05 ", "to": "24:00" })), Some(DownloadWindow { from: 425, to: 480 }), "una hora inválida vuelve al valor por defecto");
        assert_eq!(get(json!({ "enabled": true, "from": 230, "to": "8:5" })), Some(DownloadWindow { from: 120, to: 480 }));
        for off in [json!({ "enabled": false, "from": "01:00", "to": "02:00" }), json!({ "enabled": 1 }), json!({ "enabled": "true" }), json!({}), json!(null), json!("02:00-08:00"), json!([true])] {
            assert_eq!(get(off.clone()), None, "{off}");
        }
        assert_eq!(parse(json!({ "downloads": { "offline": true } })).downloads.schedule, None);

        for (text, expected) in [("00:00", Some(0)), ("23:59", Some(1439)), ("9:07", Some(547)), ("\u{feff}12:00\u{a0}", Some(720)), ("12:60", None), ("24:00", None), ("123:00", None), ("12:0", None), ("12", None), ("+1:00", None), ("12:00:00", None), ("", None)] {
            assert_eq!(parse_clock(text), expected, "{text:?}");
        }
    }

    #[test]
    fn download_window_follows_in_window_of_window_js() {
        let night = DownloadWindow { from: 22 * 60, to: 6 * 60 };
        assert!(night.contains(22 * 60) && night.contains(23 * 60 + 59) && night.contains(0) && night.contains(5 * 60 + 59));
        assert!(!night.contains(6 * 60) && !night.contains(12 * 60) && !night.contains(21 * 60 + 59));
        let morning = DownloadWindow { from: 2 * 60, to: 8 * 60 };
        assert!(morning.contains(2 * 60) && morning.contains(7 * 60 + 59));
        assert!(!morning.contains(8 * 60) && !morning.contains(60) && !morning.contains(23 * 60));
        let all_day = DownloadWindow { from: 300, to: 300 };
        assert!(all_day.contains(0) && all_day.contains(300) && all_day.contains(1439));
        assert_eq!((DownloadWindow::clock(125), DownloadWindow::clock(0), DownloadWindow::clock(1439)), ("02:05".to_string(), "00:00".to_string(), "23:59".to_string()));
    }

    #[test]
    fn offline_needs_the_literal_true() {
        let offline = |value: Value| parse(json!({ "downloads": { "offline": value } })).downloads.offline;
        assert!(offline(json!(true)));
        for value in [json!(false), json!(1), json!("true"), json!(null), json!({})] {
            assert!(!offline(value));
        }
    }

    #[test]
    fn downloads_replaced_by_a_non_object_keep_the_initial_config() {
        for downloads in [json!(null), json!(true), json!("offline"), json!([{ "offline": true }]), json!(64)] {
            assert_eq!(parse(json!({ "downloads": downloads })).downloads, DownloadSettings::default());
        }
    }

    #[test]
    fn round_half_up_matches_math_round() {
        assert_eq!(round_half_up(2.5), 3.0);
        assert_eq!(round_half_up(-2.5), -2.0);
        assert_eq!(round_half_up(-2.6), -3.0);
        assert_eq!(round_half_up(0.49999999999999994), 0.0);
        assert!(round_half_up(f64::NAN).is_nan());
        assert_eq!(round_half_up(f64::INFINITY), f64::INFINITY);
    }

    #[test]
    fn load_without_file_or_folder_gives_defaults() {
        let root = TempDir::new("settings-missing");
        assert_eq!(load(&Paths::new(root.path()), TOTAL_MB).unwrap(), defaults());
        assert_eq!(load(&Paths::new(root.path().join("no-existe")), TOTAL_MB).unwrap(), defaults());
        // Leer no crea nada.
        assert!(!root.path().join("data").exists());
    }

    #[test]
    fn load_reads_the_saved_file() {
        let root = TempDir::new("settings-load");
        let paths = write_settings(
            &root,
            "{\n  \"language\": \"es\",\n  \"memory\": {\n    \"max\": 6144\n  },\n  \"memoryMode\": \"manual\",\n  \"selectedInstance\": \"fabric-1\",\n  \"discord\": {\n    \"enabled\": true\n  }\n}",
        );
        let settings = load(&paths, TOTAL_MB).unwrap();
        assert_eq!(
            settings,
            LaunchSettings {
                language: Some("es".to_string()),
                memory: MemoryMb { min: 1024, max: 6144 },
                memory_mode: MemoryMode::Manual,
                selected_instance: Some("fabric-1".to_string()),
                ..defaults()
            }
        );
    }

    #[test]
    fn load_with_corrupt_file_gives_defaults_and_touches_nothing() {
        for (label, text) in [("cut", "{ \"memoryMode\": \"manual\", "), ("empty", ""), ("bom", "\u{feff}{\"memoryMode\":\"manual\"}"), ("list", "[1, 2, 3]")] {
            let root = TempDir::new(&format!("settings-corrupt-{label}"));
            let paths = write_settings(&root, text);
            assert_eq!(load(&paths, TOTAL_MB).unwrap(), defaults(), "archivo {label}");
            assert_eq!(fs::read_to_string(paths.data(FILE)).unwrap(), text, "archivo {label}");
            let names: Vec<_> = fs::read_dir(root.path().join("data")).unwrap().map(|entry| entry.unwrap().file_name()).collect();
            assert_eq!(names, [FILE], "archivo {label}");
        }
    }

    #[test]
    fn load_with_a_folder_in_place_of_the_file_gives_defaults() {
        let root = TempDir::new("settings-dir");
        fs::create_dir_all(root.path().join("data").join(FILE)).unwrap();
        assert_eq!(load(&Paths::new(root.path()), TOTAL_MB).unwrap(), defaults());
    }

    #[test]
    fn load_never_modifies_a_valid_file() {
        let root = TempDir::new("settings-readonly");
        let text = "{\"selectedInstance\":\"a\",   \"window\":{\"width\":1280,\"height\":720}}\n";
        let paths = write_settings(&root, text);
        let settings = load(&paths, TOTAL_MB).unwrap();
        assert_eq!(settings.window, WindowSettings { width: 1280, height: 720, fullscreen: false });
        assert_eq!(fs::read_to_string(paths.data(FILE)).unwrap(), text);
    }
}
