//! Prueba de integración de punta a punta: `Engine::dry_run` tiene que armar, argumento por argumento, la misma
//! línea de comandos que el launcher de Electron.
//!
//! `tests/golden/esperado.json` lo escribió el código real de Electron (`launch.buildCommand` y lo que lo rodea)
//! corriendo en Node puro sobre `tests/golden/fixture/`; se rehace con `tests/golden/regenerar.sh`.
//! El fixture es una carpeta de datos chica: los JSON reales de 26.2 y de Fabric, versiones sintéticas con la forma
//! de Quilt, NeoForge y Forge 1.12.2 (cada una con la copia del jar que Electron deja al prepararla), y scripts
//! que hacen de Java informando una versión.
//!
//! Las reglas de los JSON de versión dependen del sistema, así que lo esperado vale para Linux x64.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;
use venus_core::{Engine, HandoverArgs, Paths};

/// Marca que reemplaza a la raíz del fixture en los archivos guardados.
const ROOT_MARK: &str = "${RAIZ}";

/// Para que las copias de trabajo de este proceso no compartan carpeta.
static COPIES: AtomicU32 = AtomicU32::new(0);

/// Copia de trabajo del fixture; se borra al soltarla.
struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Workspace {
        let dir = std::env::temp_dir().join(format!("venus-core-golden-{}-{}", std::process::id(), COPIES.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/fixture"), &dir, &dir.to_string_lossy());
        Workspace(dir)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Copia el fixture poniendo la raíz real donde las instancias dicen `${RAIZ}` y dejando ejecutables los Java de
/// mentira (`java/*` y `runtime/*/bin/java`).
fn copy_tree(from: &Path, to: &Path, root: &str) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&source, &target, root);
        } else if entry.file_name() == "venus-instance.json" {
            fs::write(&target, fs::read_to_string(&source).unwrap().replace(ROOT_MARK, root)).unwrap();
        } else {
            fs::copy(&source, &target).unwrap();
            let parent = from.file_name().and_then(|name| name.to_str());
            if matches!(parent, Some("java" | "bin")) {
                fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }
}

/// Deja como cuenta activa la del caso (`null` = la que ya trae el fixture).
fn select_account(root: &Path, account: Option<&str>) {
    let Some(account) = account else { return };
    let file = root.join("data/accounts.json");
    let mut data: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    data["selected"] = Value::from(account);
    fs::write(&file, serde_json::to_string_pretty(&data).unwrap()).unwrap();
}

#[test]
fn dry_run_matches_electron_argument_by_argument() {
    let expected: Value = serde_json::from_str(include_str!("golden/esperado.json")).unwrap();
    let cases = expected.as_array().unwrap();
    assert_eq!(cases.len(), 6, "fabric, vanilla (x2), forge viejo, quilt y neoforge");

    for case in cases {
        // Cada caso arranca de un fixture limpio: la cuenta activa cambia de uno a otro.
        let workspace = Workspace::new();
        let root = workspace.0.to_string_lossy().into_owned();
        let id = case["id"].as_str().unwrap();
        select_account(&workspace.0, case["account"].as_str());

        let engine = Engine::with_paths(Paths::new(&workspace.0), HandoverArgs::default());
        let plan = engine.dry_run(id).unwrap_or_else(|err| panic!("{id}: {} [{}]", err.message, err.code.as_str()));
        let marked = |text: &str| text.replace(&root, ROOT_MARK);

        assert_eq!(marked(&plan.cwd.to_string_lossy()), case["cwd"].as_str().unwrap(), "{id}: carpeta de trabajo");
        assert_eq!(marked(&plan.java.to_string_lossy()), case["java"].as_str().unwrap(), "{id}: ejecutable de Java");
        assert_eq!(plan.java_major.map(u64::from), case["javaMajor"].as_u64(), "{id}: versión de Java");

        let ours: Vec<String> = plan.redacted_args().iter().map(|arg| marked(arg)).collect();
        let theirs: Vec<&str> = case["args"].as_array().unwrap().iter().map(|arg| arg.as_str().unwrap()).collect();
        for (index, (our, their)) in ours.iter().zip(&theirs).enumerate() {
            assert_eq!(our, their, "{id}: argumento {index}");
        }
        assert_eq!(ours.len(), theirs.len(), "{id}: cantidad de argumentos");

        // Con una cuenta de Microsoft el token de ejemplo no puede aparecer sin tapar.
        if case["account"].as_str().is_some_and(|account| account.starts_with("msa-")) {
            assert!(ours.iter().any(|arg| arg.contains("<oculto>")), "{id}: el token va tapado");
            assert!(!format!("{plan:?}").contains("token-de-ejemplo"), "{id}: Debug tampoco lo muestra");
        }
    }
}

/// `--dry-run` muestra la orden que ejecutaría una partida de verdad, que antes de armarla siempre deja hecha la
/// copia del jar con el nombre del loader (igual que Electron al preparar): la orden no cambia si todavía falta.
#[test]
fn dry_run_shows_the_command_a_real_launch_would_run() {
    let workspace = Workspace::new();
    let engine = Engine::with_paths(Paths::new(&workspace.0), HandoverArgs::default());
    for (id, version) in [("fabric", "fabric-loader-0.20.1-26.2"), ("forge-viejo", "1.12.2-forge-prueba")] {
        let with_copy = engine.dry_run(id).unwrap().redacted_args();
        let jar = engine.paths().version_jar(version);
        assert!(with_copy.iter().any(|arg| arg.ends_with(&*jar.to_string_lossy())), "{id}: el classpath termina en la copia del loader");
        fs::remove_file(&jar).unwrap();
        assert_eq!(engine.dry_run(id).unwrap().redacted_args(), with_copy, "{id}: sin la copia en disco la orden es la misma");
    }
}

#[test]
fn dry_run_writes_nothing() {
    let workspace = Workspace::new();
    let before = list_tree(&workspace.0);
    let engine = Engine::with_paths(Paths::new(&workspace.0), HandoverArgs::default());
    for id in ["fabric", "forge-viejo", "neoforge"] {
        engine.dry_run(id).unwrap();
    }
    engine.doctor(None);
    drop(engine);
    assert_eq!(list_tree(&workspace.0), before, "ni natives/, ni marcadores, ni launchmode.json cambian");
}

/// Rutas, tamaños y fechas de todo lo que hay bajo `dir`, en orden.
fn list_tree(dir: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                pending.push(entry.path());
            }
            out.push((entry.path(), if meta.is_dir() { 0 } else { meta.len() }, meta.modified().unwrap()));
        }
    }
    out.sort();
    out
}
