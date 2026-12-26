//! Memoria de la partida y argumentos de JVM que agrega el launcher (los que no vienen del JSON de versión).
//! Fuente: src/main/core/launch.js (presets: 14-46; splitArgs: 49-55; zgcFlags: 59-62; sanitizeForJava: 67-76;
//! autoFlags: 80-87; gcArgs: 89-102; bloque extra: 194-203), src/main/core/game.js:198-200,
//! src/main/modules/perf.js:126-140, src/main/modules/perf/memory.js, src/main/modules/perf/mcver.js y
//! docs/contrato/datos-raiz.md §4, lanzamiento.md §3.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::model::{Argument, Error, ErrorCode, Features, Host, Instance, LaunchRequest, LaunchSettings, MemoryDecision, MemoryMb, MemoryMode, MemorySource, ResolvedVersion, Result, SystemInfo};
use crate::rules;

/// Preset `aikar` (launch.js:14-33).
pub const AIKAR_FLAGS: [&str; 18] = [
    "-XX:+UseG1GC",
    "-XX:+ParallelRefProcEnabled",
    "-XX:MaxGCPauseMillis=200",
    "-XX:+UnlockExperimentalVMOptions",
    "-XX:+DisableExplicitGC",
    "-XX:+AlwaysPreTouch",
    "-XX:G1NewSizePercent=30",
    "-XX:G1MaxNewSizePercent=40",
    "-XX:G1HeapRegionSize=8M",
    "-XX:G1ReservePercent=20",
    "-XX:G1HeapWastePercent=5",
    "-XX:G1MixedGCCountTarget=4",
    "-XX:InitiatingHeapOccupancyPercent=15",
    "-XX:G1MixedGCLiveThresholdPercent=90",
    "-XX:G1RSetUpdatingPauseTimePercent=5",
    "-XX:SurvivorRatio=32",
    "-XX:+PerfDisableSharedMem",
    "-XX:MaxTenuringThreshold=1",
];

/// Preset `g1` y respaldo de `auto` (launch.js:39-46).
pub const VANILLA_G1: [&str; 6] = ["-XX:+UnlockExperimentalVMOptions", "-XX:+UseG1GC", "-XX:G1NewSizePercent=20", "-XX:G1ReservePercent=20", "-XX:MaxGCPauseMillis=50", "-XX:G1HeapRegionSize=32M"];

/// Salida de Java en UTF-8 (launch.js:37).
pub const CONSOLE_UTF8: [&str; 5] = ["-Dfile.encoding=UTF-8", "-Dsun.stdout.encoding=UTF-8", "-Dsun.stderr.encoding=UTF-8", "-Dstdout.encoding=UTF-8", "-Dstderr.encoding=UTF-8"];

/// Lo que una instancia tiene adentro y cambia cuánta memoria pide (`inspect`, perf/memory.js:79-101).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InstanceContent {
    /// Archivos `.jar` o `.zip` (sin distinguir mayúsculas) directamente en `mods/`.
    pub mod_count: u32,
    /// `instance.from_pack` o 120 mods o más.
    pub is_modpack: bool,
    /// Hay un mod de shaders (loader `optifine`, preset `iris`, o un jar que coincide con
    /// `/^(iris|oculus)[-_+]|optifine/i`) y al menos una entrada en `shaderpacks/` que no empieza con `.` ni termina
    /// en `.txt`.
    pub shaders: bool,
}

/// Resultado de la memoria automática (`compute`, perf/memory.js:44-67).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoMemory {
    pub min: u32,
    pub max: u32,
    /// Lo que pide la instancia por su contenido (`demand`).
    pub need: u32,
    /// El equipo no llega a lo que pide la instancia (`need > cap`).
    pub limited: bool,
    /// La RAM libre es menor que `min(need, max)`.
    pub low_free: bool,
}

/// RAM y procesadores como los ve Node, para que las decisiones coincidan con las de Electron:
/// - total: `os.totalmem()` (Linux: `MemTotal` de /proc/meminfo; macOS: `hw.memsize`; Windows: memoria física total);
/// - libre: `os.freemem()` (Linux: `MemAvailable`; macOS: páginas libres; Windows: memoria física disponible);
/// - `cpus`: `os.cpus().length` (procesadores lógicos en línea, sin mirar la afinidad del proceso), mínimo 1.
///
/// Falla solo si no se puede saber cuánta RAM tiene el equipo.
pub fn system_info() -> Result<SystemInfo> {
    let (total_bytes, free_bytes) = physical_memory();
    if total_bytes == 0 {
        return Err(Error::new(ErrorCode::Io, "No se pudo leer cuánta memoria RAM tiene el equipo."));
    }
    // Un 0 de `os.freemem()` es "sin dato" para perf/memory.js (`freeMb &&`).
    Ok(SystemInfo { total_bytes, free_bytes: (free_bytes > 0).then_some(free_bytes), cpus: logical_cpus() })
}

/// `(total, libre)` en bytes; 0 = no se pudo leer. Linux: como libuv, primero /proc/meminfo y después `sysinfo`.
#[cfg(target_os = "linux")]
fn physical_memory() -> (u64, u64) {
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let (mut total, mut free) = (meminfo_bytes(&meminfo, "MemTotal:"), meminfo_bytes(&meminfo, "MemAvailable:"));
    if total == 0 || free == 0 {
        // SAFETY: `sysinfo` es una estructura de enteros; ponerla a cero es un valor válido.
        let mut info: libc::sysinfo = unsafe { std::mem::zeroed() };
        // SAFETY: `info` es un puntero válido a una `sysinfo` que la llamada rellena.
        if unsafe { libc::sysinfo(&mut info) } == 0 {
            // `totalram` y `freeram` son `c_ulong`: 32 bits en un equipo de 32 bits.
            #[allow(clippy::useless_conversion)]
            let (ram_total, ram_free, unit) = (u64::from(info.totalram), u64::from(info.freeram), u64::from(info.mem_unit));
            if total == 0 {
                total = ram_total.saturating_mul(unit);
            }
            if free == 0 {
                free = ram_free.saturating_mul(unit);
            }
        }
    }
    (total, free)
}

/// macOS: `hw.memsize` y las páginas libres de `host_statistics`, igual que libuv.
#[cfg(target_os = "macos")]
fn physical_memory() -> (u64, u64) {
    let mut total: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    // SAFETY: el nombre termina en NUL y `total`/`size` describen un búfer de 8 bytes donde cabe `hw.memsize`.
    if unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&mut total as *mut u64).cast(), &mut size, std::ptr::null_mut(), 0) } != 0 {
        total = 0;
    }
    // SAFETY: `vm_statistics` es una estructura de contadores enteros; ponerla a cero es un valor válido.
    let mut stats: libc::vm_statistics = unsafe { std::mem::zeroed() };
    let mut count = (std::mem::size_of::<libc::vm_statistics>() / std::mem::size_of::<libc::integer_t>()) as libc::mach_msg_type_number_t;
    // SAFETY: `stats` y `count` describen un búfer del tamaño que `HOST_VM_INFO` rellena.
    #[allow(deprecated)]
    let status = unsafe { libc::host_statistics(libc::mach_host_self(), libc::HOST_VM_INFO, (&mut stats as *mut libc::vm_statistics).cast(), &mut count) };
    // SAFETY: `sysconf` solo consulta un valor del sistema.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(0);
    let free = if status == libc::KERN_SUCCESS { u64::from(stats.free_count).saturating_mul(page) } else { 0 };
    (total, free)
}

/// Windows: memoria física total y disponible de `GlobalMemoryStatusEx`, igual que libuv.
#[cfg(windows)]
fn physical_memory() -> (u64, u64) {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }
    // SAFETY: la estructura solo tiene enteros; ponerla a cero es un valor válido.
    let mut status: MemoryStatusEx = unsafe { std::mem::zeroed() };
    status.length = std::mem::size_of::<MemoryStatusEx>() as u32;
    // SAFETY: `status` es un puntero válido con `length` ya puesto, como pide la API.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return (0, 0);
    }
    (status.total_phys, status.avail_phys)
}

/// Otros sistemas: sin dato (el launcher de Electron tampoco se publica para ellos).
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn physical_memory() -> (u64, u64) {
    (0, 0)
}

/// Valor en bytes de una línea `Clave:   123 kB` de /proc/meminfo; 0 si falta (`uv__read_proc_meminfo` de libuv).
#[cfg(any(target_os = "linux", test))]
fn meminfo_bytes(meminfo: &str, key: &str) -> u64 {
    let Some(start) = meminfo.find(key) else {
        return 0;
    };
    let rest = meminfo[start + key.len()..].trim_start();
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    rest[..digits].parse::<u64>().unwrap_or(0).saturating_mul(1024)
}

/// Procesadores lógicos como `os.cpus().length`: los que están en línea, aunque el proceso tenga limitada la
/// afinidad o el contenedor una cuota (por eso no alcanza con `available_parallelism`).
fn logical_cpus() -> u32 {
    let fallback = || std::thread::available_parallelism().ok().and_then(|count| u32::try_from(count.get()).ok());
    online_cpus().filter(|count| *count > 0).or_else(fallback).unwrap_or(1)
}

/// Linux: las líneas `cpuN` de /proc/stat, que es lo que cuenta libuv; si no se puede leer, `sysconf`.
#[cfg(target_os = "linux")]
fn online_cpus() -> Option<u32> {
    fs::read_to_string("/proc/stat").ok().map(|stat| proc_stat_cpus(&stat)).filter(|count| *count > 0).or_else(sysconf_online_cpus)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn online_cpus() -> Option<u32> {
    sysconf_online_cpus()
}

#[cfg(not(unix))]
fn online_cpus() -> Option<u32> {
    None
}

#[cfg(unix)]
fn sysconf_online_cpus() -> Option<u32> {
    // SAFETY: `sysconf` solo consulta un valor del sistema.
    u32::try_from(unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }).ok()
}

/// Cantidad de líneas `cpu<N> ...` seguidas después de la primera línea (el total) de /proc/stat.
#[cfg(any(target_os = "linux", test))]
fn proc_stat_cpus(stat: &str) -> u32 {
    let per_cpu = |line: &&str| line.strip_prefix("cpu").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    u32::try_from(stat.lines().skip(1).take_while(per_cpu).count()).unwrap_or(u32::MAX)
}

/// Nombres de las entradas de una carpeta, como `fs.readdir`. Carpeta ausente o ilegible = vacía.
fn dir_names(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).and_then(|entries| entries.map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned())).collect::<std::io::Result<Vec<_>>>());
    names.unwrap_or_default()
}

/// `/\.<ext>$/i`: el nombre termina con la extensión (con su punto), sin distinguir mayúsculas ASCII.
fn has_extension(name: &str, extension: &str) -> bool {
    let (name, extension) = (name.as_bytes(), extension.as_bytes());
    name.len() >= extension.len() && name[name.len() - extension.len()..].eq_ignore_ascii_case(extension)
}

/// `/^(iris|oculus)[-_+]|optifine/i` sobre el nombre de un jar de `mods/`.
fn is_shader_mod(file_name: &str) -> bool {
    let name = file_name.to_ascii_lowercase();
    name.contains("optifine") || ["iris", "oculus"].iter().any(|prefix| name.strip_prefix(prefix).is_some_and(|rest| rest.starts_with(['-', '_', '+'])))
}

/// Mira `mods/` y `shaderpacks/` de la instancia. Carpetas ausentes = vacías; nunca falla por eso.
pub fn instance_content(instance: &Instance) -> Result<InstanceContent> {
    let jars: Vec<String> = dir_names(&instance.dir.join("mods")).into_iter().filter(|name| has_extension(name, ".jar") || has_extension(name, ".zip")).collect();
    let shader_mod = instance.loader == "optifine" || instance.preset.as_deref() == Some("iris") || jars.iter().any(|name| is_shader_mod(name));
    // Los paquetes solo se cuentan si hay con qué usarlos (perf/memory.js:89-96).
    let shaders = shader_mod && dir_names(&instance.dir.join("shaderpacks")).iter().any(|name| !name.starts_with('.') && !has_extension(name, ".txt"));
    Ok(InstanceContent { mod_count: u32::try_from(jars.len()).unwrap_or(u32::MAX), is_modpack: instance.from_pack || jars.len() >= 120, shaders })
}

/// Snapshots semanales (`24w14a`) → release aproximada: `(año, semana desde la que vale, versión)`, del más nuevo
/// al más viejo (perf/mcver.js:6-29).
const WEEKLY_SNAPSHOTS: [(u64, u64, [u64; 3]); 22] = [
    (25, 41, [1, 21, 11]),
    (25, 31, [1, 21, 9]),
    (25, 14, [1, 21, 6]),
    (25, 0, [1, 21, 5]),
    (24, 44, [1, 21, 4]),
    (24, 33, [1, 21, 2]),
    (24, 18, [1, 21, 0]),
    (24, 14, [1, 20, 5]),
    (24, 0, [1, 20, 4]),
    (23, 40, [1, 20, 3]),
    (23, 31, [1, 20, 2]),
    (23, 12, [1, 20, 0]),
    (23, 0, [1, 19, 4]),
    (22, 42, [1, 19, 3]),
    (22, 24, [1, 19, 1]),
    (22, 0, [1, 19, 0]),
    (21, 37, [1, 18, 0]),
    (20, 45, [1, 17, 0]),
    (20, 0, [1, 16, 0]),
    (19, 34, [1, 15, 0]),
    (18, 43, [1, 14, 0]),
    (17, 43, [1, 13, 0]),
];

/// Número con el que empieza el texto (solo dígitos ASCII) y lo que sigue. Un número enorme satura.
fn leading_number(text: &str) -> Option<(u64, &str)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0).then(|| (text[..digits].parse().unwrap_or(u64::MAX), &text[digits..]))
}

/// `(año, semana)` si el texto entero es un snapshot semanal: `/^(\d{2})w(\d{2})[a-z]?$/`.
fn weekly_snapshot(text: &str) -> Option<(u64, u64)> {
    let bytes = text.as_bytes();
    let shaped = matches!(bytes.len(), 5 | 6) && bytes[2] == b'w' && [0, 1, 3, 4].iter().all(|i| bytes[*i].is_ascii_digit()) && bytes.get(5).is_none_or(u8::is_ascii_lowercase);
    let number = |tens: u8, units: u8| u64::from(tens - b'0') * 10 + u64::from(units - b'0');
    shaped.then(|| (number(bytes[0], bytes[1]), number(bytes[3], bytes[4])))
}

/// `parse` de perf/mcver.js:31-44: `1.20.1`, `26.1`, `26.4-snapshot-5`, `24w14a`... como `[mayor, menor, parche]`.
/// Lo que no se reconoce (alpha, beta, vacío) es `[0, 0, 0]`: más viejo que cualquier release.
fn mc_version_parts(version: &str) -> [u64; 3] {
    // `String.prototype.trim` también quita U+FEFF y no quita U+0085.
    let text = version.trim_matches(rules::is_js_whitespace).to_lowercase();
    if let Some((year, week)) = weekly_snapshot(&text) {
        if year >= 26 {
            return [year, 0, 0];
        }
        let hit = WEEKLY_SNAPSHOTS.iter().find(|(y, w, _)| year > *y || (year == *y && week >= *w));
        return hit.map_or([1, 12, 0], |(_, _, release)| *release);
    }
    let release = || {
        let (major, rest) = leading_number(&text)?;
        let (minor, rest) = leading_number(rest.strip_prefix('.')?)?;
        let patch = rest.strip_prefix('.').and_then(leading_number).map_or(0, |(patch, _)| patch);
        Some([major, minor, patch])
    };
    release().unwrap_or([0, 0, 0])
}

/// `atLeast` de perf/mcver.js:55-57.
fn mc_at_least(version: &str, target: &str) -> bool {
    mc_version_parts(version) >= mc_version_parts(target)
}

/// `plan` de perf/memory.js:15-27, en MB: lo que recibe una instancia chica (`base`), el tope para modpacks
/// grandes (`cap`) y el mínimo (`floor`), según la RAM total que informa el sistema.
struct MemoryPlan {
    base: f64,
    cap: f64,
    floor: f64,
}

fn memory_plan(total_mb: f64) -> MemoryPlan {
    let gb = total_mb / 1024.0;
    let (base, cap, floor) = match gb {
        gb if gb < 3.5 => (1536.0, 2048.0, 1024.0),
        gb if gb < 5.5 => (2048.0, 2560.0, 1536.0),
        gb if gb < 7.0 => (2560.0, 3584.0, 2048.0),
        gb if gb < 11.0 => (3072.0, 4608.0, 2048.0),
        gb if gb < 14.0 => (4096.0, 6144.0, 2048.0),
        gb if gb < 20.0 => (4096.0, 8192.0, 2048.0),
        gb if gb < 28.0 => (5120.0, 9216.0, 2048.0),
        gb if gb < 48.0 => (6144.0, 10240.0, 2048.0),
        _ => (6144.0, 12288.0, 2048.0),
    };
    MemoryPlan { base, cap, floor }
}

/// `floorTo` de perf/memory.js:11.
fn floor_to(mb: f64, step: f64) -> f64 {
    (mb / step).floor() * step
}

/// `deriveMin` de perf/memory.js:30-32: la mitad de la máxima, entre 512 MB y 4 GB, sin pasar de la máxima.
fn derive_min(max: f64) -> f64 {
    max.min(floor_to(max / 2.0, 256.0).clamp(512.0, 4096.0))
}

/// `demand` de perf/memory.js:35-42: cuánta memoria pide una instancia por su contenido.
fn memory_demand(mc_version: &str, content: &InstanceContent) -> f64 {
    let mut need = if content.mod_count == 0 {
        if mc_at_least(mc_version, "1.18") {
            3072.0
        } else if mc_at_least(mc_version, "1.13") {
            2560.0
        } else {
            2048.0
        }
    } else {
        // ~100 mods: 5 GB, ~200: 7,5 GB, ~300: 10 GB.
        3072.0 + f64::from(content.mod_count.saturating_sub(20)) * 26.0
    };
    if content.is_modpack {
        need += 512.0;
    }
    if content.shaders {
        need += 1024.0;
    }
    need
}

/// Memoria automática para una instancia: `compute({totalMb, freeMb, mcVersion, modCount, isModpack, shaders})` de
/// perf/memory.js con `lowEnd = false`, incluyendo `plan`, `demand`, `deriveMin` y la comparación de versiones de
/// perf/mcver.js (`atLeast`). `system.free_bytes == None` (o 0) equivale a `freeMb = null`.
pub fn auto_memory(mc_version: &str, content: &InstanceContent, system: &SystemInfo) -> Result<AutoMemory> {
    let plan = memory_plan(system.total_mb());
    let need = memory_demand(mc_version, content);
    let free_mb = system.free_mb().filter(|free| *free > 0.0);
    let comfortable = plan.cap.min(plan.base.max(need));
    // Con poca RAM libre no se pide más de lo necesario (pero nunca menos de lo que la instancia necesita).
    let wanted = match free_mb {
        Some(free) if free - 768.0 < comfortable => comfortable.min(need.max(free - 768.0)),
        _ => comfortable,
    };
    let max = floor_to(wanted, 512.0).max(plan.floor).min(plan.cap);
    // Todos son múltiplos enteros de MB que caben de sobra en `u32` (`need` satura con una cantidad absurda de mods).
    Ok(AutoMemory { min: derive_min(max) as u32, max: max as u32, need: need as u32, limited: need > plan.cap, low_free: free_mb.is_some_and(|free| free < need.min(max)) })
}

/// Memoria de la partida (game.js:198 + perf.js:131-135):
/// 1. `instance.memory` con `custom` → esos `min`/`max` (`MemorySource::Instance`);
/// 2. si no, con `settings.memory_mode == Auto` → [`auto_memory`] sobre [`instance_content`] (`MemorySource::Auto`,
///    con su `low_free`);
/// 3. si no, `settings.memory` (`MemorySource::Settings`).
///
/// Si el cálculo automático falla se usa `settings.memory`, como hace Electron (perf.js:137-139).
pub fn decide_memory(instance: &Instance, settings: &LaunchSettings, system: &SystemInfo) -> Result<MemoryDecision> {
    if instance.memory.custom {
        return Ok(MemoryDecision { memory: MemoryMb { min: instance.memory.min, max: instance.memory.max }, source: MemorySource::Instance, low_free: false });
    }
    if settings.memory_mode == MemoryMode::Auto {
        if let Ok(auto) = instance_content(instance).and_then(|content| auto_memory(&instance.mc_version, &content, system)) {
            return Ok(MemoryDecision { memory: MemoryMb { min: auto.min, max: auto.max }, source: MemorySource::Auto, low_free: auto.low_free });
        }
    }
    Ok(MemoryDecision { memory: settings.memory, source: MemorySource::Settings, low_free: false })
}

/// Ajuste final de launch.js:194-196: `min = max(256, min(min || 1024, max || 4096))`, `max = max(min, max || 4096)`.
pub fn final_heap(memory: MemoryMb) -> MemoryMb {
    let or = |value: u32, fallback: u32| if value == 0 { fallback } else { value };
    let min = or(memory.min, 1024).min(or(memory.max, 4096)).max(256);
    MemoryMb { min, max: or(memory.max, 4096).max(min) }
}

/// Parte una cadena de argumentos respetando comillas, igual que la expresión `/"([^"]*)"|'([^']*)'|(\S+)/g` de
/// launch.js:49-55: en cada posición, un tramo entre comillas dobles, uno entre comillas simples o una secuencia
/// sin espacios. Las comillas solo agrupan cuando el tramo EMPIEZA con ellas (`-Da="b c"` da `-Da="b` y `c"`).
/// "Espacio" es el `\s` de JavaScript (`rules::is_js_whitespace`): un U+FEFF pegado al principio se descarta y
/// un U+0085 queda dentro del argumento.
pub fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(rules::is_js_whitespace);
        let Some(first) = rest.chars().next() else {
            return out;
        };
        if first == '"' || first == '\'' {
            if let Some(end) = rest[1..].find(first) {
                out.push(rest[1..1 + end].to_string());
                rest = &rest[end + 2..];
                continue;
            }
        }
        let end = rest.find(rules::is_js_whitespace).unwrap_or(rest.len());
        out.push(rest[..end].to_string());
        rest = &rest[end..];
    }
}

fn owned(flags: &[&str]) -> Vec<String> {
    flags.iter().map(|flag| (*flag).to_string()).collect()
}

/// `zgcFlags` de launch.js:59-62: ZGC es de producción desde Java 15; el modo generacional es opcional en 21-22 y
/// el único desde 23 (en 24+ `-XX:+ZGenerational` ya no existe y puede impedir que arranque).
fn zgc_flags(java_major: Option<u32>) -> Option<Vec<String>> {
    match java_major {
        Some(major) if major >= 15 => Some(owned(if (21..23).contains(&major) { &["-XX:+UseZGC", "-XX:+ZGenerational"] } else { &["-XX:+UseZGC"] })),
        _ => None,
    }
}

/// `GC_SELECTORS` de launch.js:64: el flag elige un recolector.
fn is_gc_selector(flag: &str) -> bool {
    let collector = flag.strip_prefix("-XX:+Use").and_then(|rest| rest.strip_suffix("GC"));
    matches!(collector, Some("G1" | "Z" | "Shenandoah" | "Parallel" | "Serial" | "ConcMarkSweep"))
}

/// Filtro de `sanitizeForJava` (launch.js:67-76): si esa versión de Java entiende el flag.
fn java_understands(flag: &str, java_major: u32) -> bool {
    match flag {
        "-XX:+UseCompactObjectHeaders" => java_major >= 25,
        "-XX:+UseZGC" => java_major >= 15,
        "-XX:+ZGenerational" | "-XX:-ZGenerational" => (21..23).contains(&java_major),
        "-XX:+UseShenandoahGC" => java_major >= 12,
        _ => true,
    }
}

/// `autoFlags` de launch.js:80-87: lo que recomienda Mojang para esa versión, adaptado al Java real y al equipo
/// (con poca memoria o pocos hilos ZGC rinde peor que G1).
fn auto_flags(java_major: Option<u32>, default_user_jvm: &[Argument], features: &Features, max_mb: u32, system: &SystemInfo, host: &Host) -> Vec<String> {
    let mut flags = rules::flatten_args(default_user_jvm, features, host);
    flags.retain(|flag| !flag.starts_with("-Xms") && !flag.starts_with("-Xmx"));
    if let Some(major) = java_major {
        flags.retain(|flag| java_understands(flag, major));
    }
    let weak_pc = (max_mb != 0 && max_mb < 3072) || system.cpus <= 4;
    if weak_pc && flags.iter().any(|flag| flag == "-XX:+UseZGC") {
        flags.retain(|flag| flag != "-XX:+UseZGC" && !flag.contains("ZGenerational"));
    }
    if !flags.iter().any(|flag| is_gc_selector(flag)) {
        flags.extend(owned(&VANILLA_G1));
    }
    let mut seen = HashSet::new();
    flags.retain(|flag| seen.insert(flag.clone()));
    flags
}

/// Flags de recolector de basura del preset (`gcArgs`, launch.js:89-102):
/// - `aikar` → [`AIKAR_FLAGS`]; `g1` → [`VANILLA_G1`]; `none` → vacío;
/// - `zgc` → `-XX:+UseZGC` (más `-XX:+ZGenerational` solo con Java 21-22); con Java desconocido o menor que 15 →
///   [`VANILLA_G1`];
/// - cualquier otro valor (`auto`): sin `resolved.default_user_jvm` → [`VANILLA_G1`]. Con él: se aplana con
///   `rules::flatten_args(default_user_jvm, features, host)`, se quitan los que empiezan con `-Xms`/`-Xmx`, se
///   filtran por versión de Java si se conoce (`-XX:+UseCompactObjectHeaders` solo >= 25; `-XX:+UseZGC` >= 15;
///   `-XX:±ZGenerational` solo 21-22; `-XX:+UseShenandoahGC` >= 12); en un equipo flojo (`max_mb < 3072` o
///   `system.cpus <= 4`) que quedó con `-XX:+UseZGC` se quitan ese flag y todo lo que contenga `ZGenerational`; si
///   no queda ningún selector de GC (`-XX:+Use(G1|Z|Shenandoah|Parallel|Serial|ConcMarkSweep)GC`) se agrega
///   [`VANILLA_G1`]; sin repetidos, conservando el orden.
///
/// Una versión de Java 0 cuenta como desconocida (`!javaMajor`).
pub fn gc_flags(preset: &str, java_major: Option<u32>, resolved: &ResolvedVersion, features: &Features, max_mb: u32, system: &SystemInfo, host: &Host) -> Result<Vec<String>> {
    let java_major = java_major.filter(|major| *major != 0);
    Ok(match preset {
        "aikar" => owned(&AIKAR_FLAGS),
        "zgc" => zgc_flags(java_major).unwrap_or_else(|| owned(&VANILLA_G1)),
        "g1" => owned(&VANILLA_G1),
        "none" => Vec::new(),
        _ => match &resolved.default_user_jvm {
            Some(default_user_jvm) => auto_flags(java_major, default_user_jvm, features, max_mb, system, host),
            None => owned(&VANILLA_G1),
        },
    })
}

/// Bloque que el launcher agrega después de los argumentos JVM del JSON (launch.js:197-203), sin el argumento de
/// logging: `-Xms<min>M`, `-Xmx<max>M` (con [`final_heap`] de `req.memory`), [`gc_flags`] (con `req.jvm_preset`,
/// `req.java.major` y el `max` final), [`CONSOLE_UTF8`] y `split_args(req.user_jvm_args)`.
pub fn extra_args(req: &LaunchRequest<'_>, features: &Features) -> Result<Vec<String>> {
    let heap = final_heap(req.memory);
    let mut args = vec![format!("-Xms{}M", heap.min), format!("-Xmx{}M", heap.max)];
    args.extend(gc_flags(req.jvm_preset, req.java.major, req.resolved, features, heap.max, &req.system, req.host)?);
    args.extend(owned(&CONSOLE_UTF8));
    args.extend(split_args(req.user_jvm_args));
    Ok(args)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::model::{AfterLaunch, GameSession, InstanceMemory, JavaRequirement, JavaRuntime, JavaSource, OsRule, Priority, Rule, WindowSettings};
    use crate::paths::Paths;
    use crate::testutil::TempDir;

    const MB: u64 = 1_048_576;
    const GB: u64 = 1024 * MB;

    fn system(total_bytes: u64, free_bytes: Option<u64>, cpus: u32) -> SystemInfo {
        SystemInfo { total_bytes, free_bytes, cpus }
    }

    fn linux() -> Host {
        Host { os_name: "linux".into(), arch: "x64".into(), os_version: "6.1.0".into() }
    }

    fn content(mod_count: u32, is_modpack: bool, shaders: bool) -> InstanceContent {
        InstanceContent { mod_count, is_modpack, shaders }
    }

    fn instance_in(dir: &Path, loader: &str, mc_version: &str) -> Instance {
        Instance { id: "prueba".into(), dir: dir.to_path_buf(), loader: loader.into(), mc_version: mc_version.into(), ..Default::default() }
    }

    fn touch(dir: &Path, folder: &str, names: &[&str]) {
        fs::create_dir_all(dir.join(folder)).unwrap();
        for name in names {
            fs::write(dir.join(folder).join(name), b"").unwrap();
        }
    }

    fn settings(memory_mode: MemoryMode) -> LaunchSettings {
        LaunchSettings {
            language: None,
            memory: MemoryMb { min: 777, max: 5555 },
            memory_mode,
            jvm_preset: "auto".into(),
            jvm_args: String::new(),
            priority: Priority::Normal,
            window: WindowSettings::default(),
            after_launch: AfterLaunch::Minimize,
            selected_instance: None,
            downloads: Default::default(),
        }
    }

    fn resolved(default_user_jvm: Option<Vec<Argument>>) -> ResolvedVersion {
        ResolvedVersion {
            id: "26.2".into(),
            root_id: "26.2".into(),
            chain: vec!["26.2".into()],
            version_type: None,
            main_class: "net.minecraft.client.main.Main".into(),
            minecraft_arguments: None,
            jvm_arguments: Vec::new(),
            game_arguments: Vec::new(),
            default_user_jvm,
            libraries: Vec::new(),
            asset_index: None,
            assets: None,
            java: JavaRequirement { component: "java-runtime-epsilon".into(), major: 25 },
            logging: None,
            client_download: None,
            hash: String::new(),
            has_arm64_mac_natives: false,
        }
    }

    fn only_on(os_name: &str, version_min: Option<&str>, version_max: Option<&str>) -> Rule {
        let os = OsRule { name: Some(os_name.into()), version_min: version_min.map(String::from), version_max: version_max.map(String::from), ..Default::default() };
        Rule { allow: true, os: Some(os), features: Vec::new() }
    }

    fn plain(values: &[&str]) -> Argument {
        Argument { rules: Vec::new(), values: owned(values) }
    }

    /// `arguments["default-user-jvm"]` de `26.2.json` tal como lo publica Mojang.
    fn mojang_26_2() -> Vec<Argument> {
        vec![
            plain(&["-Xms2G", "-Xmx4G", "-XX:+UseCompactObjectHeaders", "-XX:+AlwaysPreTouch", "-XX:+UseStringDeduplication"]),
            Argument { rules: vec![only_on("osx", None, None), only_on("linux", None, None), only_on("windows", Some("10.0.17134"), None)], values: owned(&["-XX:+UseZGC"]) },
            Argument { rules: vec![only_on("windows", None, Some("10.0.17134"))], values: owned(&VANILLA_G1) },
        ]
    }

    /// `gc_flags` en Linux con 16 hilos salvo que se indique otra cosa.
    fn gc(preset: &str, java_major: Option<u32>, default_user_jvm: Option<Vec<Argument>>, max_mb: u32, cpus: u32) -> Vec<String> {
        gc_flags(preset, java_major, &resolved(default_user_jvm), &Features::new(), max_mb, &system(32 * GB, None, cpus), &linux()).unwrap()
    }

    const MOJANG_BASE: [&str; 3] = ["-XX:+UseCompactObjectHeaders", "-XX:+AlwaysPreTouch", "-XX:+UseStringDeduplication"];

    fn with_g1(flags: &[&str]) -> Vec<String> {
        [owned(flags), owned(&VANILLA_G1)].concat()
    }

    #[test]
    fn final_heap_matches_launch_js() {
        assert_eq!(final_heap(MemoryMb { min: 0, max: 0 }), MemoryMb { min: 1024, max: 4096 });
        assert_eq!(final_heap(MemoryMb { min: 1024, max: 6144 }), MemoryMb { min: 1024, max: 6144 });
        assert_eq!(final_heap(MemoryMb { min: 8192, max: 2048 }), MemoryMb { min: 2048, max: 2048 });
        assert_eq!(final_heap(MemoryMb { min: 100, max: 2048 }), MemoryMb { min: 256, max: 2048 });
        assert_eq!(final_heap(MemoryMb { min: 512, max: 128 }), MemoryMb { min: 256, max: 256 });
        assert_eq!(final_heap(MemoryMb { min: 2048, max: 0 }), MemoryMb { min: 2048, max: 4096 });
    }

    #[test]
    fn split_args_like_the_javascript_regex() {
        assert!(split_args("").is_empty());
        assert!(split_args("   ").is_empty());
        assert_eq!(split_args("-Xss4M  -Dfoo=bar"), vec!["-Xss4M", "-Dfoo=bar"]);
        assert_eq!(split_args("\"-Dcarpeta=C:\\Mis juegos\" -Dx=1"), vec!["-Dcarpeta=C:\\Mis juegos", "-Dx=1"]);
        assert_eq!(split_args("'-Da=b c' \"\" fin"), vec!["-Da=b c", "", "fin"]);
        assert_eq!(split_args("-Da=\"b c\""), vec!["-Da=\"b", "c\""], "las comillas solo agrupan al principio");
        assert_eq!(split_args("\"sin cerrar -Dx"), vec!["\"sin", "cerrar", "-Dx"]);
        assert_eq!(split_args("\"a\"b"), vec!["a", "b"]);
        assert_eq!(split_args("-Dá=ñ\t-Dz"), vec!["-Dá=ñ", "-Dz"]);
        // `\s` de JavaScript: U+FEFF (un BOM pegado al copiar) separa y se descarta; U+0085 no es espacio.
        assert_eq!(split_args("\u{feff}-Dx"), vec!["-Dx"]);
        assert_eq!(split_args("\u{feff}\u{0b}-Dfoo=bar\u{feff}"), vec!["-Dfoo=bar"]);
        assert_eq!(split_args("-Da\u{85}-Db"), vec!["-Da\u{85}-Db"]);
        assert_eq!(split_args("-Da\u{a0}-Db\u{3000}'c d'"), vec!["-Da", "-Db", "c d"]);
    }

    #[test]
    fn meminfo_values_like_libuv() {
        let meminfo = "MemTotal:       32720652 kB\nMemFree:         1203456 kB\nMemAvailable:   16453324 kB\nBuffers:               0 kB\nSinNumero: kB\n";
        assert_eq!(meminfo_bytes(meminfo, "MemTotal:"), 32_720_652 * 1024);
        assert_eq!(meminfo_bytes(meminfo, "MemAvailable:"), 16_453_324 * 1024);
        assert_eq!(meminfo_bytes(meminfo, "Buffers:"), 0);
        assert_eq!(meminfo_bytes(meminfo, "SinNumero:"), 0);
        assert_eq!(meminfo_bytes(meminfo, "NoExiste:"), 0);
        assert_eq!(meminfo_bytes("", "MemTotal:"), 0);
    }

    #[test]
    fn cpus_are_the_per_cpu_lines_of_proc_stat() {
        let stat = "cpu  100 0 50 900 3 0 1 0 0 0\ncpu0 25 0 12 225 1 0 0 0 0 0\ncpu1 25 0 12 225 1 0 0 0 0 0\ncpu3 25 0 12 225 1 0 0 0 0 0\nintr 12345 0 0\ncpu9 1 1 1 1 1 1\nctxt 99\n";
        assert_eq!(proc_stat_cpus(stat), 3, "cuenta los que están en línea, aunque falte un número");
        assert_eq!(proc_stat_cpus("cpu  1 2 3\nintr 1\n"), 0);
        assert_eq!(proc_stat_cpus(""), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn system_info_reads_this_machine() {
        let info = system_info().unwrap();
        let meminfo = fs::read_to_string("/proc/meminfo").unwrap();
        assert_eq!(info.total_bytes, meminfo_bytes(&meminfo, "MemTotal:"), "os.totalmem() es MemTotal");
        assert!(info.free_bytes.is_some_and(|free| free > 0 && free <= info.total_bytes));
        assert_eq!(info.cpus, proc_stat_cpus(&fs::read_to_string("/proc/stat").unwrap()));
        assert!(info.cpus >= 1);
    }

    #[test]
    fn minecraft_versions_parse_like_mcver_js() {
        let cases: [(&str, [u64; 3]); 30] = [
            ("1.21.4", [1, 21, 4]),
            ("1.18", [1, 18, 0]),
            ("26.1", [26, 1, 0]),
            ("26.4-snapshot-5", [26, 4, 0]),
            ("1.20.1-pre1", [1, 20, 1]),
            ("1.18-rc3", [1, 18, 0]),
            ("1.14.4 Combat Test", [1, 14, 4]),
            ("  1.20.1  ", [1, 20, 1]),
            ("\u{feff}1.19", [1, 19, 0]),
            ("1.021.004", [1, 21, 4]),
            ("1.18.", [1, 18, 0]),
            ("1.18.x", [1, 18, 0]),
            ("0.31", [0, 31, 0]),
            ("24w14a", [1, 20, 5]),
            ("24W14A", [1, 20, 5]),
            ("25w41a", [1, 21, 11]),
            ("25w40", [1, 21, 9]),
            ("21w37a", [1, 18, 0]),
            ("21w36a", [1, 17, 0]),
            ("17w43a", [1, 13, 0]),
            ("17w42b", [1, 12, 0]),
            ("13w16a", [1, 12, 0]),
            ("26w03a", [26, 0, 0]),
            ("24w14ab", [0, 0, 0]),
            ("4w14a", [0, 0, 0]),
            ("b1.7.3", [0, 0, 0]),
            ("rd-132211", [0, 0, 0]),
            ("1", [0, 0, 0]),
            ("1.x", [0, 0, 0]),
            ("", [0, 0, 0]),
        ];
        for (version, expected) in cases {
            assert_eq!(mc_version_parts(version), expected, "{version:?}");
        }
        assert!(mc_at_least("1.18", "1.18") && mc_at_least("26.1", "1.18") && mc_at_least("1.18.2", "1.18"));
        assert!(!mc_at_least("1.17.1", "1.18") && !mc_at_least("1.9", "1.13") && !mc_at_least("b1.7.3", "1.13"));
        assert!(mc_at_least("1.13-pre7", "1.13") && mc_at_least("21w37a", "1.18") && !mc_at_least("21w36a", "1.18"));
    }

    #[test]
    fn memory_plan_tiers_and_derived_minimum() {
        // (RAM total en MB, base, cap, floor): los bordes de perf/memory.js:15-27.
        let tiers = [
            (0.0, 1536.0, 2048.0, 1024.0),
            (3583.0, 1536.0, 2048.0, 1024.0),
            (3584.0, 2048.0, 2560.0, 1536.0),
            (5632.0, 2560.0, 3584.0, 2048.0),
            (7168.0, 3072.0, 4608.0, 2048.0),
            (11264.0, 4096.0, 6144.0, 2048.0),
            (14336.0, 4096.0, 8192.0, 2048.0),
            (20479.0, 4096.0, 8192.0, 2048.0),
            (20480.0, 5120.0, 9216.0, 2048.0),
            (28672.0, 6144.0, 10240.0, 2048.0),
            (49151.0, 6144.0, 10240.0, 2048.0),
            (49152.0, 6144.0, 12288.0, 2048.0),
        ];
        for (total_mb, base, cap, floor) in tiers {
            let plan = memory_plan(total_mb);
            assert_eq!((plan.base, plan.cap, plan.floor), (base, cap, floor), "{total_mb} MB");
        }
        let minimums = [(256.0, 256.0), (512.0, 512.0), (1000.0, 512.0), (1536.0, 768.0), (2560.0, 1280.0), (3584.0, 1792.0), (6144.0, 3072.0), (8192.0, 4096.0), (12288.0, 4096.0)];
        for (max, min) in minimums {
            assert_eq!(derive_min(max), min, "máxima {max}");
        }
    }

    #[test]
    fn auto_memory_matches_compute_of_memory_js() {
        // Resultados de `compute` de perf/memory.js en Node: (total, libre, versión, contenido) → (min, max, need,
        // limited, lowFree).
        let cases = [
            ((33_505_947_648, Some(16_848_203_776), "26.2", content(0, false, false)), (3072, 6144, 3072, false, false)),
            ((33_505_947_648, Some(16_848_203_776), "26.2", content(12, false, true)), (3072, 6144, 4096, false, false)),
            ((33_505_947_648, None, "1.20.1", content(300, true, false)), (4096, 10240, 10864, true, false)),
            ((33_505_947_648, Some(5 * GB), "1.20.1", content(300, true, false)), (4096, 10240, 10864, true, true)),
            ((33_505_947_648, Some(3 * GB), "1.20.1", content(0, false, false)), (1536, 3072, 3072, false, false)),
            ((16 * GB - 250 * MB, None, "1.12.2", content(0, false, false)), (2048, 4096, 2048, false, false)),
            ((16 * GB - 250 * MB, None, "1.20.1", content(200, true, true)), (4096, 8192, 9288, true, false)),
            ((16 * GB - 250 * MB, Some(4 * GB), "1.20.1", content(100, false, false)), (2560, 5120, 5152, false, true)),
            ((8 * GB - 300 * MB, None, "1.16.5", content(0, false, false)), (1536, 3072, 2560, false, false)),
            ((8 * GB - 300 * MB, Some(2000 * MB), "1.21.4", content(60, false, false)), (2048, 4096, 4112, false, true)),
            ((8 * GB - 300 * MB, Some(0), "1.21.4", content(60, false, false)), (2048, 4096, 4112, false, false)),
            ((4 * GB - 200 * MB, None, "1.21.4", content(0, false, false)), (1280, 2560, 3072, true, false)),
            ((4 * GB - 200 * MB, Some(GB), "1.21.4", content(150, true, true)), (1280, 2560, 7988, true, true)),
            ((2 * GB, None, "1.8.9", content(0, false, false)), (1024, 2048, 2048, false, false)),
            ((64 * GB, None, "1.20.1", content(500, true, true)), (4096, 12288, 17088, true, false)),
            ((3 * GB + 512 * MB, None, "1.21.4", content(0, false, false)), (1280, 2560, 3072, true, false)),
            ((3 * GB + 512 * MB - 1, None, "1.21.4", content(0, false, false)), (1024, 2048, 3072, true, false)),
            ((48 * GB, None, "1.21.4", content(400, false, false)), (4096, 12288, 12952, true, false)),
            ((48 * GB - 1, None, "1.21.4", content(400, false, false)), (4096, 10240, 12952, true, false)),
        ];
        for ((total, free, version, inside), (min, max, need, limited, low_free)) in cases {
            let got = auto_memory(version, &inside, &system(total, free, 8)).unwrap();
            assert_eq!(got, AutoMemory { min, max, need, limited, low_free }, "total {total}, libre {free:?}, {version}, {inside:?}");
        }
    }

    #[test]
    fn instance_content_counts_mods_and_detects_shaders() {
        let tmp = TempDir::new("jvm-contenido");
        let dir = tmp.path();

        // Sin carpetas: vacía, aunque el preset sea de shaders.
        let mut iris_preset = instance_in(dir, "fabric", "1.21.4");
        iris_preset.preset = Some("iris".into());
        assert_eq!(instance_content(&iris_preset).unwrap(), content(0, false, false));

        // Cuentan `.jar` y `.zip` sin distinguir mayúsculas, también ocultos y carpetas; el resto no.
        touch(dir, "mods", &["sodium.jar", "lithium.JAR", "pack.Zip", ".oculto.jar", "leeme.txt", "viejo.jar.disabled", "jar", "x.jarx"]);
        fs::create_dir(dir.join("mods").join("carpeta.zip")).unwrap();
        fs::create_dir(dir.join("mods").join("config")).unwrap();
        let fabric = instance_in(dir, "fabric", "1.21.4");
        assert_eq!(instance_content(&fabric).unwrap(), content(5, false, false));

        // Con paquetes de shaders pero sin mod de shaders, no cuentan.
        touch(dir, "shaderpacks", &["Complementary.zip", "notas.TXT", ".DS_Store"]);
        assert_eq!(instance_content(&fabric).unwrap(), content(5, false, false));
        // El preset `iris` o el loader `optifine` alcanzan como mod de shaders.
        assert_eq!(instance_content(&iris_preset).unwrap(), content(5, false, true));
        assert_eq!(instance_content(&instance_in(dir, "optifine", "1.8.9")).unwrap(), content(5, false, true));
        // Un modpack lo sigue siendo aunque tenga pocos mods.
        let mut pack = instance_in(dir, "fabric", "1.21.4");
        pack.from_pack = true;
        assert_eq!(instance_content(&pack).unwrap(), content(5, true, false));
    }

    #[test]
    fn shader_mods_are_recognised_by_file_name() {
        for name in ["Iris-1.7.jar", "iris_1.jar", "IRIS+mc1.21.jar", "oculus-1.6.zip", "OCULUS+mc1.20.jar", "preview_OptiFine_1.12.2.jar", "optifine.jar"] {
            assert!(is_shader_mod(name), "{name}");
        }
        for name in ["irisflw.jar", "miris-1.jar", "iris.jar", "oculus.jar", "sodium.jar", "opti-fine.jar"] {
            assert!(!is_shader_mod(name), "{name}");
        }

        // Solo `.txt` y ocultos en `shaderpacks/`: no hay paquetes.
        let tmp = TempDir::new("jvm-shaders");
        touch(tmp.path(), "mods", &["oculus-1.6.jar"]);
        touch(tmp.path(), "shaderpacks", &["shaders.txt", ".oculto"]);
        let forge = instance_in(tmp.path(), "forge", "1.20.1");
        assert_eq!(instance_content(&forge).unwrap(), content(1, false, false));
        // Una carpeta también es un paquete.
        fs::create_dir(tmp.path().join("shaderpacks").join("BSL")).unwrap();
        assert_eq!(instance_content(&forge).unwrap(), content(1, false, true));
    }

    #[test]
    fn many_mods_or_an_unreadable_folder() {
        let tmp = TempDir::new("jvm-muchos");
        let names: Vec<String> = (0..120).map(|i| format!("mod-{i}.jar")).collect();
        touch(tmp.path(), "mods", &names.iter().map(String::as_str).collect::<Vec<_>>()[..119]);
        let fabric = instance_in(tmp.path(), "fabric", "1.20.1");
        assert_eq!(instance_content(&fabric).unwrap(), content(119, false, false));
        touch(tmp.path(), "mods", &[names[119].as_str()]);
        assert_eq!(instance_content(&fabric).unwrap(), content(120, true, false), "120 mods o más cuentan como modpack");

        // `mods` que no es una carpeta se trata como vacía.
        let other = TempDir::new("jvm-mods-archivo");
        fs::write(other.path().join("mods"), b"no soy una carpeta").unwrap();
        assert_eq!(instance_content(&instance_in(other.path(), "fabric", "1.20.1")).unwrap(), content(0, false, false));
    }

    #[test]
    fn memory_precedence_like_game_js() {
        let tmp = TempDir::new("jvm-memoria");
        touch(tmp.path(), "mods", &["Iris-1.7.jar", "sodium.jar"]);
        touch(tmp.path(), "shaderpacks", &["Complementary.zip"]);
        let mut instance = instance_in(tmp.path(), "fabric", "1.20.1");
        let big = system(33_505_947_648, Some(16_848_203_776), 16);

        // Automática: sale del contenido de la instancia y del equipo, no de los ajustes.
        let auto = decide_memory(&instance, &settings(MemoryMode::Auto), &big).unwrap();
        assert_eq!(auto, MemoryDecision { memory: MemoryMb { min: 3072, max: 6144 }, source: MemorySource::Auto, low_free: false });
        // Con poca RAM libre se avisa (need = 4096 por los shaders).
        let tight = decide_memory(&instance, &settings(MemoryMode::Auto), &system(8 * GB - 300 * MB, Some(1500 * MB), 8)).unwrap();
        assert_eq!(tight, MemoryDecision { memory: MemoryMb { min: 2048, max: 4096 }, source: MemorySource::Auto, low_free: true });

        // Manual: los ajustes tal cual.
        let manual = decide_memory(&instance, &settings(MemoryMode::Manual), &big).unwrap();
        assert_eq!(manual, MemoryDecision { memory: MemoryMb { min: 777, max: 5555 }, source: MemorySource::Settings, low_free: false });

        // La memoria propia de la instancia gana siempre, sin ajustarla acá (eso lo hace `final_heap`).
        instance.memory = InstanceMemory { custom: true, min: 9000, max: 0 };
        for mode in [MemoryMode::Auto, MemoryMode::Manual] {
            let own = decide_memory(&instance, &settings(mode), &big).unwrap();
            assert_eq!(own, MemoryDecision { memory: MemoryMb { min: 9000, max: 0 }, source: MemorySource::Instance, low_free: false });
        }
        // Sin `override`, los valores guardados en la instancia no se usan.
        instance.memory.custom = false;
        assert_eq!(decide_memory(&instance, &settings(MemoryMode::Manual), &big).unwrap().source, MemorySource::Settings);
    }

    #[test]
    fn fixed_presets() {
        assert_eq!(gc("aikar", Some(8), Some(mojang_26_2()), 2048, 2), owned(&AIKAR_FLAGS));
        assert_eq!(gc("g1", None, Some(mojang_26_2()), 8192, 16), owned(&VANILLA_G1));
        assert!(gc("none", Some(25), Some(mojang_26_2()), 8192, 16).is_empty());

        // zgc: generacional solo con Java 21 y 22; sin ZGC de producción (o sin saber la versión) se usa G1.
        for major in [15, 17, 20, 23, 24, 25] {
            assert_eq!(gc("zgc", Some(major), None, 2048, 2), ["-XX:+UseZGC"], "Java {major}");
        }
        for major in [21, 22] {
            assert_eq!(gc("zgc", Some(major), None, 2048, 2), ["-XX:+UseZGC", "-XX:+ZGenerational"], "Java {major}");
        }
        for major in [None, Some(0), Some(8), Some(14)] {
            assert_eq!(gc("zgc", major, None, 8192, 16), owned(&VANILLA_G1), "Java {major:?}");
        }

        // Los nombres se comparan tal cual: otro texto es `auto`.
        for preset in ["auto", "", "AIKAR", "Zgc", "otro"] {
            assert_eq!(gc(preset, Some(17), None, 8192, 16), owned(&VANILLA_G1), "{preset:?} sin default-user-jvm");
            assert_eq!(gc(preset, Some(25), Some(mojang_26_2()), 8192, 16), [&MOJANG_BASE[..], &["-XX:+UseZGC"]].concat(), "{preset:?}");
        }
    }

    #[test]
    fn auto_preset_adapts_mojang_flags_to_java_and_machine() {
        let zgc = [&MOJANG_BASE[..], &["-XX:+UseZGC"]].concat();
        // Java 25 en un equipo cómodo: lo de Mojang, sin `-Xms`/`-Xmx`.
        assert_eq!(gc("auto", Some(25), Some(mojang_26_2()), 8192, 16), zgc);
        // Equipo flojo (menos de 3072 MB o 4 hilos o menos): G1 en lugar de ZGC.
        assert_eq!(gc("auto", Some(25), Some(mojang_26_2()), 3071, 16), with_g1(&MOJANG_BASE));
        assert_eq!(gc("auto", Some(25), Some(mojang_26_2()), 8192, 4), with_g1(&MOJANG_BASE));
        assert_eq!(gc("auto", Some(25), Some(mojang_26_2()), 3072, 5), zgc);
        // `max_mb` 0 no cuenta como poca memoria (`maxMb &&`).
        assert_eq!(gc("auto", Some(25), Some(mojang_26_2()), 0, 5), zgc);
        // Un Java más viejo no entiende las cabeceras compactas (< 25) ni ZGC (< 15).
        assert_eq!(gc("auto", Some(21), Some(mojang_26_2()), 8192, 16), ["-XX:+AlwaysPreTouch", "-XX:+UseStringDeduplication", "-XX:+UseZGC"]);
        assert_eq!(gc("auto", Some(8), Some(mojang_26_2()), 8192, 16), with_g1(&["-XX:+AlwaysPreTouch", "-XX:+UseStringDeduplication"]));
        // Sin saber la versión de Java (o con 0) no se filtra nada.
        assert_eq!(gc("auto", None, Some(mojang_26_2()), 8192, 16), zgc);
        assert_eq!(gc("auto", Some(0), Some(mojang_26_2()), 8192, 16), zgc);

        // Las reglas del JSON se evalúan con el equipo: en un Windows viejo Mojang ya manda G1.
        let old_windows = Host { os_name: "windows".into(), arch: "x64".into(), os_version: "10.0.10240".into() };
        let flags = gc_flags("auto", Some(25), &resolved(Some(mojang_26_2())), &Features::new(), 8192, &system(32 * GB, None, 16), &old_windows).unwrap();
        assert_eq!(flags, with_g1(&MOJANG_BASE));
    }

    #[test]
    fn auto_preset_edge_cases() {
        let args = |values: &[&str]| Some(vec![plain(values)]);

        // Lista vacía: solo G1.
        assert_eq!(gc("auto", Some(17), Some(Vec::new()), 8192, 16), owned(&VANILLA_G1));
        // ZGC generacional: el flag solo existe en Java 21-22.
        let generational = ["-Xmx2G", "-XX:+UseZGC", "-XX:+ZGenerational", "-XX:+UseStringDeduplication"];
        assert_eq!(gc("auto", Some(21), args(&generational), 8192, 16), ["-XX:+UseZGC", "-XX:+ZGenerational", "-XX:+UseStringDeduplication"]);
        assert_eq!(gc("auto", Some(23), args(&generational), 8192, 16), ["-XX:+UseZGC", "-XX:+UseStringDeduplication"]);
        assert_eq!(gc("auto", Some(21), args(&generational), 3071, 16), with_g1(&["-XX:+UseStringDeduplication"]));
        assert_eq!(gc("auto", Some(22), args(&["-XX:-ZGenerational", "-XX:+UseZGC", "-Xms1G"]), 8192, 16), ["-XX:-ZGenerational", "-XX:+UseZGC"]);
        assert_eq!(gc("auto", Some(24), args(&["-XX:-ZGenerational", "-XX:+UseZGC", "-Xms1G"]), 8192, 16), ["-XX:+UseZGC"]);
        // En un equipo flojo `ZGenerational` solo se quita junto con `-XX:+UseZGC`.
        let lonely = ["-XX:+ZGenerational", "-XX:ZGenerationalOtro=1", "-Dx=1"];
        assert_eq!(gc("auto", Some(21), args(&lonely), 2048, 1), with_g1(&lonely));
        // Shenandoah desde Java 12; los repetidos se quitan.
        let shenandoah = ["-XX:+UseShenandoahGC", "-XX:+UseCompactObjectHeaders", "-XX:+UseShenandoahGC"];
        assert_eq!(gc("auto", Some(11), args(&shenandoah), 8192, 16), owned(&VANILLA_G1));
        assert_eq!(gc("auto", Some(17), args(&shenandoah), 8192, 16), ["-XX:+UseShenandoahGC"]);
        assert_eq!(gc("auto", Some(25), args(&shenandoah), 8192, 16), ["-XX:+UseShenandoahGC", "-XX:+UseCompactObjectHeaders"]);
        // Solo se quita lo que EMPIEZA con `-Xms`/`-Xmx`; el orden del primero de cada repetido se conserva.
        let repeated = ["-XX:+UseG1GC", "-XX:+UnlockExperimentalVMOptions", "-XX:+UseG1GC", "-XX:MaxGCPauseMillis=50", "-Xmn512M", "-Xmsraro"];
        assert_eq!(gc("auto", Some(17), args(&repeated), 8192, 16), ["-XX:+UseG1GC", "-XX:+UnlockExperimentalVMOptions", "-XX:MaxGCPauseMillis=50", "-Xmn512M"]);
        // El selector de GC tiene que ser el flag entero y de un recolector conocido.
        let no_selector = ["-XX:+AlwaysPreTouch", "-XX:+UseG1GCx", "x-XX:+UseZGC", "-XX:+UseEpsilonGC"];
        assert_eq!(gc("auto", Some(17), args(&no_selector), 8192, 16), with_g1(&no_selector));
        // Al agregar G1 no se repite lo que ya estaba.
        let flags = gc("auto", Some(17), args(&["-XX:+UseZGC", "-XX:G1NewSizePercent=20"]), 2048, 16);
        assert_eq!(flags, ["-XX:G1NewSizePercent=20", "-XX:+UnlockExperimentalVMOptions", "-XX:+UseG1GC", "-XX:G1ReservePercent=20", "-XX:MaxGCPauseMillis=50", "-XX:G1HeapRegionSize=32M"]);

        // Reglas por sistema y por features; un argumento con espacios sigue siendo uno solo.
        let demo_only = Rule { allow: true, os: None, features: vec![("is_demo_user".into(), true)] };
        let ruled = vec![
            Argument { rules: vec![only_on("linux", None, None)], values: owned(&["-XX:+UseParallelGC", "-Dcon espacios= a b"]) },
            Argument { rules: vec![only_on("osx", None, None)], values: owned(&["-XX:+UseZGC"]) },
            Argument { rules: vec![demo_only], values: owned(&["-Ddemo=1"]) },
        ];
        assert_eq!(gc("auto", Some(17), Some(ruled.clone()), 8192, 16), ["-XX:+UseParallelGC", "-Dcon espacios= a b"]);
        let demo = Features::from([("is_demo_user".to_string(), true)]);
        let flags = gc_flags("auto", Some(17), &resolved(Some(ruled)), &demo, 8192, &system(32 * GB, None, 16), &linux()).unwrap();
        assert_eq!(flags, ["-XX:+UseParallelGC", "-Dcon espacios= a b", "-Ddemo=1"]);
    }

    #[test]
    fn extra_block_order() {
        let paths = Paths::new(PathBuf::from("/datos"));
        let host = linux();
        let instance = instance_in(Path::new("/datos/instances/prueba"), "vanilla", "26.2");
        let version = resolved(Some(mojang_26_2()));
        let session = GameSession::offline("cuenta", "Jugador", "00000000000000000000000000000000", None);
        let java = JavaRuntime {
            path: PathBuf::from("/datos/runtime/java-runtime-epsilon/bin/java"),
            major: Some(25),
            version: Some("25.0.5".into()),
            source: JavaSource::VenusRuntime,
            component: Some("java-runtime-epsilon".into()),
        };
        let mut req = LaunchRequest {
            paths: &paths,
            host: &host,
            system: system(32 * GB, Some(16 * GB), 16),
            instance: &instance,
            resolved: &version,
            session: &session,
            java: &java,
            memory: MemoryMb { min: 3072, max: 6144 },
            jvm_preset: "auto",
            user_jvm_args: " -Dfoo=bar \"-Dcarpeta=Mis juegos\"  -Xss4M",
            window: WindowSettings::default(),
            launcher_version: "6.1.1",
            assume_prepared: false,
        };
        let features = Features::new();

        let expected = [&["-Xms3072M", "-Xmx6144M"][..], &MOJANG_BASE, &["-XX:+UseZGC"], &CONSOLE_UTF8, &["-Dfoo=bar", "-Dcarpeta=Mis juegos", "-Xss4M"]].concat();
        assert_eq!(extra_args(&req, &features).unwrap(), expected);

        // El ajuste final de la memoria decide los `-Xm*` y también la regla del equipo flojo (2048 MB < 3072).
        req.memory = MemoryMb { min: 8192, max: 2048 };
        req.user_jvm_args = "";
        let expected = [&["-Xms2048M", "-Xmx2048M"][..], &MOJANG_BASE, &VANILLA_G1, &CONSOLE_UTF8].concat();
        assert_eq!(extra_args(&req, &features).unwrap(), expected);

        // Sin memoria decidida: 1024/4096. Preset fijo y Java desconocido.
        req.memory = MemoryMb::default();
        req.jvm_preset = "none";
        let unknown_java = JavaRuntime { major: None, ..java.clone() };
        req.java = &unknown_java;
        assert_eq!(extra_args(&req, &features).unwrap(), [&["-Xms1024M", "-Xmx4096M"][..], &CONSOLE_UTF8].concat());
    }
}
