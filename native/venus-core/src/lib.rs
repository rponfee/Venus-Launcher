//! Núcleo sin interfaz del modo Performance de Venus Launcher X.
//! Sigue el contrato del launcher de Electron (docs/contrato): misma carpeta de datos, mismos archivos.
//!
//! Mapa de módulos:
//! - Base terminada: [`model`] (tipos compartidos), [`jsonio`] (JSON atómico), [`paths`] (carpeta de datos),
//!   [`rules`] (reglas y sustitución de los JSON de versión), [`instances`] (lectura de instancias),
//!   [`osproc`] (utilidades de procesos).
//! - Módulos de trabajo: [`settings`], [`sessions`], [`versions`], [`files`], [`prepare`], [`java`], [`jvm`],
//!   [`accounts`], [`launch`], [`process`], [`modes`]. Cada uno depende de la base y de la API pública de los demás,
//!   nunca de sus detalles internos.
//! - [`engine`]: la fachada [`Engine`], lo único que usan los front-ends (la ventana y la CLI `venus`).

pub mod accounts;
pub mod engine;
pub mod files;
pub mod instances;
pub mod java;
pub mod jsonio;
pub mod jvm;
pub mod launch;
pub mod model;
pub mod modes;
pub mod osproc;
pub mod paths;
pub mod prepare;
pub mod process;
pub mod rules;
pub mod sessions;
pub mod settings;
pub mod versions;

use std::path::Path;

// Fachada: con estos nombres alcanza para escribir un front-end; el resto de `model` queda para casos puntuales.
pub use engine::Engine;
pub use instances::format_playtime;
pub use model::{
    AccountKind, AccountState, AccountSummary, AccountsView, CancelFlag, DoctorCheck, DoctorStatus, DownloadProgress, Error, ErrorCode, Event, Events, ExitInfo, FileCheck,
    HandoverArgs, Instance, LaunchPlan, LauncherMode, LogLevel, LogLine, NeedsQualityReason, Playability, QualityStatus, Result, Stage,
};
pub use paths::{app_data_dir, data_root, Paths};

/// Versión de este núcleo (la del workspace).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Versión del launcher de Electron con el que se compiló este binario (`version` de su package.json, que es lo
/// que devuelve `app.getVersion()`); la deja `build.rs`. `None` si el crate se compiló fuera del proyecto.
pub const LAUNCHER_VERSION: Option<&str> = option_env!("VENUS_LAUNCHER_VERSION");

/// Argumento con el que el modo Calidad comprueba que el binario de la ventana arranca (protocolo §5.4).
pub const SELFCHECK_FLAG: &str = "--selfcheck";

/// Respuesta a [`SELFCHECK_FLAG`]: la ventana la escribe sola en stdout y sale con código 0, sin abrirse, sin leer
/// la carpeta de datos y sin tomar el candado.
pub fn selfcheck_line() -> String {
    format!("VENUS-PERF OK {VERSION} protocol={}", model::PROTOCOL_VERSION)
}

/// Instancias de una raíz de datos en el orden de la interfaz (favoritas primero, después la jugada más
/// reciente). Solo lee.
pub fn list_instances(root: &Path) -> Vec<Instance> {
    instances::list_for_ui(&Paths::new(root))
}

#[cfg(test)]
pub(crate) mod testutil {
    //! Carpetas temporales para las pruebas. Van bajo `std::env::temp_dir()` (respeta `TMPDIR`), nunca en la
    //! carpeta de datos real.
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Carpeta vacía y única que se borra al soltarla.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new(label: &str) -> Self {
            let unique = format!("venus-core-{label}-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed));
            let dir = std::env::temp_dir().join(unique);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("no se pudo crear la carpeta temporal de la prueba");
            TempDir(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La forma que espera `parseSelfcheck` (src/main/modules/launchmode/binary.js): `VENUS-PERF OK <versión sin
    /// espacios> protocol=<número>`.
    #[test]
    fn selfcheck_line_has_the_shape_electron_parses() {
        let line = selfcheck_line();
        let words: Vec<&str> = line.split(' ').collect();
        assert_eq!(words[..2], ["VENUS-PERF", "OK"]);
        assert_eq!(words[2], VERSION);
        assert_eq!(words[3], "protocol=1");
        assert_eq!(words.len(), 4);
    }

    #[test]
    fn missing_folder_gives_empty_list() {
        assert!(list_instances(Path::new("/no/existe/venus")).is_empty());
    }
}
