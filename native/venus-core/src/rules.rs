//! Reglas de los JSON de versión (sistema, arquitectura, versión, features), aplanado de argumentos y
//! sustitución de variables. Fuente: src/main/core/rules.js y `compareNumeric` de src/main/core/util.js:166-174.

use std::cmp::Ordering;

use serde_json::Value;

use crate::model::{Argument, Features, Host, OsRule, Rule, Variables};

/// El equipo actual con los nombres de los JSON de versión (rules.js:7-8).
pub fn current_host() -> Host {
    let os_name = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    };
    Host { os_name: os_name.to_string(), arch: node_arch(std::env::consts::ARCH).to_string(), os_version: os_release() }
}

/// Nombre de arquitectura de Node (`process.arch`) para el de Rust (`std::env::consts::ARCH`).
pub fn node_arch(rust_arch: &str) -> &str {
    match rust_arch {
        "x86_64" => "x64",
        "x86" => "ia32",
        "aarch64" => "arm64",
        other => other,
    }
}

/// `os.release()` de Node: en Unix, el campo `release` de `uname`.
#[cfg(unix)]
fn os_release() -> String {
    // SAFETY: `utsname` es una estructura de arreglos de bytes; ponerla a cero es un valor válido.
    let mut info: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `info` es un puntero válido a una `utsname` que `uname` rellena.
    if unsafe { libc::uname(&mut info) } != 0 {
        return String::new();
    }
    // SAFETY: `uname` deja en `release` una cadena terminada en NUL dentro del arreglo.
    unsafe { std::ffi::CStr::from_ptr(info.release.as_ptr()) }.to_string_lossy().into_owned()
}

/// `os.release()` de Node en Windows: `mayor.menor.compilación`, tomado de la salida de `ver`
/// ("Microsoft Windows [Versión 10.0.19045.3803]").
#[cfg(not(unix))]
fn os_release() -> String {
    let mut command = std::process::Command::new("cmd");
    command.args(["/c", "ver"]);
    crate::osproc::no_console(&mut command);
    let output = command.output();
    let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let numbers: String = text.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    numbers.split('.').take(3).collect::<Vec<_>>().join(".")
}

/// Espacio en blanco según `\s` de las expresiones regulares de JavaScript (y lo que quitan `String.prototype.trim`
/// y `Number()`). No es igual a `char::is_whitespace`: `\s` incluye U+FEFF y no incluye U+0085.
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}'
            | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// Convierte un valor JSON en booleano como `Boolean()` de JavaScript.
fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Texto no vacío de un campo que puede venir como cadena o como número.
fn text_field(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Un elemento de `value`: un texto (aunque esté vacío) o un número.
fn argument_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_rule(value: &Value) -> Rule {
    let allow = value.get("action").and_then(Value::as_str) == Some("allow");
    let os = value.get("os").filter(|o| js_truthy(o)).map(|o| OsRule {
        name: text_field(o.get("name")),
        arch: text_field(o.get("arch")),
        version: text_field(o.get("version")),
        version_min: o.get("versionRange").and_then(|r| text_field(r.get("min"))),
        version_max: o.get("versionRange").and_then(|r| text_field(r.get("max"))),
    });
    let features = match value.get("features") {
        Some(Value::Object(map)) => map.iter().map(|(key, expected)| (key.clone(), js_truthy(expected))).collect(),
        _ => Vec::new(),
    };
    Rule { allow, os, features }
}

/// Lee la lista `rules` de una librería o de un argumento. Ausente, no lista o vacía = sin reglas (todo permitido).
pub fn parse_rules(value: Option<&Value>) -> Vec<Rule> {
    match value {
        Some(Value::Array(items)) => items.iter().map(parse_rule).collect(),
        _ => Vec::new(),
    }
}

/// Lee una lista de argumentos (`arguments.jvm`, `arguments.game`, `arguments["default-user-jvm"]`):
/// cada elemento es un texto o `{rules, value}` con `value` texto o lista de textos.
pub fn parse_arguments(value: Option<&Value>) -> Vec<Argument> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        match item {
            Value::String(s) => out.push(Argument::plain(s.clone())),
            Value::Object(_) => {
                let values = match item.get("value") {
                    Some(Value::String(s)) => vec![s.clone()],
                    Some(Value::Array(list)) => list.iter().filter_map(argument_text).collect(),
                    _ => Vec::new(),
                };
                out.push(Argument { rules: parse_rules(item.get("rules")), values });
            }
            _ => {}
        }
    }
    out
}

/// `archMatches` de rules.js:10-16.
pub fn arch_matches(rule_arch: &str, host_arch: &str) -> bool {
    match rule_arch {
        "" => true,
        "x86" => host_arch == "ia32",
        "x86_64" | "x64" | "amd64" => host_arch == "x64",
        "arm64" | "aarch64" => host_arch == "arm64",
        other => other == host_arch,
    }
}

/// `parseInt(texto, 10) || 0`: dígitos iniciales con signo opcional; lo demás vale 0.
fn parse_int_prefix(text: &str) -> i64 {
    let text = text.trim_start();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let end = digits.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(digits.len());
    let value = digits[..end].parse::<i64>().unwrap_or(0);
    if negative {
        -value
    } else {
        value
    }
}

/// Compara versiones numéricas separadas por puntos, como "10.0.17134" (util.js:166-174).
pub fn compare_numeric(a: &str, b: &str) -> Ordering {
    let pa: Vec<i64> = a.split('.').map(parse_int_prefix).collect();
    let pb: Vec<i64> = b.split('.').map(parse_int_prefix).collect();
    for i in 0..pa.len().max(pb.len()) {
        let ordering = pa.get(i).copied().unwrap_or(0).cmp(&pb.get(i).copied().unwrap_or(0));
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

/// `ruleMatches` de rules.js:18-41. Una expresión regular que no compila se trata como "no coincide".
pub fn rule_matches(rule: &Rule, features: &Features, host: &Host) -> bool {
    if let Some(os) = &rule.os {
        if os.name.as_deref().is_some_and(|name| name != host.os_name) {
            return false;
        }
        if os.arch.as_deref().is_some_and(|arch| !arch_matches(arch, &host.arch)) {
            return false;
        }
        if let Some(pattern) = &os.version {
            match regex_lite::Regex::new(pattern) {
                Ok(re) if re.is_match(&host.os_version) => {}
                _ => return false,
            }
        }
        if os.version_min.as_deref().is_some_and(|min| compare_numeric(&host.os_version, min) == Ordering::Less) {
            return false;
        }
        if os.version_max.as_deref().is_some_and(|max| compare_numeric(&host.os_version, max) != Ordering::Less) {
            return false;
        }
    }
    rule.features.iter().all(|(key, expected)| features.get(key).copied().unwrap_or(false) == *expected)
}

/// `rulesAllow` de rules.js:43-50: sin reglas se permite; con reglas se arranca denegado y decide la ÚLTIMA que
/// coincide.
pub fn rules_allow(rules: &[Rule], features: &Features, host: &Host) -> bool {
    if rules.is_empty() {
        return true;
    }
    let mut allowed = false;
    for rule in rules {
        if rule_matches(rule, features, host) {
            allowed = rule.allow;
        }
    }
    allowed
}

/// `flattenArgs` de rules.js:52-60: los argumentos cuyas reglas permiten, en orden. No sustituye variables.
pub fn flatten_args(args: &[Argument], features: &Features, host: &Host) -> Vec<String> {
    args.iter().filter(|arg| rules_allow(&arg.rules, features, host)).flat_map(|arg| arg.values.iter().cloned()).collect()
}

/// `substitute` de rules.js:62-64: reemplaza `${clave}`; una clave desconocida queda literal.
pub fn substitute(text: &str, vars: &Variables) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        match after.find('}') {
            Some(end) if end > 0 => {
                out.push_str(&rest[..start]);
                let key = &after[..end];
                match vars.get(key) {
                    Some(value) => out.push_str(value),
                    None => out.push_str(&rest[start..start + 2 + end + 1]),
                }
                rest = &after[end + 1..];
            }
            _ => {
                // "${}" o un "${" sin cierre: no es una variable; se copia y se sigue buscando después.
                out.push_str(&rest[..start + 2]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn host(os: &str, arch: &str, version: &str) -> Host {
        Host { os_name: os.into(), arch: arch.into(), os_version: version.into() }
    }

    fn rules(value: Value) -> Vec<Rule> {
        parse_rules(Some(&value))
    }

    /// Los 25 caracteres que `/\s/` acepta en Node, ni uno más.
    #[test]
    fn js_whitespace_is_the_regex_class_of_javascript() {
        let expected: Vec<u32> = [0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x20, 0xa0, 0x1680].into_iter().chain(0x2000..=0x200a).chain([0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff]).collect();
        let found: Vec<u32> = (0..=0x10_ffff).filter(|code| char::from_u32(*code).is_some_and(is_js_whitespace)).collect();
        assert_eq!(found, expected);
        assert!(is_js_whitespace('\u{feff}') && !'\u{feff}'.is_whitespace(), "U+FEFF: espacio para JavaScript, no para Rust");
        assert!(!is_js_whitespace('\u{85}') && '\u{85}'.is_whitespace(), "U+0085: espacio para Rust, no para JavaScript");
    }

    fn feats(pairs: &[(&str, bool)]) -> Features {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn no_rules_means_allowed() {
        let linux = host("linux", "x64", "6.1.0");
        assert!(rules_allow(&[], &Features::new(), &linux));
        assert!(rules_allow(&parse_rules(None), &Features::new(), &linux));
        assert!(rules_allow(&rules(json!([])), &Features::new(), &linux));
        assert!(rules_allow(&rules(json!("no es una lista")), &Features::new(), &linux));
    }

    #[test]
    fn last_matching_rule_decides() {
        let linux = host("linux", "x64", "6.1.0");
        let osx = host("osx", "arm64", "23.1.0");
        let allow_all_but_osx = rules(json!([{"action": "allow"}, {"action": "disallow", "os": {"name": "osx"}}]));
        assert!(rules_allow(&allow_all_but_osx, &Features::new(), &linux));
        assert!(!rules_allow(&allow_all_but_osx, &Features::new(), &osx));
        let only_osx = rules(json!([{"action": "allow", "os": {"name": "osx"}}]));
        assert!(!rules_allow(&only_osx, &Features::new(), &linux));
        assert!(rules_allow(&only_osx, &Features::new(), &osx));
        let unknown_action = rules(json!([{"action": "permitir"}]));
        assert!(!rules_allow(&unknown_action, &Features::new(), &linux), "solo 'allow' permite");
    }

    #[test]
    fn architecture_names() {
        assert!(arch_matches("x86", "ia32"));
        assert!(!arch_matches("x86", "x64"));
        for name in ["x86_64", "x64", "amd64"] {
            assert!(arch_matches(name, "x64"));
            assert!(!arch_matches(name, "arm64"));
        }
        assert!(arch_matches("aarch64", "arm64"));
        assert!(arch_matches("riscv64", "riscv64"));
        let x86_only = rules(json!([{"action": "allow", "os": {"arch": "x86"}}]));
        assert!(!rules_allow(&x86_only, &Features::new(), &host("windows", "x64", "10.0.19045")));
        assert!(rules_allow(&x86_only, &Features::new(), &host("windows", "ia32", "10.0.19045")));
        assert_eq!(node_arch("x86_64"), "x64");
        assert_eq!(node_arch("aarch64"), "arm64");
        assert_eq!(node_arch("x86"), "ia32");
        assert_eq!(node_arch("riscv64"), "riscv64");
    }

    #[test]
    fn os_version_regex_and_range() {
        let win10 = host("windows", "x64", "10.0.19045");
        let win7 = host("windows", "x64", "6.1.7601");
        let ten = rules(json!([{"action": "allow", "os": {"name": "windows", "version": "^10\\."}}]));
        assert!(rules_allow(&ten, &Features::new(), &win10));
        assert!(!rules_allow(&ten, &Features::new(), &win7));
        let invalid = rules(json!([{"action": "allow", "os": {"version": "(sin cerrar"}}]));
        assert!(!rules_allow(&invalid, &Features::new(), &win10), "regex inválida = no coincide");

        let range = rules(json!([{"action": "allow", "os": {"versionRange": {"min": "10.0.17134", "max": "10.0.22000"}}}]));
        assert!(rules_allow(&range, &Features::new(), &win10));
        assert!(rules_allow(&range, &Features::new(), &host("windows", "x64", "10.0.17134")), "min es inclusive");
        assert!(!rules_allow(&range, &Features::new(), &host("windows", "x64", "10.0.22000")), "max es exclusivo");
        assert!(!rules_allow(&range, &Features::new(), &win7));
    }

    #[test]
    fn numeric_comparison_like_javascript() {
        assert_eq!(compare_numeric("10.0.17134", "10.0.9200"), Ordering::Greater);
        assert_eq!(compare_numeric("6.1", "6.1.0"), Ordering::Equal);
        assert_eq!(compare_numeric("6.18.2-arch2-1", "6.18.3"), Ordering::Less);
        assert_eq!(compare_numeric("abc", "0"), Ordering::Equal);
        assert_eq!(compare_numeric("1.x.5", "1.0.4"), Ordering::Greater);
    }

    #[test]
    fn features_compare_as_booleans() {
        let linux = host("linux", "x64", "6.1.0");
        let demo = rules(json!([{"action": "allow", "features": {"is_demo_user": true}}]));
        assert!(!rules_allow(&demo, &Features::new(), &linux), "feature ausente = falso");
        assert!(!rules_allow(&demo, &feats(&[("is_demo_user", false)]), &linux));
        assert!(rules_allow(&demo, &feats(&[("is_demo_user", true)]), &linux));
        let not_custom = rules(json!([{"action": "allow", "features": {"has_custom_resolution": false}}]));
        assert!(rules_allow(&not_custom, &Features::new(), &linux));
        let truthy = rules(json!([{"action": "allow", "features": {"x": 1, "y": ""}}]));
        assert!(rules_allow(&truthy, &feats(&[("x", true)]), &linux), "1 vale verdadero y \"\" falso");
    }

    #[test]
    fn flatten_keeps_order_and_multi_values() {
        let linux = host("linux", "x64", "6.1.0");
        let args = parse_arguments(Some(&json!([
            "-Dprimero=1",
            {"rules": [{"action": "allow", "os": {"name": "osx"}}], "value": "-XstartOnFirstThread"},
            {"rules": [{"action": "allow", "os": {"name": "linux"}}], "value": ["-Dcon espacios= a b ", "-Dotro"]},
            {"rules": [{"action": "allow", "features": {"has_custom_resolution": true}}], "value": ["--width", "${resolution_width}"]},
            {"value": "sin-reglas"},
            null,
            7
        ])));
        assert_eq!(flatten_args(&args, &Features::new(), &linux), vec!["-Dprimero=1", "-Dcon espacios= a b ", "-Dotro", "sin-reglas"]);
        assert_eq!(
            flatten_args(&args, &feats(&[("has_custom_resolution", true)]), &linux),
            vec!["-Dprimero=1", "-Dcon espacios= a b ", "-Dotro", "--width", "${resolution_width}", "sin-reglas"]
        );
        assert!(parse_arguments(None).is_empty());
        assert!(parse_arguments(Some(&json!({"no": "lista"}))).is_empty());
    }

    #[test]
    fn substitute_leaves_unknown_variables() {
        let vars: Variables = [("natives_directory", "/n at"), ("classpath", "a:b"), ("vacia", "")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(substitute("-Djava.library.path=${natives_directory}", &vars), "-Djava.library.path=/n at");
        assert_eq!(substitute("${classpath}", &vars), "a:b");
        assert_eq!(substitute("x${vacia}y", &vars), "xy");
        assert_eq!(substitute("--user ${desconocida} ${classpath}", &vars), "--user ${desconocida} a:b");
        assert_eq!(substitute("sin variables", &vars), "sin variables");
        assert_eq!(substitute("${} ${sin cierre", &vars), "${} ${sin cierre");
        assert_eq!(substitute("${${classpath}", &vars), "${${classpath}");
        assert_eq!(substitute("${classpath}${classpath}", &vars), "a:ba:b");
    }

    #[test]
    fn current_host_is_consistent() {
        let h = current_host();
        assert!(["windows", "osx", "linux"].contains(&h.os_name.as_str()));
        assert!(!h.arch.is_empty());
        #[cfg(target_os = "linux")]
        assert!(h.os_version.chars().next().is_some_and(|c| c.is_ascii_digit()), "{}", h.os_version);
    }
}
