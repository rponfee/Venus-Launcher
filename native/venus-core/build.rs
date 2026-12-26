// Deja en `VENUS_LAUNCHER_VERSION` la versión del launcher de Electron con el que se empaqueta este binario
// (`version` del package.json de la raíz del proyecto): es el respaldo de `${launcher_version}` cuando
// `data/launchmode.json` todavía no existe. Si el crate se compila fuera del proyecto, la variable no se define.

use std::path::Path;

fn main() {
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("package.json");
    println!("cargo:rerun-if-changed={}", package.display());
    let version = std::fs::read_to_string(&package).ok().and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()).and_then(|json| json.get("version").and_then(|v| v.as_str()).map(str::to_string));
    // La versión termina en un argumento de Java: solo se acepta la forma de una versión.
    if let Some(version) = version.filter(|v| !v.is_empty() && v.len() <= 64 && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))) {
        println!("cargo:rustc-env=VENUS_LAUNCHER_VERSION={version}");
    }
}
