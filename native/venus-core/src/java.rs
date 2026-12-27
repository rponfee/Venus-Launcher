//! Elección del Java con el que se lanza una instancia, usando solo lo que ya está instalado.
//! Fuente: src/main/core/java.js (tabla de componentes: 18-29; compatibleMajors: 75-78; findJava: 103-130;
//! runVersion: 140-150; findCompatibleInstalled: 273-285; ensureRuntime: 363-381; listInstalledRuntimes: 404-423;
//! detectSystemJava: 426-460), `resolveJava` de src/main/core/instances.js:449-460, `gameArch` de
//! src/main/core/platform.js:59-62 y docs/contrato/java.md.
//!
//! El MVP no instala ni actualiza runtimes: si no hay ninguno que sirva, `Err(JavaMissing)` (se resuelve abriendo
//! la instancia una vez en el modo Calidad). Nunca se escribe en `runtime/` ni en `prepared.json`.
//!
//! Donde Electron ejecuta `java -version` para validar un runtime, acá primero se lee el archivo `release` que
//! trae todo JDK junto a `bin/` (o el `major` del marcador): el proceso solo se lanza si no hay otra forma de saber
//! la versión, que es el caso de un Java elegido a mano.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::instances;
use crate::jsonio;
use crate::model::{display_path, now_ms, Error, ErrorCode, Host, Instance, JavaRuntime, JavaSource, ResolvedVersion, Result};
use crate::osproc;
use crate::paths::{valid_segment, Paths};

/// Nombre del marcador de un runtime instalado por Venus: `runtime/<componente>/.venus-runtime.json` =
/// `{source, component, major, arch, installed}` (java.js:326).
pub const RUNTIME_MARKER: &str = ".venus-runtime.json";

/// Segundos que se espera a `java -version` (java.js:142).
pub const VERSION_TIMEOUT_SECS: u64 = 15;

/// Rutas del ejecutable dentro de un runtime, en orden (java.js:103): Mojang en Linux y Windows, Mojang en macOS
/// y Adoptium en macOS.
const JAVA_CANDIDATES: [&str; 3] = ["bin/java", "jre.bundle/Contents/Home/bin/java", "Contents/Home/bin/java"];

/// Ejecutable con el que se lanza el juego: sin consola en Windows (java.js:107-110).
const GAME_EXE: &str = if cfg!(windows) { "javaw.exe" } else { "java" };

/// Carpetas de proveedores de Java dentro de Program Files (java.js:431).
const WINDOWS_VENDORS: [&str; 9] = ["Java", "Eclipse Adoptium", "Eclipse Foundation", "Microsoft", "Zulu", "BellSoft", "Amazon Corretto", "Semeru", "GraalVM"];

/// Lo máximo que se guarda de cada salida de `java -version` (el `maxBuffer` por defecto de `execFile`).
const VERSION_OUTPUT_LIMIT: u64 = 1024 * 1024;

/// Lo máximo que se lee de un archivo `release` (los reales rondan 1 KB).
const RELEASE_READ_LIMIT: u64 = 64 * 1024;

/// Cada cuánto se mira si `java -version` ya terminó, una vez que cerró sus salidas.
const EXIT_POLL: Duration = Duration::from_millis(2);

/// Espera de la salida parcial de un `java -version` que hubo que matar por tiempo.
const PARTIAL_OUTPUT_GRACE: Duration = Duration::from_millis(200);

/// Versión mayor de cada componente de Mojang (java.js:18-26).
pub fn component_major(component: &str) -> Option<u32> {
    match component {
        "jre-legacy" => Some(8),
        "java-runtime-alpha" => Some(16),
        "java-runtime-beta" | "java-runtime-gamma" | "java-runtime-gamma-snapshot" => Some(17),
        "java-runtime-delta" => Some(21),
        "java-runtime-epsilon" => Some(25),
        _ => None,
    }
}

/// Versiones con las que corre cada requerimiento: 16 acepta 16 o 17; el resto, exacta (java.js:75-78).
pub fn compatible_majors(required: u32) -> Vec<u32> {
    if required == 16 {
        vec![16, 17]
    } else {
        vec![required]
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ejecutable
// ---------------------------------------------------------------------------------------------------------------

/// Primer candidato de [`JAVA_CANDIDATES`] que existe directamente bajo `base`.
fn executable_in(base: &Path) -> Option<PathBuf> {
    JAVA_CANDIDATES.iter().find_map(|candidate| {
        let mut path = base.to_path_buf();
        path.extend(candidate.split('/'));
        path.set_file_name(GAME_EXE);
        path.exists().then_some(path)
    })
}

/// Subcarpetas directas de `dir` (nombre y ruta), ordenadas por nombre. Un enlace simbólico no cuenta como
/// carpeta, igual que `Dirent.isDirectory()`.
fn subdirectories(dir: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut found: Vec<(String, PathBuf)> = fs::read_dir(dir)?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path()))
        .collect();
    found.sort();
    Ok(found)
}

/// `findJava` sin errores: `None` si la carpeta no tiene ejecutable o no se puede leer.
fn executable_under(dir: &Path) -> Option<PathBuf> {
    executable_in(dir).or_else(|| subdirectories(dir).ok()?.iter().find_map(|(_, sub)| executable_in(sub)))
}

/// Busca el ejecutable dentro de una carpeta de runtime (`findJava`): candidatos `bin/java`,
/// `jre.bundle/Contents/Home/bin/java`, `Contents/Home/bin/java`; primero en `dir` y después en cada subcarpeta
/// directa. En Windows el nombre es `javaw.exe`. `Ok(None)` si no hay.
pub fn find_executable(dir: &Path) -> Result<Option<PathBuf>> {
    Ok(executable_under(dir))
}

// ---------------------------------------------------------------------------------------------------------------
// Versión de un ejecutable
// ---------------------------------------------------------------------------------------------------------------

/// `parseInt(texto, 10)` de JavaScript para números sin signo: los dígitos del principio, o `None`.
fn leading_int(text: &str) -> Option<u32> {
    let text = text.trim_start();
    let text = text.strip_prefix('+').unwrap_or(text);
    let digits = text.find(|c: char| !c.is_ascii_digit()).map_or(text, |end| &text[..end]);
    digits.parse().ok()
}

/// Versión mayor de un texto de versión (java.js:147): el segundo número si empieza con `1.` (`1.8.0_392` → 8),
/// si no el primero (`25.0.5` → 25). `None` si no hay número o es 0.
fn major_of(version: &str) -> Option<u32> {
    let number = match version.strip_prefix("1.") {
        Some(rest) => rest.split('.').next().unwrap_or_default(),
        None => version,
    };
    leading_int(number).filter(|major| *major > 0)
}

/// Busca `version "X"` en la salida de `java -version` (java.js:144). Devuelve el texto y, si se entiende, la
/// versión mayor.
fn parse_version_output(output: &str) -> Option<(String, Option<u32>)> {
    const NEEDLE: &str = "version \"";
    let mut rest = output;
    while let Some(start) = rest.find(NEEDLE) {
        let after = &rest[start + NEEDLE.len()..];
        match after.find('"') {
            Some(end) if end > 0 => return Some((after[..end].to_string(), major_of(&after[..end]))),
            Some(_) => rest = after,
            None => return None,
        }
    }
    None
}

/// `JAVA_VERSION="..."` del archivo `release` del JDK al que pertenece `exe` (`<home>/bin/java` →
/// `<home>/release`): texto de versión y versión mayor, sin lanzar ningún proceso.
fn release_version(exe: &Path) -> Option<(String, u32)> {
    let home = exe.parent()?.parent()?;
    let mut text = String::new();
    File::open(home.join("release")).ok()?.take(RELEASE_READ_LIMIT).read_to_string(&mut text).ok()?;
    text.lines().find_map(|line| {
        let version = line.trim().strip_prefix("JAVA_VERSION=")?.trim().trim_matches('"');
        Some((version.to_string(), major_of(version)?))
    })
}

/// `javaw.exe` → `java.exe` al final del nombre, sin distinguir mayúsculas (`toConsoleJava`, java.js:132-135).
fn console_name(file_name: &str) -> Option<String> {
    const WINDOWED: &str = "javaw.exe";
    let cut = file_name.len().checked_sub(WINDOWED.len())?;
    file_name.get(cut..)?.eq_ignore_ascii_case(WINDOWED).then(|| format!("{}java.exe", &file_name[..cut]))
}

/// Ejecutable al que se le pregunta la versión: en Windows el de consola, porque `javaw.exe` no escribe nada.
fn console_java(java: &Path) -> PathBuf {
    if cfg!(windows) {
        if let Some(name) = java.file_name().and_then(|name| name.to_str()).and_then(console_name) {
            return java.with_file_name(name);
        }
    }
    java.to_path_buf()
}

/// Aísla el proceso de `-version`: grupo propio, para poder cerrarlo entero si se cuelga.
#[cfg(not(windows))]
fn isolate(command: &mut Command) {
    osproc::new_group(command);
}

/// Aísla el proceso de `-version`: sin ventana de consola (`windowsHide` de java.js:142).
#[cfg(windows)]
fn isolate(command: &mut Command) {
    osproc::no_console(command);
}

/// Mata el proceso de `-version` y lo que haya lanzado.
fn kill_tree(child: &mut Child) {
    #[cfg(not(windows))]
    osproc::signal_group(child.id(), true);
    let _ = child.kill();
}

/// Lee una salida del proceso en otro hilo y la manda por el canal al llegar al final o al límite. Al soltar el
/// extremo de lectura, un proceso que siga escribiendo recibe un error en vez de quedar bloqueado. Devuelve
/// cuántas salidas quedaron pendientes de llegar por el canal.
fn collect_output(pipe: Option<impl Read + Send + 'static>, index: usize, sender: &mpsc::Sender<(usize, Vec<u8>)>) -> usize {
    let Some(pipe) = pipe else {
        return 0;
    };
    let sender = sender.clone();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.take(VERSION_OUTPUT_LIMIT).read_to_end(&mut bytes);
        let _ = sender.send((index, bytes));
    });
    1
}

fn probe_with_timeout(java: &Path, timeout: Duration) -> Result<(String, u32)> {
    let exe = console_java(java);
    let broken = |why: &str| Error::new(ErrorCode::JavaBroken, format!("El Java de {} {why}.", exe.display())).with_detail(display_path(&exe));

    let mut command = Command::new(&exe);
    command.arg("-version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    osproc::clean_env(&mut command);
    isolate(&mut command);
    let mut child = command.spawn().map_err(|_| broken("no se pudo iniciar"))?;

    let (sender, receiver) = mpsc::channel();
    let mut pending = collect_output(child.stdout.take(), 0, &sender) + collect_output(child.stderr.take(), 1, &sender);
    drop(sender);
    let mut output = [Vec::new(), Vec::new()];
    let deadline = Instant::now() + timeout;

    // Las dos salidas se cierran cuando el proceso termina: no hace falta sondear mientras escribe.
    while pending > 0 {
        let Ok((index, bytes)) = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
            break;
        };
        output[index] = bytes;
        pending -= 1;
    }
    let exited = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < deadline => thread::sleep(EXIT_POLL),
            _ => break false,
        }
    };
    if !exited {
        kill_tree(&mut child);
        let _ = child.wait();
        // Lo que alcanzó a escribir antes de colgarse también cuenta: `execFile` entrega la salida parcial.
        while pending > 0 {
            let Ok((index, bytes)) = receiver.recv_timeout(PARTIAL_OUTPUT_GRACE) else {
                break;
            };
            output[index] = bytes;
            pending -= 1;
        }
    }

    let text = format!("{}{}", String::from_utf8_lossy(&output[0]), String::from_utf8_lossy(&output[1]));
    let (version, major) = parse_version_output(&text).ok_or_else(|| broken(if exited { "no informó su versión" } else { "no respondió a tiempo" }))?;
    let major = major.ok_or_else(|| broken("informó una versión que no se entiende"))?;
    Ok((version, major))
}

/// Ejecuta `<java> -version` (en Windows, `java.exe` en lugar de `javaw.exe`) con un límite de
/// [`VERSION_TIMEOUT_SECS`] y devuelve `(texto de versión, versión mayor)`: busca `version "X"` en la salida
/// (stdout + stderr); la mayor es el segundo número si empieza con `1.` (`1.8.0_x` → 8), si no el primero.
/// `Err(JavaBroken)` si no arranca, no responde a tiempo o no informa la versión.
pub fn probe_version(java: &Path) -> Result<(String, u32)> {
    probe_with_timeout(java, Duration::from_secs(VERSION_TIMEOUT_SECS))
}

// ---------------------------------------------------------------------------------------------------------------
// Runtimes de Venus
// ---------------------------------------------------------------------------------------------------------------

/// Marcador de un runtime (`{source, component, major, arch, installed}`), si existe y es un objeto.
fn read_marker(dir: &Path) -> Option<Value> {
    jsonio::read_opt(&dir.join(RUNTIME_MARKER)).ok().flatten().filter(Value::is_object)
}

fn marker_major(marker: &Value) -> Option<u32> {
    marker.get("major").and_then(Value::as_u64).and_then(|major| u32::try_from(major).ok()).filter(|major| *major > 0)
}

/// Carpetas que deja una instalación a medias o un reemplazo: `<dir>.partial` y `<dir>.old-<n>` (java.js:414).
fn is_leftover_dir(name: &str) -> bool {
    name.ends_with(".partial") || name.rsplit_once(".old-").is_some_and(|(_, stamp)| !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()))
}

/// Un runtime de `runtime/` con lo que hace falta para elegirlo como respaldo.
struct Installed {
    /// `major` es la versión nominal: la del marcador o la de la tabla de componentes.
    runtime: JavaRuntime,
    dir: PathBuf,
    /// Arquitectura con los nombres de Node; `None` = la del launcher.
    arch: Option<String>,
}

/// `listInstalledRuntimes`, ordenado por nombre de carpeta.
fn scan_runtimes(paths: &Paths) -> io::Result<Vec<Installed>> {
    let mut found = Vec::new();
    for (name, dir) in subdirectories(&paths.runtime())? {
        if is_leftover_dir(&name) {
            continue;
        }
        let Some(path) = executable_under(&dir) else {
            continue;
        };
        let marker = read_marker(&dir);
        let other_arch = name.strip_suffix("-x64");
        let release = release_version(&path);
        let major = marker.as_ref().and_then(marker_major).or_else(|| component_major(other_arch.unwrap_or(&name))).or(release.as_ref().map(|(_, major)| *major));
        let arch = marker.as_ref().and_then(|m| m.get("arch")).and_then(Value::as_str).filter(|a| !a.is_empty()).map(str::to_string).or_else(|| other_arch.map(|_| "x64".to_string()));
        let runtime = JavaRuntime { path, major, version: release.map(|(version, _)| version), source: JavaSource::VenusRuntime, component: Some(name) };
        found.push(Installed { runtime, dir, arch });
    }
    Ok(found)
}

/// Runtimes de `runtime/` (`listInstalledRuntimes`): carpetas que no terminan en `.partial` ni `.old-<n>`, con
/// ejecutable. `major` = el del marcador, o el de la tabla por el nombre de la carpeta (sin el sufijo `-x64`), o
/// el del archivo `release`; `version` = la del archivo `release`; `component` = nombre de la carpeta;
/// `source = JavaSource::VenusRuntime`. Sin carpeta `runtime/` la lista queda vacía.
pub fn installed_runtimes(paths: &Paths) -> Result<Vec<JavaRuntime>> {
    match scan_runtimes(paths) {
        Ok(found) => Ok(found.into_iter().map(|installed| installed.runtime).collect()),
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(Vec::new()),
        Err(err) => Err(Error::io(format!("leer {}", paths.runtime().display()), &err)),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Elección
// ---------------------------------------------------------------------------------------------------------------

/// Versión real de un ejecutable gastando lo menos posible: el archivo `release`, después el `major` del marcador
/// del runtime al que pertenece y recién al final `java -version`. `(None, None)` si no se pudo averiguar.
fn known_version(exe: &Path, runtime_dir: Option<&Path>) -> (Option<String>, Option<u32>) {
    if let Some((version, major)) = release_version(exe) {
        return (Some(version), Some(major));
    }
    if let Some(major) = runtime_dir.and_then(read_marker).as_ref().and_then(marker_major) {
        return (None, Some(major));
    }
    match probe_version(exe) {
        Ok((version, major)) => (Some(version), Some(major)),
        Err(_) => (None, None),
    }
}

/// Arquitectura que la partida necesita cuando no es la del launcher (`gameArch`, platform.js:59-62): en Apple
/// Silicon, una versión sin nativos arm64 corre con el Java x64 y Rosetta 2. En el resto, `None`.
fn foreign_arch(resolved: &ResolvedVersion, host: &Host) -> Option<&'static str> {
    let apple_silicon = host.os_name == "osx" && host.arch == "arm64";
    (apple_silicon && !resolved.has_arm64_mac_natives).then_some("x64")
}

/// Carpeta de `runtime/` a la que pertenece un ejecutable, si está ahí adentro.
fn runtime_dir_of(paths: &Paths, exe: &Path) -> Option<PathBuf> {
    let runtime = paths.runtime();
    let first = exe.strip_prefix(&runtime).ok()?.components().next()?;
    Some(runtime.join(first))
}

/// Paso 2: el Java que Electron dejó anotado en el marcador de arranque rápido (instances.js:455-456).
fn from_prepared(paths: &Paths, instance: &Instance, resolved: &ResolvedVersion, component: &str, want: Option<&str>) -> Option<JavaRuntime> {
    let version_id = instance.version_id.as_deref()?;
    let marker = instances::read_prepared(paths, &instance.id)?;
    // Electron solo reutiliza el marcador en un arranque rápido: vigente y con el mismo hash de la versión.
    if !marker.is_fresh(version_id, now_ms()) || marker.hash != resolved.hash {
        return None;
    }
    if marker.java_component.as_deref() != Some(component) || marker.java_arch.as_deref() != want {
        return None;
    }
    let path = PathBuf::from(marker.java_path?);
    if !path.exists() {
        return None;
    }
    let (version, major) = known_version(&path, runtime_dir_of(paths, &path).as_deref());
    Some(JavaRuntime { path, major, version, source: JavaSource::PreparedMarker, component: Some(component.to_string()) })
}

/// Paso 3: `runtime/<componente>` con marcador, ejecutable y una versión compatible (java.js:368-369, 378-381).
fn from_own_runtime(dir: &Path, component: &str, majors: &[u32]) -> Option<JavaRuntime> {
    // Sin marcador Electron lo da por no instalado (java.js:368-369).
    read_marker(dir)?;
    let path = executable_under(dir)?;
    let (version, major) = known_version(&path, Some(dir));
    majors.contains(&major?).then(|| JavaRuntime { path, major, version, source: JavaSource::VenusRuntime, component: Some(component.to_string()) })
}

/// Paso 4a: otro runtime de `runtime/` cuya versión nominal y real sirvan (java.js:275-279); de varios, el de
/// versión más alta.
fn from_other_runtime(paths: &Paths, skip: Option<&Path>, majors: &[u32], want: Option<&str>, host: &Host) -> Option<JavaRuntime> {
    let mut best: Option<JavaRuntime> = None;
    for installed in scan_runtimes(paths).unwrap_or_default() {
        if skip == Some(installed.dir.as_path()) {
            continue;
        }
        if want.is_some_and(|want| installed.arch.as_deref().unwrap_or(&host.arch) != want) {
            continue;
        }
        if !installed.runtime.major.is_some_and(|major| majors.contains(&major)) {
            continue;
        }
        let (version, major) = known_version(&installed.runtime.path, Some(&installed.dir));
        if major.is_some_and(|major| majors.contains(&major)) && major > best.as_ref().and_then(|b| b.major) {
            best = Some(JavaRuntime { major, version, source: JavaSource::Fallback, ..installed.runtime });
        }
    }
    best
}

/// Carpetas donde puede haber un Java del sistema (java.js:428-443): `JAVA_HOME` y las raíces cuyas subcarpetas
/// son instalaciones. `env` devuelve el valor de una variable de entorno, o `None` si falta o está vacía.
fn system_roots(host: &Host, env: &dyn Fn(&str) -> Option<PathBuf>) -> (Option<PathBuf>, Vec<PathBuf>) {
    let mut roots = Vec::new();
    match host.os_name.as_str() {
        "windows" => {
            for base in ["ProgramFiles", "ProgramFiles(x86)"].into_iter().filter_map(env) {
                roots.extend(WINDOWS_VENDORS.iter().map(|vendor| base.join(vendor)));
            }
        }
        "osx" => {
            roots.push(PathBuf::from("/Library/Java/JavaVirtualMachines"));
            if let Some(home) = env("HOME") {
                roots.push(home.join("Library").join("Java").join("JavaVirtualMachines"));
            }
        }
        _ => roots.extend(["/usr/lib/jvm", "/opt/java"].map(PathBuf::from)),
    }
    if let Some(home) = env("USERPROFILE").or_else(|| env("HOME")) {
        roots.push(home.join(".jdks"));
    }
    (env("JAVA_HOME"), roots)
}

/// Carpetas candidatas a tener un Java del sistema, en el orden de `detectSystemJava`: `JAVA_HOME` y después las
/// subcarpetas de cada raíz.
fn system_java_homes(host: &Host) -> Vec<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let (java_home, roots) = system_roots(host, &env);
    let mut homes: Vec<PathBuf> = java_home.into_iter().collect();
    for root in roots {
        homes.extend(subdirectories(&root).unwrap_or_default().into_iter().map(|(_, dir)| dir));
    }
    homes
}

/// Paso 4b: un Java del sistema con versión compatible, el de versión más alta (java.js:281-283, 451-459).
fn from_system(homes: &[PathBuf], majors: &[u32]) -> Option<JavaRuntime> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for home in homes {
        let Some(path) = executable_under(home) else {
            continue;
        };
        if !seen.insert(path.to_string_lossy().to_lowercase()) {
            continue;
        }
        let (version, major) = known_version(&path, None);
        if major.is_some() {
            found.push(JavaRuntime { path, major, version, source: JavaSource::Fallback, component: None });
        }
    }
    // Orden estable: entre dos de la misma versión gana el que apareció primero.
    found.sort_by_key(|java| std::cmp::Reverse(java.major));
    found.into_iter().find(|java| java.major.is_some_and(|major| majors.contains(&major)))
}

/// [`pick`] con las carpetas del Java del sistema inyectables (solo se piden si hace falta llegar a ellas).
fn pick_with(paths: &Paths, instance: &Instance, resolved: &ResolvedVersion, host: &Host, system_homes: &dyn Fn() -> Vec<PathBuf>) -> Result<JavaRuntime> {
    let custom = Path::new(&instance.java.path);
    if !instance.java.path.is_empty() && custom.exists() {
        let (version, major) = match probe_version(custom) {
            Ok((version, major)) => (Some(version), Some(major)),
            Err(_) => (None, None),
        };
        return Ok(JavaRuntime { path: custom.to_path_buf(), major, version, source: JavaSource::InstancePath, component: None });
    }

    let component = if resolved.java.component.is_empty() { "jre-legacy" } else { resolved.java.component.as_str() };
    let required = if resolved.java.major > 0 { resolved.java.major } else { component_major(component).unwrap_or(8) };
    let majors = compatible_majors(required);
    let want = foreign_arch(resolved, host);

    if let Some(java) = from_prepared(paths, instance, resolved, component, want) {
        return Ok(java);
    }

    // El componente sale de un JSON de versión: solo se usa como nombre de carpeta si es un segmento seguro.
    let own_dir = valid_segment(component).then(|| paths.runtime().join(want.map_or_else(|| component.to_string(), |arch| format!("{component}-{arch}"))));
    if let Some(java) = own_dir.as_deref().and_then(|dir| from_own_runtime(dir, component, &majors)) {
        return Ok(java);
    }

    if let Some(java) = from_other_runtime(paths, own_dir.as_deref(), &majors, want, host) {
        return Ok(java);
    }
    // De un Java del sistema no se sabe la arquitectura: no sirve cuando la partida pide otra (java.js:280).
    if want.is_none() {
        if let Some(java) = from_system(&system_homes(), &majors) {
            return Ok(java);
        }
    }

    Err(Error::new(ErrorCode::JavaMissing, format!("No hay un Java {required} instalado para esta versión. Abrí la instancia una vez en el modo Calidad para que lo instale.")).with_detail(component))
}

/// Elige el Java de una partida, en este orden (resolveJava + docs/contrato/java.md §9):
/// 1. `instance.java.path` no vacío y existente → se usa tal cual, sin validar la versión (`InstancePath`).
///    Su `major` sale de [`probe_version`]; si falla queda `None` (los presets de GC no se filtran) en vez de error.
///    Si la ruta no existe se sigue en silencio.
/// 2. Marcador de arranque rápido (`instances::read_prepared`): si es vigente (`PreparedMarker::is_fresh` con el
///    `versionId` de la instancia), su `hash` es `resolved.hash`, su `java_component` es `resolved.java.component`,
///    su `java_arch` es la que pide la partida (`None` salvo en Apple Silicon) y `java_path` existe → ese
///    (`PreparedMarker`), sin validar la versión.
/// 3. `runtime/<resolved.java.component>` con [`RUNTIME_MARKER`], ejecutable y una versión compatible
///    ([`compatible_majors`] de `resolved.java.major`) (`VenusRuntime`).
/// 4. Otro runtime de `runtime/` con versión compatible o un Java del sistema compatible (`JAVA_HOME`,
///    `/usr/lib/jvm`, `/opt/java`, `~/.jdks`; en macOS `JavaVirtualMachines`; en Windows los proveedores de
///    Program Files), el de versión más alta; los de `runtime/` van primero (`Fallback`).
/// 5. `Err(JavaMissing)` con el componente en `detail`.
///
/// Para los pasos 2-4 la versión mayor se averigua sin lanzar un proceso cuando se puede: `JAVA_VERSION="..."` del
/// archivo `release` junto a `bin/`, o el `major` del marcador del runtime; si no, [`probe_version`].
/// En Apple Silicon una versión sin nativos arm64 necesita el runtime `<componente>-x64` (platform.js:59-62,
/// java.js:54-56) u otro de `runtime/` de arquitectura x64: si no está, `Err(JavaMissing)`.
pub fn pick(paths: &Paths, instance: &Instance, resolved: &ResolvedVersion, host: &Host) -> Result<JavaRuntime> {
    pick_with(paths, instance, resolved, host, &|| system_java_homes(host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{JavaPrefs, JavaRequirement};
    use crate::testutil::TempDir;
    use serde_json::json;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    const VERSION_ID: &str = "fabric-loader-0.20.1-26.2";
    const INSTANCE_ID: &str = "fabric-26.2";

    fn host(os: &str, arch: &str) -> Host {
        Host { os_name: os.into(), arch: arch.into(), os_version: "6.0.0".into() }
    }

    fn linux() -> Host {
        host("linux", "x64")
    }

    fn resolved(component: &str, major: u32) -> ResolvedVersion {
        ResolvedVersion {
            id: VERSION_ID.into(),
            root_id: "26.2".into(),
            chain: vec![VERSION_ID.into(), "26.2".into()],
            version_type: Some("release".into()),
            main_class: "net.fabricmc.loader.impl.launch.knot.KnotClient".into(),
            minecraft_arguments: None,
            jvm_arguments: Vec::new(),
            game_arguments: Vec::new(),
            default_user_jvm: None,
            libraries: Vec::new(),
            asset_index: None,
            assets: None,
            java: JavaRequirement { component: component.into(), major },
            logging: None,
            client_download: None,
            hash: HASH.into(),
            has_arm64_mac_natives: false,
        }
    }

    fn instance(java_path: &str) -> Instance {
        Instance {
            id: INSTANCE_ID.into(),
            version_id: Some(VERSION_ID.into()),
            installed: true,
            java: JavaPrefs { path: java_path.into(), ..JavaPrefs::default() },
            ..Instance::default()
        }
    }

    /// Crea `<home>/bin/java` vacío y sin permiso de ejecución (si se intentara lanzarlo, fallaría) y,
    /// opcionalmente, el archivo `release` con esa versión.
    fn java_home(home: &Path, release: Option<&str>) -> PathBuf {
        let exe = home.join("bin").join(GAME_EXE);
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, "").unwrap();
        if let Some(version) = release {
            fs::write(home.join("release"), format!("IMPLEMENTOR=\"Prueba\"\nJAVA_VERSION=\"{version}\"\nOS_ARCH=\"x86_64\"\n")).unwrap();
        }
        exe
    }

    /// Runtime de Venus de mentira en `runtime/<name>`, con o sin marcador y archivo `release`.
    fn runtime(paths: &Paths, name: &str, marker: Option<Value>, release: Option<&str>) -> PathBuf {
        let dir = paths.runtime().join(name);
        let exe = java_home(&dir, release);
        if let Some(marker) = marker {
            fs::write(dir.join(RUNTIME_MARKER), marker.to_string()).unwrap();
        }
        exe
    }

    fn marker(component: &str, major: u32) -> Value {
        json!({"source": "mojang:0.0.0-prueba", "component": component, "major": major, "arch": "x64", "installed": 1_700_000_000_000i64})
    }

    fn write_prepared(paths: &Paths, value: &Value) {
        let file = paths.prepared_marker(INSTANCE_ID);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, value.to_string()).unwrap();
    }

    fn prepared(java_path: &Path, component: &str) -> Value {
        json!({"v": 1, "versionId": VERSION_ID, "hash": HASH, "verifiedAt": now_ms() - 60_000, "javaPath": java_path, "javaComponent": component, "javaArch": null})
    }

    fn no_system() -> Vec<PathBuf> {
        Vec::new()
    }

    /// Todas las rutas bajo `root` con su tamaño, para comprobar que una operación no escribió nada.
    fn snapshot(root: &Path) -> Vec<(PathBuf, u64)> {
        let mut found = Vec::new();
        let mut queue = vec![root.to_path_buf()];
        while let Some(dir) = queue.pop() {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                let meta = entry.metadata().unwrap();
                if meta.is_dir() {
                    queue.push(entry.path());
                }
                found.push((entry.path(), if meta.is_dir() { 0 } else { meta.len() }));
            }
        }
        found.sort();
        found
    }

    #[test]
    fn component_table_and_compatibility() {
        assert_eq!(component_major("jre-legacy"), Some(8));
        assert_eq!(component_major("java-runtime-alpha"), Some(16));
        assert_eq!(component_major("java-runtime-gamma-snapshot"), Some(17));
        assert_eq!(component_major("java-runtime-delta"), Some(21));
        assert_eq!(component_major("java-runtime-epsilon"), Some(25));
        assert_eq!(component_major("java-runtime-zeta"), None);
        assert_eq!(compatible_majors(16), vec![16, 17]);
        assert_eq!(compatible_majors(17), vec![17]);
        assert_eq!(compatible_majors(8), vec![8]);
    }

    #[test]
    fn version_text_gives_the_major_like_parse_int() {
        assert_eq!(major_of("1.8.0_392"), Some(8));
        assert_eq!(major_of("25.0.5.1"), Some(25));
        assert_eq!(major_of("21"), Some(21));
        assert_eq!(major_of("17-ea"), Some(17));
        assert_eq!(major_of("9.0.4"), Some(9));
        assert_eq!(major_of("1."), None);
        assert_eq!(major_of("ea"), None);
        assert_eq!(major_of(""), None);
    }

    #[test]
    fn version_output_is_searched_for_the_quoted_version() {
        let openjdk = "openjdk version \"21.0.3\" 2024-04-16 LTS\nOpenJDK Runtime Environment Temurin-21.0.3+9 (build 21.0.3+9-LTS)\n";
        assert_eq!(parse_version_output(openjdk), Some(("21.0.3".into(), Some(21))));
        assert_eq!(parse_version_output("java version \"1.8.0_392\"\n"), Some(("1.8.0_392".into(), Some(8))));
        assert_eq!(parse_version_output("Picked up _JAVA_OPTIONS: -Dx=1\nopenjdk version \"17.0.9\"\n"), Some(("17.0.9".into(), Some(17))));
        assert_eq!(parse_version_output("version \"\" y después version \"25\""), Some(("25".into(), Some(25))), "una versión vacía no cuenta");
        assert_eq!(parse_version_output("version \"rara\""), Some(("rara".into(), None)));
        assert_eq!(parse_version_output("bash: java: command not found"), None);
        assert_eq!(parse_version_output("version \"sin cerrar"), None);
    }

    #[test]
    fn release_file_gives_the_version_without_running_java() {
        let tmp = TempDir::new("java-release");
        let modern = java_home(&tmp.path().join("moderno"), Some("25.0.5.1"));
        assert_eq!(release_version(&modern), Some(("25.0.5.1".into(), 25)));
        let legacy = java_home(&tmp.path().join("viejo"), Some("1.8.0_392"));
        assert_eq!(release_version(&legacy), Some(("1.8.0_392".into(), 8)));
        let bare = java_home(&tmp.path().join("pelado"), None);
        assert_eq!(release_version(&bare), None);
        let odd = java_home(&tmp.path().join("raro"), Some("desconocida"));
        assert_eq!(release_version(&odd), None, "una versión que no se entiende no sirve");
    }

    #[test]
    fn console_executable_name_for_windows() {
        assert_eq!(console_name("javaw.exe").as_deref(), Some("java.exe"));
        assert_eq!(console_name("JAVAW.EXE").as_deref(), Some("java.exe"));
        assert_eq!(console_name("java.exe"), None);
        assert_eq!(console_name("java"), None);
        assert_eq!(console_name("w.exe"), None);
    }

    #[test]
    fn leftover_runtime_folders_are_recognised() {
        assert!(is_leftover_dir("java-runtime-delta.partial"));
        assert!(is_leftover_dir("java-runtime-delta.old-1700000000000"));
        assert!(!is_leftover_dir("java-runtime-delta"));
        assert!(!is_leftover_dir("java-runtime-delta.old-"));
        assert!(!is_leftover_dir("java-runtime-delta.old-12a"));
        assert!(!is_leftover_dir("java-runtime-delta.partial.bak"));
    }

    #[test]
    fn executable_is_found_in_the_known_layouts() {
        let tmp = TempDir::new("java-find");
        let root = tmp.path();

        let mojang = java_home(&root.join("mojang"), None);
        assert_eq!(find_executable(&root.join("mojang")).unwrap(), Some(mojang));

        let mac = java_home(&root.join("mac").join("jre.bundle").join("Contents").join("Home"), None);
        assert_eq!(find_executable(&root.join("mac")).unwrap(), Some(mac));

        let adoptium = java_home(&root.join("adoptium").join("jdk-21.0.3+9-jre"), None);
        assert_eq!(find_executable(&root.join("adoptium")).unwrap(), Some(adoptium));

        let adoptium_mac = java_home(&root.join("adoptium-mac").join("jdk-21.0.3+9-jre").join("Contents").join("Home"), None);
        assert_eq!(find_executable(&root.join("adoptium-mac")).unwrap(), Some(adoptium_mac));

        java_home(&root.join("hondo").join("a").join("b"), None);
        assert_eq!(find_executable(&root.join("hondo")).unwrap(), None, "solo se baja un nivel");

        fs::create_dir_all(root.join("vacio")).unwrap();
        assert_eq!(find_executable(&root.join("vacio")).unwrap(), None);
        assert_eq!(find_executable(&root.join("no-existe")).unwrap(), None);
    }

    #[test]
    fn executable_in_the_folder_wins_over_subfolders_and_order_is_stable() {
        let tmp = TempDir::new("java-find-order");
        let root = tmp.path();
        java_home(&root.join("b-sub"), None);
        let first = java_home(&root.join("a-sub"), None);
        assert_eq!(find_executable(root).unwrap(), Some(first), "entre subcarpetas, la primera por nombre");
        let direct = java_home(root, None);
        assert_eq!(find_executable(root).unwrap(), Some(direct));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_subfolders_are_not_searched() {
        let tmp = TempDir::new("java-find-link");
        java_home(&tmp.path().join("fuera").join("jdk"), None);
        let runtime = tmp.path().join("runtime");
        fs::create_dir_all(&runtime).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("fuera").join("jdk"), runtime.join("enlace")).unwrap();
        assert_eq!(find_executable(&runtime).unwrap(), None);
    }

    #[test]
    fn installed_runtimes_lists_what_electron_lists() {
        let tmp = TempDir::new("java-list");
        let paths = Paths::new(tmp.path());
        let epsilon = runtime(&paths, "java-runtime-epsilon", Some(marker("java-runtime-epsilon", 25)), Some("25.0.5.1"));
        runtime(&paths, "jre-legacy", None, None);
        runtime(&paths, "jre-legacy-x64", None, None);
        runtime(&paths, "java-runtime-alpha", Some(json!({"source": "adoptium:17", "component": "java-runtime-alpha", "major": 16})), Some("17.0.9"));
        runtime(&paths, "java-propio", None, Some("11.0.2"));
        runtime(&paths, "java-misterio", None, None);
        runtime(&paths, "java-runtime-delta.partial", Some(marker("java-runtime-delta", 21)), Some("21.0.3"));
        runtime(&paths, "java-runtime-delta.old-1700000000000", Some(marker("java-runtime-delta", 21)), Some("21.0.3"));
        fs::create_dir_all(paths.runtime().join("java-runtime-gamma").join("lib")).unwrap();
        fs::write(paths.runtime().join("suelto.txt"), "x").unwrap();

        let list = installed_runtimes(&paths).unwrap();
        let summary: Vec<(&str, Option<u32>, Option<&str>)> = list.iter().map(|j| (j.component.as_deref().unwrap(), j.major, j.version.as_deref())).collect();
        assert_eq!(
            summary,
            vec![
                ("java-misterio", None, None),
                ("java-propio", Some(11), Some("11.0.2")),
                ("java-runtime-alpha", Some(16), Some("17.0.9")),
                ("java-runtime-epsilon", Some(25), Some("25.0.5.1")),
                ("jre-legacy", Some(8), None),
                ("jre-legacy-x64", Some(8), None),
            ]
        );
        assert!(list.iter().all(|j| j.source == JavaSource::VenusRuntime));
        assert_eq!(list[3].path, epsilon);
    }

    #[test]
    fn installed_runtimes_without_runtime_folder_is_empty() {
        let tmp = TempDir::new("java-list-empty");
        assert_eq!(installed_runtimes(&Paths::new(tmp.path())).unwrap(), Vec::new());
        fs::write(tmp.path().join("runtime"), "no es una carpeta").unwrap();
        assert_eq!(installed_runtimes(&Paths::new(tmp.path())).unwrap(), Vec::new());
    }

    #[test]
    fn system_roots_per_platform() {
        let env = |name: &str| match name {
            "HOME" => Some(PathBuf::from("/home/prueba")),
            "JAVA_HOME" => Some(PathBuf::from("/opt/mi-jdk")),
            _ => None,
        };
        let (java_home, roots) = system_roots(&linux(), &env);
        assert_eq!(java_home, Some(PathBuf::from("/opt/mi-jdk")));
        assert_eq!(roots, ["/usr/lib/jvm", "/opt/java", "/home/prueba/.jdks"].map(PathBuf::from));

        let (_, roots) = system_roots(&host("osx", "arm64"), &env);
        assert_eq!(roots, ["/Library/Java/JavaVirtualMachines", "/home/prueba/Library/Java/JavaVirtualMachines", "/home/prueba/.jdks"].map(PathBuf::from));

        let windows_env = |name: &str| match name {
            "ProgramFiles" => Some(PathBuf::from("C:/PF")),
            "ProgramFiles(x86)" => Some(PathBuf::from("C:/PF86")),
            "USERPROFILE" => Some(PathBuf::from("C:/Users/prueba")),
            "HOME" => Some(PathBuf::from("C:/msys/home")),
            _ => None,
        };
        let (java_home, roots) = system_roots(&host("windows", "x64"), &windows_env);
        assert_eq!(java_home, None);
        assert_eq!(roots.len(), 19);
        assert_eq!(roots[0], Path::new("C:/PF").join("Java"));
        assert_eq!(roots[1], Path::new("C:/PF").join("Eclipse Adoptium"));
        assert_eq!(roots[9], Path::new("C:/PF86").join("Java"));
        assert_eq!(roots[18], Path::new("C:/Users/prueba").join(".jdks"), "USERPROFILE manda sobre HOME");

        let (java_home, roots) = system_roots(&linux(), &|_| None);
        assert_eq!(java_home, None);
        assert_eq!(roots, ["/usr/lib/jvm", "/opt/java"].map(PathBuf::from));
    }

    #[test]
    fn pick_uses_the_component_runtime_without_running_or_writing_anything() {
        let tmp = TempDir::new("java-pick-own");
        let paths = Paths::new(tmp.path());
        let exe = runtime(&paths, "java-runtime-epsilon", Some(marker("java-runtime-epsilon", 25)), Some("25.0.5.1"));
        let before = snapshot(tmp.path());

        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-epsilon", 25), &linux(), &no_system).unwrap();
        assert_eq!(java, JavaRuntime { path: exe, major: Some(25), version: Some("25.0.5.1".into()), source: JavaSource::VenusRuntime, component: Some("java-runtime-epsilon".into()) });
        assert_eq!(snapshot(tmp.path()), before, "elegir el Java no escribe en la carpeta de datos");
    }

    #[test]
    fn pick_takes_the_major_from_the_marker_when_there_is_no_release_file() {
        let tmp = TempDir::new("java-pick-marker-major");
        let paths = Paths::new(tmp.path());
        runtime(&paths, "java-runtime-delta", Some(marker("java-runtime-delta", 21)), None);
        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-delta", 21), &linux(), &no_system).unwrap();
        assert_eq!((java.major, java.version, java.source), (Some(21), None, JavaSource::VenusRuntime));
    }

    #[test]
    fn pick_defaults_component_and_major_like_electron() {
        let tmp = TempDir::new("java-pick-defaults");
        let paths = Paths::new(tmp.path());
        let exe = runtime(&paths, "jre-legacy", Some(marker("jre-legacy", 8)), Some("1.8.0_392"));
        let java = pick_with(&paths, &instance(""), &resolved("", 0), &linux(), &no_system).unwrap();
        assert_eq!((java.path, java.major, java.component.as_deref()), (exe, Some(8), Some("jre-legacy")));
    }

    #[test]
    fn missing_instance_path_falls_back_to_automatic() {
        let tmp = TempDir::new("java-pick-custom-missing");
        let paths = Paths::new(tmp.path());
        let exe = runtime(&paths, "java-runtime-epsilon", Some(marker("java-runtime-epsilon", 25)), Some("25.0.5.1"));
        let gone = tmp.path().join("no-existe").join("java");
        let java = pick_with(&paths, &instance(&gone.to_string_lossy()), &resolved("java-runtime-epsilon", 25), &linux(), &no_system).unwrap();
        assert_eq!((java.path, java.source), (exe, JavaSource::VenusRuntime));
    }

    #[test]
    fn existing_instance_path_wins_even_if_it_is_not_a_java() {
        let tmp = TempDir::new("java-pick-custom-broken");
        let paths = Paths::new(tmp.path());
        runtime(&paths, "java-runtime-epsilon", Some(marker("java-runtime-epsilon", 25)), Some("25.0.5.1"));
        let custom = java_home(&tmp.path().join("mio"), Some("25.0.5.1"));
        let java = pick_with(&paths, &instance(&custom.to_string_lossy()), &resolved("java-runtime-epsilon", 25), &linux(), &no_system).unwrap();
        assert_eq!(java, JavaRuntime { path: custom, major: None, version: None, source: JavaSource::InstancePath, component: None }, "no arranca: se usa igual, sin versión");
    }

    #[test]
    fn fresh_prepared_marker_is_reused() {
        let tmp = TempDir::new("java-pick-prepared");
        let paths = Paths::new(tmp.path());
        runtime(&paths, "java-runtime-epsilon", Some(marker("java-runtime-epsilon", 25)), Some("25.0.5.1"));
        // Un Java de otra versión en otro lado: el marcador se usa sin validar, como en Electron.
        let cached = java_home(&tmp.path().join("otro-jdk"), Some("21.0.3"));
        write_prepared(&paths, &prepared(&cached, "java-runtime-epsilon"));
        let before = snapshot(tmp.path());

        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-epsilon", 25), &linux(), &no_system).unwrap();
        assert_eq!(java, JavaRuntime { path: cached, major: Some(21), version: Some("21.0.3".into()), source: JavaSource::PreparedMarker, component: Some("java-runtime-epsilon".into()) });
        assert_eq!(snapshot(tmp.path()), before, "el marcador de Electron solo se lee");
    }

    #[test]
    fn prepared_marker_inside_runtime_uses_that_runtime_marker_for_the_major() {
        let tmp = TempDir::new("java-pick-prepared-runtime");
        let paths = Paths::new(tmp.path());
        let exe = runtime(&paths, "java-runtime-delta", Some(marker("java-runtime-delta", 21)), None);
        write_prepared(&paths, &prepared(&exe, "java-runtime-delta"));
        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-delta", 21), &linux(), &no_system).unwrap();
        assert_eq!((java.path, java.major, java.source), (exe, Some(21), JavaSource::PreparedMarker));
    }

    #[test]
    fn prepared_marker_that_does_not_apply_is_ignored() {
        let tmp = TempDir::new("java-pick-prepared-stale");
        let paths = Paths::new(tmp.path());
        let own = runtime(&paths, "java-runtime-epsilon", Some(marker("java-runtime-epsilon", 25)), Some("25.0.5.1"));
        let cached = java_home(&tmp.path().join("otro-jdk"), Some("25.0.1"));
        let good = prepared(&cached, "java-runtime-epsilon");
        let with = |key: &str, value: Value| {
            let mut changed = good.clone();
            changed[key] = value;
            changed
        };
        let cases = [
            ("vencido", with("verifiedAt", json!(now_ms() - 8 * 24 * 60 * 60 * 1000))),
            ("del futuro", with("verifiedAt", json!(now_ms() + 10 * 60 * 1000))),
            ("otra versión", with("versionId", json!("26.1"))),
            ("otro hash", with("hash", json!("ffffffffffffffffffffffffffffffffffffffff"))),
            ("otro componente", with("javaComponent", json!("java-runtime-delta"))),
            ("otra arquitectura", with("javaArch", json!("x64"))),
            ("sin Java anotado", with("javaPath", Value::Null)),
            ("Java borrado", with("javaPath", json!(tmp.path().join("no-existe").join("bin").join("java")))),
            ("otro formato", with("v", json!(2))),
        ];
        for (label, value) in cases {
            write_prepared(&paths, &value);
            let java = pick_with(&paths, &instance(""), &resolved("java-runtime-epsilon", 25), &linux(), &no_system).unwrap();
            assert_eq!((java.path.as_path(), java.source), (own.as_path(), JavaSource::VenusRuntime), "marcador {label}");
        }
        write_prepared(&paths, &good);
        let mut not_installed = instance("");
        not_installed.version_id = None;
        let java = pick_with(&paths, &not_installed, &resolved("java-runtime-epsilon", 25), &linux(), &no_system).unwrap();
        assert_eq!(java.source, JavaSource::VenusRuntime, "sin versionId no hay marcador que valga");
    }

    #[test]
    fn runtime_without_marker_or_executable_counts_as_missing() {
        let tmp = TempDir::new("java-pick-nomarker");
        let paths = Paths::new(tmp.path());
        runtime(&paths, "java-runtime-zeta", None, Some("29.0.1"));
        let err = pick_with(&paths, &instance(""), &resolved("java-runtime-zeta", 29), &linux(), &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing, "sin marcador Electron lo reinstala: acá no se usa");
        assert_eq!(err.detail.as_deref(), Some("java-runtime-zeta"));
        assert!(err.needs_quality());
        assert!(err.message.contains("Java 29"));

        let empty = paths.runtime().join("java-runtime-eta");
        fs::create_dir_all(&empty).unwrap();
        fs::write(empty.join(RUNTIME_MARKER), marker("java-runtime-eta", 33).to_string()).unwrap();
        let err = pick_with(&paths, &instance(""), &resolved("java-runtime-eta", 33), &linux(), &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing, "marcador sin ejecutable");
    }

    #[test]
    fn nothing_installed_is_java_missing() {
        let tmp = TempDir::new("java-pick-nothing");
        let err = pick_with(&Paths::new(tmp.path()), &instance(""), &resolved("java-runtime-delta", 21), &linux(), &no_system).unwrap_err();
        assert_eq!((err.code, err.detail.as_deref()), (ErrorCode::JavaMissing, Some("java-runtime-delta")));
    }

    #[test]
    fn other_venus_runtime_with_compatible_version_is_the_fallback() {
        let tmp = TempDir::new("java-pick-fallback");
        let paths = Paths::new(tmp.path());
        // Minecraft 1.17 pide Java 16 (alpha) y corre con 17.
        runtime(&paths, "java-runtime-delta", Some(marker("java-runtime-delta", 21)), Some("21.0.3"));
        let gamma = runtime(&paths, "java-runtime-gamma", Some(marker("java-runtime-gamma", 17)), Some("17.0.9"));
        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-alpha", 16), &linux(), &no_system).unwrap();
        assert_eq!(java, JavaRuntime { path: gamma, major: Some(17), version: Some("17.0.9".into()), source: JavaSource::Fallback, component: Some("java-runtime-gamma".into()) });

        let err = pick_with(&paths, &instance(""), &resolved("java-runtime-epsilon", 25), &linux(), &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing, "17 y 21 no sirven para 25");
        let err = pick_with(&paths, &instance(""), &resolved("jre-legacy", 8), &linux(), &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing, "un Java más nuevo no sirve para 8");
    }

    #[test]
    fn fallback_prefers_the_highest_compatible_runtime() {
        let tmp = TempDir::new("java-pick-fallback-highest");
        let paths = Paths::new(tmp.path());
        // Carpeta "beta" con un Java 16 adentro: la versión nominal (17, por la tabla) y la real no coinciden.
        runtime(&paths, "java-runtime-beta", None, Some("16.0.1"));
        let gamma = runtime(&paths, "java-runtime-gamma", None, Some("17.0.9"));
        runtime(&paths, "java-viejo", None, Some("16.0.2"));
        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-alpha", 16), &linux(), &no_system).unwrap();
        assert_eq!((java.path, java.major, java.source), (gamma, Some(17), JavaSource::Fallback));
    }

    #[test]
    fn component_runtime_with_the_wrong_version_is_skipped() {
        let tmp = TempDir::new("java-pick-wrong-version");
        let paths = Paths::new(tmp.path());
        runtime(&paths, "java-runtime-delta", Some(marker("java-runtime-delta", 21)), Some("17.0.9"));
        let err = pick_with(&paths, &instance(""), &resolved("java-runtime-delta", 21), &linux(), &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing, "el runtime propio no sirve y no se vuelve a ofrecer como respaldo");

        // Como respaldo de otra versión, hacen falta la versión nominal (21) y la real (17) compatibles.
        let err = pick_with(&paths, &instance(""), &resolved("java-runtime-gamma", 17), &linux(), &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing);
    }

    #[test]
    fn leftover_folders_are_never_a_fallback() {
        let tmp = TempDir::new("java-pick-leftover");
        let paths = Paths::new(tmp.path());
        runtime(&paths, "java-runtime-delta.partial", Some(marker("java-runtime-delta", 21)), Some("21.0.3"));
        runtime(&paths, "java-runtime-delta.old-1700000000000", Some(marker("java-runtime-delta", 21)), Some("21.0.3"));
        let err = pick_with(&paths, &instance(""), &resolved("java-runtime-delta", 21), &linux(), &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing);
    }

    #[test]
    fn system_java_is_the_last_resort() {
        let tmp = TempDir::new("java-pick-system");
        let paths = Paths::new(tmp.path());
        let jvm = tmp.path().join("jvm");
        let jdk17 = java_home(&jvm.join("java-17-openjdk"), Some("17.0.9"));
        java_home(&jvm.join("java-16-openjdk"), Some("16.0.2"));
        let jdk21 = java_home(&jvm.join("java-21-openjdk"), Some("21.0.3"));
        java_home(&jvm.join("sin-version"), None);
        fs::create_dir_all(jvm.join("sin-java")).unwrap();
        let homes = || vec![jvm.join("java-16-openjdk"), jvm.join("java-17-openjdk"), jvm.join("java-17-openjdk"), jvm.join("java-21-openjdk"), jvm.join("sin-version"), jvm.join("sin-java"), jvm.join("no-existe")];

        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-alpha", 16), &linux(), &homes).unwrap();
        assert_eq!(java, JavaRuntime { path: jdk17, major: Some(17), version: Some("17.0.9".into()), source: JavaSource::Fallback, component: None }, "de 16 y 17, el más alto");
        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-delta", 21), &linux(), &homes).unwrap();
        assert_eq!(java.path, jdk21);
        let err = pick_with(&paths, &instance(""), &resolved("jre-legacy", 8), &linux(), &homes).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing);

        // Un runtime de Venus compatible va antes que el Java del sistema.
        let venus = runtime(&paths, "java-runtime-beta", None, Some("17.0.1"));
        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-alpha", 16), &linux(), &homes).unwrap();
        assert_eq!((java.path, java.component.as_deref()), (venus, Some("java-runtime-beta")));
    }

    #[test]
    fn system_java_is_not_looked_up_when_something_else_serves() {
        let tmp = TempDir::new("java-pick-lazy");
        let paths = Paths::new(tmp.path());
        runtime(&paths, "java-runtime-epsilon", Some(marker("java-runtime-epsilon", 25)), Some("25.0.5.1"));
        let never = || -> Vec<PathBuf> { panic!("no hacía falta buscar un Java del sistema") };
        pick_with(&paths, &instance(""), &resolved("java-runtime-epsilon", 25), &linux(), &never).unwrap();
    }

    #[test]
    fn unsafe_component_name_never_leaves_the_runtime_folder() {
        let tmp = TempDir::new("java-pick-traversal");
        let paths = Paths::new(tmp.path());
        let outside = tmp.path().join("fuera");
        java_home(&outside, Some("21.0.3"));
        fs::write(outside.join(RUNTIME_MARKER), marker("fuera", 21).to_string()).unwrap();
        fs::create_dir_all(paths.runtime()).unwrap();
        let err = pick_with(&paths, &instance(""), &resolved("../fuera", 21), &linux(), &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing);
    }

    #[test]
    fn apple_silicon_without_arm64_natives_needs_the_x64_runtime() {
        let tmp = TempDir::new("java-pick-rosetta");
        let paths = Paths::new(tmp.path());
        let mac = host("osx", "arm64");
        let arm = runtime(&paths, "jre-legacy", Some(json!({"source": "mojang:8u202", "component": "jre-legacy", "major": 8, "arch": "arm64"})), Some("1.8.0_202"));
        let system = tmp.path().join("jvm").join("jdk8");
        java_home(&system, Some("1.8.0_392"));
        let homes = || vec![system.clone()];
        let old = resolved("jre-legacy", 8);

        let err = pick_with(&paths, &instance(""), &old, &mac, &homes).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing, "ni el runtime arm64 ni un Java del sistema sirven");

        // El marcador de arranque rápido tiene que ser de la misma arquitectura.
        write_prepared(&paths, &prepared(&arm, "jre-legacy"));
        assert_eq!(pick_with(&paths, &instance(""), &old, &mac, &homes).unwrap_err().code, ErrorCode::JavaMissing);

        let x64 = runtime(&paths, "jre-legacy-x64", Some(json!({"source": "mojang:8u202", "component": "jre-legacy", "major": 8, "arch": "x64"})), Some("1.8.0_202"));
        let java = pick_with(&paths, &instance(""), &old, &mac, &homes).unwrap();
        assert_eq!((java.path.as_path(), java.source, java.component.as_deref()), (x64.as_path(), JavaSource::VenusRuntime, Some("jre-legacy")));

        let mut cached = prepared(&x64, "jre-legacy");
        cached["javaArch"] = json!("x64");
        write_prepared(&paths, &cached);
        assert_eq!(pick_with(&paths, &instance(""), &old, &mac, &homes).unwrap().source, JavaSource::PreparedMarker);

        // Con nativos arm64 (1.19 en adelante) va el runtime normal; en otro sistema la regla no aplica.
        let mut modern = resolved("jre-legacy", 8);
        modern.has_arm64_mac_natives = true;
        fs::remove_file(paths.prepared_marker(INSTANCE_ID)).unwrap();
        assert_eq!(pick_with(&paths, &instance(""), &modern, &mac, &homes).unwrap().path, arm);
        assert_eq!(pick_with(&paths, &instance(""), &old, &linux(), &homes).unwrap().path, arm);
    }

    #[test]
    fn apple_silicon_fallback_only_takes_x64_runtimes() {
        let tmp = TempDir::new("java-pick-rosetta-fallback");
        let paths = Paths::new(tmp.path());
        let mac = host("osx", "arm64");
        runtime(&paths, "java-runtime-gamma", Some(json!({"major": 17, "arch": "arm64"})), Some("17.0.9"));
        let err = pick_with(&paths, &instance(""), &resolved("java-runtime-alpha", 16), &mac, &no_system).unwrap_err();
        assert_eq!(err.code, ErrorCode::JavaMissing);
        // Sin `arch` en el marcador, el sufijo `-x64` de la carpeta dice la arquitectura.
        let x64 = runtime(&paths, "java-runtime-gamma-x64", None, Some("17.0.9"));
        let java = pick_with(&paths, &instance(""), &resolved("java-runtime-alpha", 16), &mac, &no_system).unwrap();
        assert_eq!((java.path, java.source), (x64, JavaSource::Fallback));
    }

    #[cfg(unix)]
    mod with_process {
        //! Pruebas que lanzan un Java de mentira: un script de shell que responde a `-version`.
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        /// Crea `<home>/bin/java` como script con ese cuerpo y espera a que se pueda ejecutar: si otro hilo lanzó
        /// un proceso mientras el archivo estaba abierto para escritura, ejecutarlo da "Text file busy" hasta que
        /// ese proceso termina de arrancar.
        fn fake_java(home: &Path, body: &str) -> PathBuf {
            let exe = home.join("bin").join("java");
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, format!("#!/bin/sh\n[ \"$1\" = \"--listo\" ] && exit 0\n{body}\n")).unwrap();
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
            for _ in 0..200 {
                match Command::new(&exe).arg("--listo").stdin(Stdio::null()).status() {
                    Err(err) if err.kind() == io::ErrorKind::ExecutableFileBusy => thread::sleep(Duration::from_millis(10)),
                    result => {
                        assert!(result.expect("no se pudo ejecutar el Java de mentira").success());
                        return exe;
                    }
                }
            }
            panic!("el Java de mentira siguió ocupado");
        }

        const OPENJDK_21: &str = "[ \"$1\" = \"-version\" ] || exit 3\necho 'openjdk version \"21.0.3\" 2024-04-16 LTS' >&2\necho 'OpenJDK Runtime Environment Temurin-21.0.3+9 (build 21.0.3+9-LTS)' >&2";

        #[test]
        fn probe_reads_the_version_from_stderr_and_stdout() {
            let tmp = TempDir::new("java-probe");
            let modern = fake_java(&tmp.path().join("moderno"), OPENJDK_21);
            let legacy = fake_java(&tmp.path().join("viejo"), "echo 'java version \"1.8.0_392\"' >&2");
            let stdout = fake_java(&tmp.path().join("stdout"), "echo 'openjdk version \"17.0.9\" 2023-10-17'");
            assert_eq!(probe_version(&modern).unwrap(), ("21.0.3".to_string(), 21));
            assert_eq!(probe_version(&legacy).unwrap(), ("1.8.0_392".to_string(), 8));
            assert_eq!(probe_version(&stdout).unwrap(), ("17.0.9".to_string(), 17));
        }

        #[test]
        fn probe_reports_a_broken_java() {
            let tmp = TempDir::new("java-probe-broken");
            let silent = fake_java(&tmp.path().join("mudo"), "echo 'esto no es un Java' >&2\nexit 1");
            let odd = fake_java(&tmp.path().join("raro"), "echo 'openjdk version \"rara\"' >&2");
            let not_executable = java_home(&tmp.path().join("sin-permiso"), None);
            let missing = tmp.path().join("no-existe");
            for broken in [silent.as_path(), odd.as_path(), not_executable.as_path(), missing.as_path(), tmp.path()] {
                let err = probe_version(broken).unwrap_err();
                assert_eq!(err.code, ErrorCode::JavaBroken, "{}", broken.display());
                assert_eq!(err.detail.as_deref(), Some(broken.to_string_lossy().as_ref()));
            }
        }

        #[test]
        fn probe_gives_up_on_a_java_that_hangs() {
            let tmp = TempDir::new("java-probe-timeout");
            let hung = fake_java(&tmp.path().join("colgado"), "sleep 30");
            let started = Instant::now();
            let err = probe_with_timeout(&hung, Duration::from_millis(300)).unwrap_err();
            assert_eq!(err.code, ErrorCode::JavaBroken);
            assert!(err.message.contains("no respondió a tiempo"));
            assert!(started.elapsed() < Duration::from_secs(10), "tardó {:?}", started.elapsed());

            // Si alcanzó a decir la versión antes de colgarse, sirve (como con execFile).
            let slow = fake_java(&tmp.path().join("lento"), "echo 'openjdk version \"17.0.1\"' >&2\nsleep 30");
            let started = Instant::now();
            assert_eq!(probe_with_timeout(&slow, Duration::from_millis(300)).unwrap(), ("17.0.1".to_string(), 17));
            assert!(started.elapsed() < Duration::from_secs(10), "tardó {:?}", started.elapsed());
        }

        #[test]
        fn instance_path_is_used_as_is_with_its_real_version() {
            let tmp = TempDir::new("java-pick-custom");
            let paths = Paths::new(tmp.path());
            let own = runtime(&paths, "java-runtime-epsilon", Some(marker("java-runtime-epsilon", 25)), Some("25.0.5.1"));
            write_prepared(&paths, &prepared(&own, "java-runtime-epsilon"));
            let custom = fake_java(&tmp.path().join("mi jdk"), OPENJDK_21);

            let java = pick_with(&paths, &instance(&custom.to_string_lossy()), &resolved("java-runtime-epsilon", 25), &linux(), &no_system).unwrap();
            assert_eq!(java, JavaRuntime { path: custom, major: Some(21), version: Some("21.0.3".into()), source: JavaSource::InstancePath, component: None }, "se usa aunque la versión pida Java 25");
        }

        #[test]
        fn version_comes_from_running_java_when_nothing_on_disk_tells_it() {
            let tmp = TempDir::new("java-pick-probe");
            let paths = Paths::new(tmp.path());
            // Runtime sin marcador ni `release`, en una carpeta que la tabla conoce: respaldo validado con -version.
            let gamma = fake_java(&paths.runtime().join("java-runtime-gamma"), "echo 'openjdk version \"17.0.9\"' >&2");
            let java = pick_with(&paths, &instance(""), &resolved("java-runtime-alpha", 16), &linux(), &no_system).unwrap();
            assert_eq!(java, JavaRuntime { path: gamma, major: Some(17), version: Some("17.0.9".into()), source: JavaSource::Fallback, component: Some("java-runtime-gamma".into()) });

            // Java del sistema sin `release`.
            let system = tmp.path().join("jvm").join("jdk-21");
            let jdk21 = fake_java(&system, OPENJDK_21);
            let homes = || vec![system.clone()];
            let java = pick_with(&paths, &instance(""), &resolved("java-runtime-delta", 21), &linux(), &homes).unwrap();
            assert_eq!((java.path, java.major, java.source, java.component), (jdk21, Some(21), JavaSource::Fallback, None));
        }
    }
}
