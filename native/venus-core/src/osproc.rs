//! Utilidades del sistema que comparten varios módulos (`process`, `accounts`, `modes`, `prepare`):
//! entorno limpio para los procesos hijos, comprobar si un PID vive, grupo de procesos propio, señales al grupo y
//! la hora local.
//! Fuente del cierre del juego: `stopProcess` de src/main/core/platform.js:95-130.

use std::process::Command;

/// Variables que el arranque de un AppImage (AppRun) define para su propio proceso.
const APPIMAGE_ONLY_VARS: [&str; 3] = ["APPDIR", "OWD", "ARGV0"];

/// Listas de rutas a las que AppRun les antepone carpetas del montaje.
const APPIMAGE_PATH_LISTS: [&str; 8] = ["PATH", "LD_LIBRARY_PATH", "XDG_DATA_DIRS", "GSETTINGS_SCHEMA_DIR", "QT_PLUGIN_PATH", "PERLLIB", "GST_PLUGIN_SYSTEM_PATH", "GST_PLUGIN_SYSTEM_PATH_1_0"];

/// Quita de una lista de rutas separadas por `:` las que están dentro de `appdir`. `None` si no queda ninguna.
fn scrub_path_list(value: &str, appdir: &str) -> Option<String> {
    let appdir = appdir.trim_end_matches('/');
    let kept: Vec<&str> = value.split(':').filter(|part| !part.is_empty() && *part != appdir && !part.starts_with(&format!("{appdir}/"))).collect();
    (!kept.is_empty()).then(|| kept.join(":"))
}

/// Cambios de entorno para un hijo cuando este proceso heredó el entorno de un AppImage:
/// `(variable, Some(valor nuevo))` o `(variable, None)` para quitarla. `var` lee el entorno actual.
fn appimage_env_changes(var: &dyn Fn(&str) -> Option<String>) -> Vec<(&'static str, Option<String>)> {
    let Some(appdir) = var("APPDIR").filter(|d| !d.is_empty()) else {
        return Vec::new();
    };
    let mut changes: Vec<(&'static str, Option<String>)> = APPIMAGE_ONLY_VARS.iter().map(|name| (*name, None)).collect();
    for name in APPIMAGE_PATH_LISTS {
        if let Some(value) = var(name) {
            let cleaned = scrub_path_list(&value, &appdir);
            if cleaned.as_deref() != Some(value.as_str()) {
                changes.push((name, cleaned));
            }
        }
    }
    changes
}

/// Deja el entorno de un proceso hijo (Java, el modo Calidad, el ayudante de cuentas) sin rastros del AppImage
/// desde el que pudo haberse abierto el modo Rendimiento: quita `APPDIR`, `OWD` y `ARGV0`, y saca de `PATH`,
/// `LD_LIBRARY_PATH` y afines las carpetas del montaje (que ya no existe cuando Electron salió). `APPIMAGE` se
/// conserva. Fuera de un AppImage no cambia nada: el hijo hereda el entorno tal cual, como en launch.js:278.
pub fn clean_env(command: &mut Command) {
    for (name, value) in appimage_env_changes(&|name| std::env::var(name).ok()) {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
}

/// Lanza el hijo en un grupo de procesos propio (equivale a `detached: true` de launch.js:275): sobrevive al
/// launcher y se lo puede cerrar entero con [`signal_group`].
pub fn new_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
}

/// Verdadero si existe un proceso con ese PID (aunque sea de otro usuario).
#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: la señal 0 no envía nada; solo comprueba que el proceso exista.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Llamadas de Windows para consultar un proceso sin lanzar otro (`tasklist` abriría una ventana de consola en
/// cada consulta desde un programa sin consola, y la espera de `--wait-pid` consulta cada 100 ms).
#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    pub const SYNCHRONIZE: u32 = 0x0010_0000;
    pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    pub const WAIT_TIMEOUT: u32 = 0x102;
    pub const ERROR_ACCESS_DENIED: u32 = 5;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn OpenProcess(access: u32, inherit_handle: i32, pid: u32) -> *mut c_void;
        pub fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        pub fn CloseHandle(handle: *mut c_void) -> i32;
        pub fn GetLastError() -> u32;
        pub fn QueryFullProcessImageNameW(handle: *mut c_void, flags: u32, name: *mut u16, size: *mut u32) -> i32;
    }
}

/// Verdadero si existe un proceso con ese PID y todavía no terminó.
#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: llamadas sin punteros propios; el identificador que se abre se cierra antes de volver.
    unsafe {
        let handle = win::OpenProcess(win::SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            // Existe, pero es de otro usuario o está protegido.
            return win::GetLastError() == win::ERROR_ACCESS_DENIED;
        }
        let running = win::WaitForSingleObject(handle, 0) == win::WAIT_TIMEOUT;
        win::CloseHandle(handle);
        running
    }
}

/// Nombre del ejecutable de un proceso (`/proc/<pid>/comm` en Linux, cortado a 15 caracteres; el nombre del archivo
/// en Windows y macOS). Sirve para descartar un PID viejo que el sistema ya reutilizó para otro programa.
/// `None` si el proceso no existe o el sistema no deja preguntar.
#[cfg(target_os = "linux")]
pub fn process_name(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|name| name.trim_end().to_string())
}

#[cfg(windows)]
pub fn process_name(pid: u32) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: `buffer` y `length` describen un búfer válido de UTF-16; el identificador se cierra antes de volver.
    let found = unsafe {
        let handle = win::OpenProcess(win::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let found = win::QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) != 0;
        win::CloseHandle(handle);
        found
    };
    let path = String::from_utf16_lossy(buffer.get(..length as usize)?);
    found.then(|| file_name_of(&path)).flatten()
}

/// macOS y otros Unix: `ps` da la ruta del ejecutable.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn process_name(pid: u32) -> Option<String> {
    let output = Command::new("ps").args(["-p", &pid.to_string(), "-o", "comm="]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    file_name_of(String::from_utf8_lossy(&output.stdout).trim())
}

/// Último componente de una ruta escrita con `/` o con `\`; `None` si queda vacío.
#[cfg(any(not(target_os = "linux"), test))]
fn file_name_of(path: &str) -> Option<String> {
    path.rsplit(['/', '\\']).next().filter(|name| !name.is_empty()).map(str::to_string)
}

/// En Windows, lanza el proceso sin ventana de consola: este programa no tiene consola propia (subsistema gráfico)
/// y cada herramienta de línea de comandos abriría una ventana negra. En el resto no cambia nada.
pub fn no_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Pide cerrar un proceso y sus hijos. `force = false`: cierre amable (SIGTERM; en Windows `taskkill /T`).
/// `force = true`: SIGKILL (en Windows `taskkill /T /F`). En Unix la señal va al grupo y, si el proceso no es líder
/// de un grupo, al proceso solo. Devuelve si se pudo mandar la orden.
#[cfg(unix)]
pub fn signal_group(pid: u32, force: bool) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: `kill` con un PID negativo manda la señal al grupo; con uno positivo, al proceso.
    unsafe { libc::kill(-pid, signal) == 0 || libc::kill(pid, signal) == 0 }
}

#[cfg(not(unix))]
pub fn signal_group(pid: u32, force: bool) -> bool {
    if pid == 0 {
        return false;
    }
    let mut command = Command::new("taskkill");
    command.args(["/pid", &pid.to_string(), "/T"]);
    if force {
        command.arg("/F");
    }
    no_console(&mut command);
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().is_ok()
}

/// Señal con la que se le pide a la ventana del modo Rendimiento que vuelva a mostrarse (protocolo §3.7).
#[cfg(unix)]
pub const RAISE_SIGNAL: libc::c_int = libc::SIGUSR1;

/// Manda [`RAISE_SIGNAL`] a un proceso. Quien llama ya comprobó que ese proceso la atiende: por defecto esa señal
/// termina al que la recibe. Devuelve si se pudo mandar.
#[cfg(unix)]
pub fn send_raise_signal(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: `kill` con un PID positivo manda la señal a ese proceso y nada más.
    pid > 0 && unsafe { libc::kill(pid, RAISE_SIGNAL) == 0 }
}

/// Evita que el contenido de la memoria de este proceso termine en disco o a la vista de otro programa: durante una
/// partida guarda la sesión de la cuenta. En Linux deja de ser "volcable" (`PR_SET_DUMPABLE = 0`): si el proceso
/// aborta no se escribe un volcado de memoria (systemd-coredump los guarda) y otro proceso del mismo usuario no
/// puede leerla con ptrace. No se hereda: Java arranca como cualquier programa. En el resto no cambia nada.
pub fn harden_process() {
    #[cfg(target_os = "linux")]
    // SAFETY: llamada al sistema sin punteros; si falla devuelve -1 y todo sigue igual.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
}

/// Hora local del sistema para un instante (`ms` desde la época Unix), como `new Date(ms)` de JavaScript:
/// `(hora, minuto, segundo)`. Si no se puede averiguar la zona horaria, en UTC.
pub fn local_clock(ms: i64) -> (u32, u32, u32) {
    let secs = ms.div_euclid(1000);
    system_local_clock(secs).unwrap_or_else(|| {
        let day = secs.rem_euclid(86_400) as u32;
        (day / 3600, day / 60 % 60, day % 60)
    })
}

#[cfg(unix)]
fn system_local_clock(secs: i64) -> Option<(u32, u32, u32)> {
    // SAFETY: `tm` es una estructura de C sin invariantes (todo ceros es válido) y `localtime_r` solo escribe en
    // ella; no usa memoria compartida, así que se puede llamar desde varios hilos.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let seconds = secs as libc::time_t;
    // SAFETY: los dos punteros son válidos durante la llamada.
    if unsafe { libc::localtime_r(&seconds, &mut tm) }.is_null() {
        return None;
    }
    Some((tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32))
}

/// Windows: de UTC a la hora local con las reglas de zona horaria vigentes en esa fecha.
#[cfg(windows)]
fn system_local_clock(secs: i64) -> Option<(u32, u32, u32)> {
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn FileTimeToSystemTime(file_time: *const FileTime, system_time: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(time_zone: *const std::ffi::c_void, universal: *const SystemTime, local: *mut SystemTime) -> i32;
    }
    /// Segundos entre el 1 de enero de 1601 (origen de FILETIME) y la época Unix.
    const EPOCH_GAP_SECS: i64 = 11_644_473_600;
    let ticks = u64::try_from(secs.checked_add(EPOCH_GAP_SECS)?).ok()?.checked_mul(10_000_000)?;
    let file_time = FileTime { low: ticks as u32, high: (ticks >> 32) as u32 };
    let (mut universal, mut local) = (SystemTime::default(), SystemTime::default());
    // SAFETY: las tres estructuras son válidas y del tamaño que espera la API; un puntero nulo en la zona horaria
    // pide la que está activa en el sistema.
    let converted = unsafe { FileTimeToSystemTime(&file_time, &mut universal) != 0 && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &universal, &mut local) != 0 };
    converted.then(|| (u32::from(local.hour), u32::from(local.minute), u32::from(local.second)))
}

#[cfg(not(any(unix, windows)))]
fn system_local_clock(_secs: i64) -> Option<(u32, u32, u32)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn local_clock_differs_from_utc_by_a_time_zone_offset() {
        // 1700000000 s = 22:13:20 UTC. Las zonas horarias difieren en múltiplos de 15 minutos: los segundos
        // coinciden y los minutos caen en 13, 28, 43 o 58 sea cual sea la de la máquina.
        let (hour, minute, second) = local_clock(1_700_000_000_123);
        assert!(hour < 24);
        assert!([13, 28, 43, 58].contains(&minute), "{minute}");
        assert_eq!(second, 20);
        assert_eq!(local_clock(-1).2, 59, "un instante anterior a 1970 no rompe la cuenta");
    }

    #[test]
    fn path_lists_lose_only_the_mount_entries() {
        let appdir = "/tmp/.mount_venusAbC";
        assert_eq!(scrub_path_list("/tmp/.mount_venusAbC/usr/bin:/usr/bin:/bin", appdir).as_deref(), Some("/usr/bin:/bin"));
        assert_eq!(scrub_path_list("/tmp/.mount_venusAbC/usr/lib:/tmp/.mount_venusAbC", appdir), None);
        assert_eq!(scrub_path_list("/usr/lib::/opt/lib", appdir).as_deref(), Some("/usr/lib:/opt/lib"));
        assert_eq!(scrub_path_list("/tmp/.mount_venusAbCd/otra", appdir).as_deref(), Some("/tmp/.mount_venusAbCd/otra"), "otro montaje no se toca");
        assert_eq!(scrub_path_list("/usr/bin", "/tmp/.mount_x/").as_deref(), Some("/usr/bin"));
    }

    #[test]
    fn env_changes_only_inside_an_appimage() {
        let outside: HashMap<&str, &str> = HashMap::from([("PATH", "/usr/bin"), ("LD_LIBRARY_PATH", "/opt/lib")]);
        assert!(appimage_env_changes(&|name| outside.get(name).map(|v| v.to_string())).is_empty());

        let inside: HashMap<&str, &str> = HashMap::from([
            ("APPDIR", "/tmp/.mount_venusAbC"),
            ("APPIMAGE", "/home/u/Venus.AppImage"),
            ("PATH", "/tmp/.mount_venusAbC/usr/bin:/usr/bin"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_venusAbC/usr/lib"),
            ("XDG_DATA_DIRS", "/usr/share"),
        ]);
        let changes = appimage_env_changes(&|name| inside.get(name).map(|v| v.to_string()));
        let get = |name: &str| changes.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone());
        assert_eq!(get("APPDIR"), Some(None));
        assert_eq!(get("OWD"), Some(None));
        assert_eq!(get("ARGV0"), Some(None));
        assert_eq!(get("PATH"), Some(Some("/usr/bin".to_string())));
        assert_eq!(get("LD_LIBRARY_PATH"), Some(None));
        assert_eq!(get("XDG_DATA_DIRS"), None, "sin cambios no se toca");
        assert_eq!(get("APPIMAGE"), None, "APPIMAGE se conserva");
    }

    #[test]
    fn own_process_is_alive_and_absurd_pids_are_not() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
        assert!(!pid_alive(u32::MAX));
        assert!(!signal_group(0, false));
    }

    #[test]
    fn process_name_of_self() {
        assert!(process_name(std::process::id()).is_some_and(|name| !name.is_empty()));
        assert_eq!(process_name(u32::MAX), None);
    }

    #[test]
    fn file_name_is_the_last_component() {
        assert_eq!(file_name_of("/Applications/Venus Launcher.app/Contents/MacOS/Venus Launcher").as_deref(), Some("Venus Launcher"));
        assert_eq!(file_name_of(r"C:\Program Files\Venus Launcher\Venus Launcher.exe").as_deref(), Some("Venus Launcher.exe"));
        assert_eq!(file_name_of("venus-performance").as_deref(), Some("venus-performance"));
        assert_eq!(file_name_of(""), None);
        assert_eq!(file_name_of("/carpeta/"), None);
    }
}
