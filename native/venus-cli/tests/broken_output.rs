//! `venus play` con la salida rota (la terminal se cerró, `venus play x | head`): la partida tiene que seguir hasta
//! el final y quedar registrada, sin que el juego pierda su propia salida. Se ejecuta el binario de verdad contra
//! una carpeta de datos inventada cuyo "Java" es un script.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use venus_core::{jsonio, Paths};

/// Carpeta de datos mínima con una instancia `prueba` que usa `script` como Java y una cuenta sin conexión.
fn fixture(label: &str, script: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("venus-cli-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let paths = Paths::new(&root);
    let java = root.join("java-falso");
    fs::create_dir_all(&root).unwrap();
    fs::write(&java, format!("#!/bin/sh\nif [ \"$1\" = \"-version\" ]; then exit 0; fi\n{script}\n")).unwrap();
    fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
    jsonio::write(&paths.version_json("v1"), &json!({"id": "v1", "mainClass": "juego.Main", "minecraftArguments": "", "libraries": []})).unwrap();
    fs::write(paths.version_jar("v1"), b"jar").unwrap();
    let instance = json!({"name": "Prueba", "loader": "vanilla", "mcVersion": "1.0", "versionId": "v1", "installed": true, "java": {"path": java.to_string_lossy()}});
    jsonio::write(&paths.instance_meta("prueba"), &instance).unwrap();
    jsonio::write(&paths.data("accounts.json"), &json!({"accounts": [{"id": "offline-1", "type": "offline", "name": "Jugador", "uuid": "00000000000000000000000000000001"}]})).unwrap();
    root
}

#[test]
fn a_closed_terminal_does_not_lose_the_session() {
    // El juego escribe por las dos salidas durante un rato y termina bien: si la CLI dejara de leerlo, moriría
    // por SIGPIPE y la partida no terminaría con código 0.
    let script = "i=0\nwhile [ $i -lt 300 ]; do echo \"[12:00:00] [main/INFO]: línea $i\"; echo \"[12:00:00] [main/WARN]: aviso $i\" >&2; i=$((i+1)); done\nsleep 0.2\necho fin\nexit 0";
    let root = fixture("salida-rota", script);

    let mut child = Command::new(env!("CARGO_BIN_EXE_venus"))
        .arg(format!("--data-dir={}", root.display()))
        .args(["play", "prueba"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Nadie lee: del otro lado, cada escritura falla con "tubería rota", como en `venus play prueba | head -0`.
    drop(child.stdout.take());
    drop(child.stderr.take());
    // Con plazo: si la CLI se quedara trabada, la prueba falla en vez de colgar todo.
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("la CLI no terminó: sin poder escribir se quedó trabada");
            }
        }
    };
    assert_eq!(status.code(), Some(0), "la CLI tiene que terminar bien aunque no pueda escribir: {status:?}");

    let paths = Paths::new(&root);
    let stats = jsonio::read(&paths.data("stats.json")).expect("la partida no quedó registrada");
    let sessions = stats["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["code"], 0, "el juego terminó solo y bien: {}", sessions[0]);
    assert_eq!(sessions[0]["crashed"], false);
    assert_eq!(jsonio::read(&paths.instance_meta("prueba")).unwrap()["launches"], 1);
    let mode = jsonio::read(&paths.data("launchmode.json")).unwrap();
    assert!(mode["performance"]["pid"].is_null(), "al salir se retira el PID");
    let _ = fs::remove_dir_all(&root);
}
