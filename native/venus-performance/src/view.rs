//! Lo que la ventana muestra, ya leído del núcleo y convertido a texto. Sin tipos de Slint: un hilo de trabajo lo
//! arma y se lo pasa a la interfaz.

use venus_core::{format_playtime, AccountKind, AccountState, DownloadProgress, Engine, Error, ErrorCode, ExitInfo, HandoverArgs, Instance, Playability, Result, Stage};

/// Tono de la línea de estado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Ok,
    Error,
}

/// Una tarjeta de la lista.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceRow {
    pub id: String,
    pub name: String,
    pub loader: String,
    /// "Fabric · 26.2".
    pub version: String,
    pub played: String,
    /// Por qué no se puede lanzar desde este modo; `None` si está lista.
    pub blocked: Option<String>,
}

/// La cuenta activa: solo el nombre visible y el tipo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLine {
    pub name: String,
    pub kind: String,
    /// Por qué no se puede jugar con ella; `None` si está lista.
    pub problem: Option<String>,
}

/// Todo lo que se relee del disco para dibujar la ventana.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub instances: Vec<InstanceRow>,
    /// Instancia a elegir cuando la ventana todavía no tiene ninguna elegida.
    pub suggested: Option<String>,
    pub account: AccountLine,
    /// Por qué no se puede pasar al modo Calidad; `None` si se conoce su ejecutable.
    pub quality_problem: Option<String>,
}

impl Snapshot {
    /// Solo lee: instancias, cuenta activa, ajustes y dónde está el modo Calidad.
    pub fn load(engine: &Engine, handover: &HandoverArgs) -> Snapshot {
        let instances = engine.instances();
        let remembered = engine.settings().ok().and_then(|settings| settings.selected_instance);
        Snapshot {
            suggested: suggested_instance(&instances, remembered.as_deref()),
            instances: instances.iter().map(|instance| instance_row(engine, instance)).collect(),
            account: account_line(engine),
            quality_problem: venus_core::modes::find_quality(engine.paths(), handover).err().map(|err| err.message),
        }
    }
}

/// La última instancia jugada, en cualquiera de los dos modos; si no se jugó ninguna, la que quedó elegida en el
/// modo Calidad. (Este modo no escribe `selectedInstance`: solo el modo Calidad guarda los ajustes.)
fn suggested_instance(instances: &[Instance], remembered: Option<&str>) -> Option<String> {
    let last_played = instances.iter().filter(|instance| instance.last_played > 0).max_by_key(|instance| instance.last_played);
    let remembered = || instances.iter().find(|instance| Some(instance.id.as_str()) == remembered);
    last_played.or_else(remembered).map(|instance| instance.id.clone())
}

fn instance_row(engine: &Engine, instance: &Instance) -> InstanceRow {
    InstanceRow {
        id: instance.id.clone(),
        name: instance.name.clone(),
        loader: instance.loader.clone(),
        version: format!("{} · {}", loader_label(&instance.loader), instance.mc_version),
        played: if instance.last_played > 0 { format_playtime(instance.playtime) } else { "Sin jugar".to_string() },
        blocked: match engine.playability(instance) {
            Playability::Ready => None,
            Playability::NeedsQuality(reason) => Some(reason.message()),
        },
    }
}

fn account_line(engine: &Engine) -> AccountLine {
    let view = match engine.accounts() {
        Ok(view) => view,
        Err(err) => return AccountLine { name: "Sin cuenta".into(), kind: "No se pudo leer".into(), problem: Some(err.message) },
    };
    let Some(active) = view.active_account() else {
        return AccountLine { name: "Sin cuenta".into(), kind: "Agregala en el modo Calidad".into(), problem: Some("No hay ninguna cuenta. Agregá una en el modo Calidad.".into()) };
    };
    let kind = match active.kind {
        AccountKind::Msa => "Microsoft",
        AccountKind::Offline => "Sin conexión",
    };
    match active.state {
        AccountState::Ready => AccountLine { name: active.name.clone(), kind: kind.into(), problem: None },
        AccountState::NeedsQuality(_) => AccountLine {
            name: active.name.clone(),
            kind: format!("{kind} · sesión vencida"),
            problem: Some("La cuenta necesita iniciar sesión de nuevo. Abrí el modo Calidad.".into()),
        },
    }
}

pub fn loader_label(loader: &str) -> &str {
    match loader {
        "" | "vanilla" => "Vanilla",
        "fabric" => "Fabric",
        "quilt" => "Quilt",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        other => other,
    }
}

/// Color del loader (src/renderer/js/ui.js:500-510); lo desconocido va con el de vanilla.
pub fn loader_rgb(loader: &str) -> (u8, u8, u8) {
    match loader {
        "fabric" => (0xdb, 0xb9, 0x8d),
        "forge" => (0x6f, 0x8c, 0xff),
        "neoforge" => (0xff, 0x8a, 0x3d),
        "quilt" => (0xb8, 0x84, 0xf0),
        _ => (0x5f, 0xae, 0x4d),
    }
}

/// Primera letra del nombre, en mayúscula, para el cuadro de la cuenta.
pub fn initial(name: &str) -> String {
    name.chars().find(|c| c.is_alphanumeric()).map_or_else(|| "?".to_string(), |c| c.to_uppercase().collect())
}

pub fn stage_text(stage: Stage) -> &'static str {
    match stage {
        Stage::Resolving => "Leyendo la instancia…",
        Stage::Verifying => "Comprobando archivos…",
        Stage::Downloading => "Bajando lo que falta…",
        Stage::Java => "Eligiendo Java…",
        Stage::Account => "Preparando la cuenta…",
        Stage::Natives => "Preparando la carpeta del juego…",
        Stage::Starting => "Abriendo el juego…",
    }
}

/// Avance entre 0 y 1: por bytes si se conocen todos los tamaños, si no por archivos. Negativo si no se sabe.
pub fn progress_fraction(progress: &DownloadProgress) -> f32 {
    let (done, total) = if progress.total_bytes > 0 { (progress.done_bytes, progress.total_bytes) } else { (progress.done_files, progress.total_files) };
    if total == 0 {
        -1.0
    } else {
        (done as f64 / total as f64).clamp(0.0, 1.0) as f32
    }
}

pub fn progress_text(progress: &DownloadProgress) -> String {
    format!("{}: {} de {} archivos", progress.label, progress.done_files, progress.total_files)
}

/// Texto de un error para la línea de estado. `message` ya viene en español y sin secretos (contrato del núcleo);
/// `detail` es un dato técnico y no se muestra.
pub fn error_text(err: &Error) -> String {
    if err.needs_quality() && !err.message.contains("modo Calidad") {
        format!("{} Abrí el modo Calidad para resolverlo.", err.message)
    } else {
        err.message.clone()
    }
}

/// Cómo terminó un intento de jugar: tono, texto y si el juego llegó a abrirse y falló.
pub fn outcome_text(result: &Result<ExitInfo>) -> (Tone, String, bool) {
    match result {
        // `crashed` siempre trae código: una señal o el botón Detener no cuentan como error.
        Ok(ExitInfo { crashed: true, code: Some(code), .. }) => (Tone::Error, format!("El juego se cerró con un error (código {code})."), true),
        Ok(exit) => {
            let minutes = (exit.ended_at - exit.started_at).max(0) / 60_000;
            let played = if minutes == 0 { "menos de un minuto".to_string() } else { format_playtime(minutes * 60_000) };
            (Tone::Ok, format!("Partida terminada: {played}."), false)
        }
        Err(err) if err.code == ErrorCode::Cancelled => (Tone::Info, "Preparación cancelada.".to_string(), false),
        Err(err) => (Tone::Error, error_text(err), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(done_files: u64, total_files: u64, done_bytes: u64, total_bytes: u64) -> DownloadProgress {
        DownloadProgress { label: "Recursos".into(), done_files, total_files, done_bytes, total_bytes }
    }

    #[test]
    fn progress_uses_bytes_when_sizes_are_known() {
        assert_eq!(progress_fraction(&progress(1, 10, 500, 1000)), 0.5);
        assert_eq!(progress_fraction(&progress(3, 4, 0, 0)), 0.75);
        assert_eq!(progress_fraction(&progress(0, 0, 0, 0)), -1.0);
        assert_eq!(progress_fraction(&progress(1, 1, 2000, 1000)), 1.0);
        assert_eq!(progress_text(&progress(3, 4, 0, 0)), "Recursos: 3 de 4 archivos");
    }

    #[test]
    fn initial_is_the_first_letter_in_uppercase() {
        assert_eq!(initial("jugadorPrueba"), "J");
        assert_eq!(initial("_ñandú"), "Ñ");
        assert_eq!(initial(""), "?");
    }

    #[test]
    fn errors_point_to_quality_mode_once() {
        let missing = Error::new(ErrorCode::VersionMissing, "La versión x no existe o no está instalada");
        assert_eq!(error_text(&missing), "La versión x no existe o no está instalada Abrí el modo Calidad para resolverlo.");
        let expired = Error::new(ErrorCode::SessionExpired, "La cuenta necesita iniciar sesión de nuevo. Abrí el modo Calidad.");
        assert_eq!(error_text(&expired), expired.message);
        let download = Error::new(ErrorCode::Download, "No se pudo bajar un archivo.").with_detail("dato técnico");
        assert_eq!(error_text(&download), "No se pudo bajar un archivo.");
    }

    #[test]
    fn outcomes_have_a_tone_and_a_text() {
        let quick = Ok(ExitInfo::new(Some(0), false, 1_000, 31_000));
        assert_eq!(outcome_text(&quick), (Tone::Ok, "Partida terminada: menos de un minuto.".into(), false));
        let long = Ok(ExitInfo::new(Some(0), false, 0, 3 * 3_600_000 + 20 * 60_000 + 5_000));
        assert_eq!(outcome_text(&long), (Tone::Ok, "Partida terminada: 3 h 20 min.".into(), false));
        let crashed = Ok(ExitInfo::new(Some(1), false, 0, 5_000));
        assert_eq!(outcome_text(&crashed), (Tone::Error, "El juego se cerró con un error (código 1).".into(), true));
        let cancelled = Err(Error::new(ErrorCode::Cancelled, "Operación cancelada."));
        assert_eq!(outcome_text(&cancelled), (Tone::Info, "Preparación cancelada.".into(), false));
    }
}
