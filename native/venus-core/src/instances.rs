//! Instancias: lectura de `instances/<id>/venus-instance.json`, orden de la lista y si se pueden lanzar acá.
//! Fuente: src/main/core/instances.js (list: 116-131; esquema: 269-294; marcador: 386-416).
//!
//! Este módulo solo lee. Lo que cambia al jugar (lastPlayed, playtime, launches) lo escribe `sessions`.

use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::jsonio;
use crate::model::{Error, ErrorCode, Instance, InstanceMemory, InstanceWindow, JavaPrefs, NeedsQualityReason, Playability, PreparedMarker, Result};
use crate::paths::{valid_segment, valid_version_id, Paths};
use crate::settings;

fn text(json: &Value, key: &str) -> String {
    json.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Texto no vacío, o `None` (valor ausente, nulo o de otro tipo).
fn opt_text(json: &Value, key: &str) -> Option<String> {
    json.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Número entero; acepta decimales (JavaScript no distingue) y da 0 si falta o no es un número.
fn number(json: &Value, key: &str) -> i64 {
    match json.get(key) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        _ => 0,
    }
}

/// Megabytes o píxeles con la misma regla que los ajustes globales (`settings::whole_positive`): un número o un
/// texto numérico mayor que 0, sin decimales; lo demás vale 0 ("sin dato").
fn unsigned(json: &Value, key: &str) -> u32 {
    json.get(key).map_or(0, settings::whole_positive)
}

/// Verdadero como en un `if` de JavaScript: Electron pregunta `instance.memory?.override`, `win.fullscreen`,
/// `inst.installed`... sin exigir un booleano (game.js:198-199, launch.js:211, instances.js:473).
fn flag(json: &Value, key: &str) -> bool {
    json.get(key).is_some_and(settings::truthy)
}

/// Convierte el JSON de una instancia. `id` es el nombre de la carpeta, que manda sobre el `id` del archivo.
pub fn parse(id: &str, dir: PathBuf, json: &Value) -> Instance {
    let empty = Value::Null;
    let memory = json.get("memory").unwrap_or(&empty);
    let java = json.get("java").unwrap_or(&empty);
    let window = json.get("window").unwrap_or(&empty);
    let name = match text(json, "name") {
        name if name.is_empty() => id.to_string(),
        name => name,
    };
    Instance {
        id: id.to_string(),
        dir,
        name,
        mc_version: text(json, "mcVersion"),
        loader: text(json, "loader"),
        loader_version: text(json, "loaderVersion"),
        preset: opt_text(json, "preset"),
        version_id: opt_text(json, "versionId"),
        installed: flag(json, "installed"),
        icon: opt_text(json, "icon"),
        group: opt_text(json, "group"),
        memory: InstanceMemory { custom: flag(memory, "override"), min: unsigned(memory, "min"), max: unsigned(memory, "max") },
        java: JavaPrefs { path: text(java, "path"), args: text(java, "args"), preset: opt_text(java, "preset") },
        window: InstanceWindow { custom: flag(window, "override"), width: unsigned(window, "width"), height: unsigned(window, "height"), fullscreen: flag(window, "fullscreen") },
        created: number(json, "created"),
        last_played: number(json, "lastPlayed"),
        playtime: number(json, "playtime"),
        launches: number(json, "launches"),
        favorite: flag(json, "favorite"),
        tags: json.get("tags").and_then(Value::as_array).map(|tags| tags.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
        cover: opt_text(json, "cover"),
        from_pack: json.get("modrinth").is_some_and(|modrinth| flag(modrinth, "pack")) || flag(json, "pack"),
    }
}

/// Todas las instancias, en el orden del núcleo de Electron: `lastPlayed` descendente y después `created`
/// descendente (instances.js:131). Las carpetas sin `venus-instance.json` legible se omiten.
pub fn list(paths: &Paths) -> Vec<Instance> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(paths.instances()) else {
        return out;
    };
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !valid_segment(&id) || !entry.path().is_dir() {
            continue;
        }
        if let Ok(Some(json @ Value::Object(_))) = jsonio::read_opt(&paths.instance_meta(&id)) {
            out.push(parse(&id, paths.instance(&id), &json));
        }
    }
    out.sort_by(|a, b| b.last_played.cmp(&a.last_played).then(b.created.cmp(&a.created)).then_with(|| a.id.cmp(&b.id)));
    out
}

/// Orden de la interfaz: favoritas primero y, dentro de cada grupo, el orden de [`list`]
/// (catalog.js:207-212, 224-237).
pub fn list_for_ui(paths: &Paths) -> Vec<Instance> {
    let mut out = list(paths);
    out.sort_by_key(|instance| std::cmp::Reverse(instance.favorite));
    out
}

/// Una instancia por id. `Err(InstanceNotFound)` si el id no es válido o no hay archivo de metadatos.
pub fn load(paths: &Paths, id: &str) -> Result<Instance> {
    let not_found = || Error::new(ErrorCode::InstanceNotFound, format!("No existe la instancia «{id}».")).with_detail(id);
    if !valid_segment(id) {
        return Err(not_found());
    }
    match jsonio::read_opt(&paths.instance_meta(id))? {
        Some(json @ Value::Object(_)) => Ok(parse(id, paths.instance(id), &json)),
        _ => Err(not_found()),
    }
}

/// Archivo del control parental de Electron, dentro de `data/` (src/main/modules/family.js:23).
pub const FAMILY_FILE: &str = "family.json";

/// Verdadero si el control parental de Electron está activado: `data/family.json` es un objeto con `enabled`
/// verdadero. Se lee como lo hace family.js:143-150: un archivo ausente o ilegible cuenta como "sin control"
/// (en el modo Calidad pasa lo mismo, así que cambiar de modo no agrega ninguna forma de saltearlo).
pub fn parental_control_enabled(paths: &Paths) -> bool {
    matches!(jsonio::read_opt(&paths.data(FAMILY_FILE)), Ok(Some(family @ Value::Object(_))) if flag(&family, "enabled"))
}

/// Si la instancia se puede lanzar desde el modo Rendimiento: el control parental tiene que estar desactivado (sus
/// límites de horas y de horario solo los aplica Electron, family.js:173-176), y la instancia tiene que estar
/// instalada por el modo Calidad (`installed`, `versionId` y su JSON en disco, instances.js:473) y usar un loader
/// del MVP.
pub fn playability(paths: &Paths, instance: &Instance) -> Playability {
    if parental_control_enabled(paths) {
        return Playability::NeedsQuality(NeedsQualityReason::ParentalControl);
    }
    if !instance.loader_kind().in_mvp() {
        return Playability::NeedsQuality(NeedsQualityReason::UnsupportedLoader(instance.loader.clone()));
    }
    let Some(version_id) = instance.version_id.as_deref().filter(|_| instance.installed) else {
        return Playability::NeedsQuality(NeedsQualityReason::NotInstalled);
    };
    if !valid_version_id(version_id) || !paths.version_json(version_id).is_file() {
        return Playability::NeedsQuality(NeedsQualityReason::MissingVersionJson);
    }
    Playability::Ready
}

/// Marcador de arranque rápido de Electron, o `None` si falta, no se puede leer o es de otra versión de formato
/// (instances.js:392-395). Nunca se escribe desde acá.
pub fn read_prepared(paths: &Paths, id: &str) -> Option<PreparedMarker> {
    let json = jsonio::read_opt(&paths.prepared_marker(id)).ok()??;
    if json.get("v").and_then(Value::as_i64) != Some(1) {
        return None;
    }
    Some(PreparedMarker {
        version_id: opt_text(&json, "versionId")?,
        hash: opt_text(&json, "hash")?,
        verified_at: json.get("verifiedAt").and_then(Value::as_i64)?,
        java_path: opt_text(&json, "javaPath"),
        java_component: opt_text(&json, "javaComponent"),
        java_arch: opt_text(&json, "javaArch"),
    })
}

/// Tiempo jugado para mostrar: "3 h 20 min". `ms` es `playtime` de la instancia (milisegundos).
pub fn format_playtime(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LoaderKind;
    use crate::testutil::TempDir;
    use serde_json::json;

    /// Las 23 claves de `create()` en su orden, con datos inventados.
    fn full_meta() -> Value {
        json!({
            "id": "otro-id", "name": "Fabric de prueba", "mcVersion": "26.2", "loader": "fabric", "loaderVersion": "0.20.1",
            "preset": null, "versionId": "fabric-loader-0.20.1-26.2", "installed": true, "icon": null, "group": null,
            "memory": {"override": true, "min": 1024, "max": 6144},
            "java": {"path": "", "args": "-Dprueba=1"},
            "window": {"override": false, "width": 0, "height": 0, "fullscreen": false},
            "created": 1_700_000_000_000i64, "lastPlayed": 1_700_000_500_000i64, "playtime": 12_000_000, "launches": 4,
            "modrinth": {"projects": {}, "pack": null}, "cover": null, "coverAt": null, "tags": ["pvp", 5], "favorite": true,
            "notes": {"text": "", "tasks": []}
        })
    }

    fn write_instance(paths: &Paths, id: &str, meta: &Value) {
        fs::create_dir_all(paths.instance(id)).unwrap();
        jsonio::write(&paths.instance_meta(id), meta).unwrap();
    }

    #[test]
    fn parse_reads_every_field() {
        let inst = parse("fabric-26.2", PathBuf::from("/r/instances/fabric-26.2"), &full_meta());
        assert_eq!(inst.id, "fabric-26.2", "manda el nombre de la carpeta");
        assert_eq!(inst.name, "Fabric de prueba");
        assert_eq!(inst.loader_kind(), LoaderKind::Fabric);
        assert_eq!(inst.version_id.as_deref(), Some("fabric-loader-0.20.1-26.2"));
        assert!(inst.installed && inst.favorite);
        assert_eq!(inst.memory, InstanceMemory { custom: true, min: 1024, max: 6144 });
        assert_eq!(inst.java, JavaPrefs { path: String::new(), args: "-Dprueba=1".into(), preset: None });
        assert!(!inst.window.custom);
        assert_eq!((inst.created, inst.last_played, inst.playtime, inst.launches), (1_700_000_000_000, 1_700_000_500_000, 12_000_000, 4));
        assert_eq!(inst.tags, vec!["pvp"]);
        assert_eq!(inst.preset, None);
        assert!(!inst.from_pack);
        assert_eq!(inst.stats_loader(), "fabric");
    }

    #[test]
    fn parse_tolerates_missing_and_odd_values() {
        let inst = parse("vacia", PathBuf::from("/x"), &json!({}));
        assert_eq!(inst.name, "vacia");
        assert_eq!(inst.loader_kind(), LoaderKind::Vanilla);
        assert_eq!(inst.version_id, None);
        assert!(!inst.installed);
        assert_eq!(inst.memory, InstanceMemory::default());

        let odd = parse(
            "rara",
            PathBuf::from("/x"),
            &json!({"preset": "iris", "loader": "fabric", "playtime": 1500.7, "memory": {"override": true, "min": -5, "max": "mucho"}, "java": {"preset": "zgc"}, "modrinth": {"pack": {"id": "abc"}}, "versionId": ""}),
        );
        assert_eq!(odd.stats_loader(), "iris");
        assert_eq!(odd.playtime, 1500);
        assert_eq!(odd.memory, InstanceMemory { custom: true, min: 0, max: 0 });
        assert_eq!(odd.java.preset.as_deref(), Some("zgc"));
        assert!(odd.from_pack);
        assert_eq!(odd.version_id, None);
    }

    /// Un venus-instance.json editado a mano: Electron usa la veracidad de JavaScript y `wholeNumber` de launch.js.
    #[test]
    fn memory_and_window_follow_the_javascript_rules() {
        let parsed = |meta: Value| parse("x", PathBuf::from("/x"), &meta);
        let by_number = parsed(json!({"memory": {"override": 1, "min": 512, "max": 3072}, "window": {"override": 1, "width": 1600, "height": 900, "fullscreen": 1}}));
        assert_eq!(by_number.memory, InstanceMemory { custom: true, min: 512, max: 3072 });
        assert_eq!(by_number.window, InstanceWindow { custom: true, width: 1600, height: 900, fullscreen: true });

        let by_text = parsed(json!({"memory": {"override": "true", "min": "2048", "max": " 6144 "}, "window": {"override": "si", "width": "1600", "height": "900", "fullscreen": "no"}}));
        assert_eq!(by_text.memory, InstanceMemory { custom: true, min: 2048, max: 6144 });
        assert_eq!(by_text.window, InstanceWindow { custom: true, width: 1600, height: 900, fullscreen: true }, "un texto no vacío es verdadero");

        let fractions = parsed(json!({"memory": {"override": true, "min": 2048.7, "max": 3072.2}, "window": {"override": true, "width": 1280.5, "height": 720.25}}));
        assert_eq!((fractions.memory.min, fractions.memory.max), (2048, 3072), "sin la parte decimal, como launch.js");
        assert_eq!((fractions.window.width, fractions.window.height), (1280, 720));

        let nothing = parsed(json!({"memory": {"override": 0, "min": -256, "max": true}, "window": {"override": "", "width": -1280, "height": [720], "fullscreen": null}, "installed": 1, "favorite": "sí"}));
        assert_eq!(nothing.memory, InstanceMemory::default());
        assert_eq!(nothing.window, InstanceWindow::default());
        assert!(nothing.installed && nothing.favorite);
        assert_eq!(parsed(json!({"memory": {"max": 5_000_000_000u64}})).memory.max, u32::MAX);
    }

    #[test]
    fn list_orders_and_skips_unreadable_folders() {
        let tmp = TempDir::new("instancias-lista");
        let paths = Paths::new(tmp.path());
        assert!(list(&paths).is_empty(), "sin carpeta instances/");

        write_instance(&paths, "vieja", &json!({"name": "Vieja", "lastPlayed": 100, "created": 1}));
        write_instance(&paths, "reciente", &json!({"name": "Reciente", "lastPlayed": 900, "created": 2}));
        write_instance(&paths, "nunca-a", &json!({"name": "A", "lastPlayed": 0, "created": 50}));
        write_instance(&paths, "nunca-b", &json!({"name": "B", "lastPlayed": 0, "created": 60, "favorite": true}));
        fs::create_dir_all(paths.instance("sin-meta")).unwrap();
        fs::create_dir_all(paths.instance("rota")).unwrap();
        fs::write(paths.instance_meta("rota"), "{ no es json").unwrap();
        fs::create_dir_all(paths.instance("no-objeto")).unwrap();
        fs::write(paths.instance_meta("no-objeto"), "null").unwrap();
        fs::write(paths.instances().join("archivo.txt"), "x").unwrap();
        fs::write(paths.instance("vieja").join("venus-instance.json.123.abcd1234.tmp"), "{}").unwrap();

        let ids: Vec<String> = list(&paths).into_iter().map(|i| i.id).collect();
        assert_eq!(ids, vec!["reciente", "vieja", "nunca-b", "nunca-a"]);
        let ui: Vec<String> = list_for_ui(&paths).into_iter().map(|i| i.id).collect();
        assert_eq!(ui, vec!["nunca-b", "reciente", "vieja", "nunca-a"], "favoritas primero");
    }

    /// `cleanName(...).slice(0, 60)` de instances.js puede partir un emoji: Electron guarda `\ud83d` y lo vuelve a
    /// leer. La instancia tiene que seguir en la lista.
    #[test]
    fn a_name_cut_in_the_middle_of_an_emoji_is_still_listed() {
        let tmp = TempDir::new("instancias-sustituto");
        let paths = Paths::new(tmp.path());
        fs::create_dir_all(paths.instance("pack")).unwrap();
        fs::write(paths.instance_meta("pack"), "{\n  \"name\": \"Mi pack \\ud83d\",\n  \"group\": \"Favoritos \\ud83d\",\n  \"loader\": \"forge\"\n}").unwrap();
        let listed = list(&paths);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Mi pack \u{fffd}");
        assert_eq!(load(&paths, "pack").unwrap().group.as_deref(), Some("Favoritos \u{fffd}"));
    }

    #[test]
    fn load_and_not_found() {
        let tmp = TempDir::new("instancias-load");
        let paths = Paths::new(tmp.path());
        write_instance(&paths, "fabric-26.2", &full_meta());
        let inst = load(&paths, "fabric-26.2").unwrap();
        assert_eq!(inst.dir, paths.instance("fabric-26.2"));
        assert_eq!(load(&paths, "no-existe").unwrap_err().code, ErrorCode::InstanceNotFound);
        assert_eq!(load(&paths, "../fuera").unwrap_err().code, ErrorCode::InstanceNotFound);
        fs::create_dir_all(paths.instance("rota")).unwrap();
        fs::write(paths.instance_meta("rota"), "{").unwrap();
        assert_eq!(load(&paths, "rota").unwrap_err().code, ErrorCode::CorruptFile);
    }

    #[test]
    fn playability_rules() {
        let tmp = TempDir::new("instancias-jugable");
        let paths = Paths::new(tmp.path());
        let mut inst = parse("fabric-26.2", paths.instance("fabric-26.2"), &full_meta());
        assert_eq!(playability(&paths, &inst), Playability::NeedsQuality(NeedsQualityReason::MissingVersionJson));

        let version_json = paths.version_json("fabric-loader-0.20.1-26.2");
        fs::create_dir_all(version_json.parent().unwrap()).unwrap();
        fs::write(&version_json, "{}").unwrap();
        assert_eq!(playability(&paths, &inst), Playability::Ready);

        inst.installed = false;
        assert_eq!(playability(&paths, &inst), Playability::NeedsQuality(NeedsQualityReason::NotInstalled));
        inst.installed = true;
        inst.version_id = None;
        assert_eq!(playability(&paths, &inst), Playability::NeedsQuality(NeedsQualityReason::NotInstalled));
        inst.version_id = Some("../../fuera".into());
        assert_eq!(playability(&paths, &inst), Playability::NeedsQuality(NeedsQualityReason::MissingVersionJson));
        inst.loader = "optifine".into();
        assert_eq!(playability(&paths, &inst), Playability::NeedsQuality(NeedsQualityReason::UnsupportedLoader("optifine".into())));
    }

    /// Con el control parental de Electron activado no se juega desde acá: cambiar de modo no puede saltearlo.
    #[test]
    fn parental_control_sends_every_instance_to_quality_mode() {
        let tmp = TempDir::new("instancias-familia");
        let paths = Paths::new(tmp.path());
        let inst = parse("fabric-26.2", paths.instance("fabric-26.2"), &full_meta());
        let version_json = paths.version_json("fabric-loader-0.20.1-26.2");
        fs::create_dir_all(version_json.parent().unwrap()).unwrap();
        fs::write(&version_json, "{}").unwrap();
        assert_eq!(playability(&paths, &inst), Playability::Ready);

        // La forma que escribe family.js:183.
        let family = paths.data(FAMILY_FILE);
        jsonio::write(&family, &json!({"version": 1, "enabled": true, "config": {"dailyMinutes": 60}, "pin": {"hash": "x"}, "attempts": {}, "usage": null})).unwrap();
        assert!(parental_control_enabled(&paths));
        assert_eq!(playability(&paths, &inst), Playability::NeedsQuality(NeedsQualityReason::ParentalControl));
        assert!(NeedsQualityReason::ParentalControl.message().contains("control parental"));
        // Va antes que cualquier otro motivo.
        let optifine = Instance { loader: "optifine".into(), ..inst.clone() };
        assert_eq!(playability(&paths, &optifine), Playability::NeedsQuality(NeedsQualityReason::ParentalControl));

        // Desactivado, o un archivo que Electron tampoco toma (family.js:146-150): sin control.
        for off in [r#"{"version": 1, "enabled": false}"#, r#"{"enabled": 0}"#, "{}", "[true]", "{ roto", ""] {
            fs::write(&family, off).unwrap();
            assert!(!parental_control_enabled(&paths), "{off:?}");
            assert_eq!(playability(&paths, &inst), Playability::Ready, "{off:?}");
        }
        fs::write(&family, r#"{"enabled": 1}"#).unwrap();
        assert!(parental_control_enabled(&paths), "verdadero como en un `if` de JavaScript");
    }

    #[test]
    fn prepared_marker_is_read_only_when_valid() {
        let tmp = TempDir::new("instancias-marcador");
        let paths = Paths::new(tmp.path());
        assert_eq!(read_prepared(&paths, "x"), None);
        let file = paths.prepared_marker("x");
        jsonio::write(&file, &json!({"v": 1, "versionId": "26.2", "hash": "abc", "verifiedAt": 123, "javaPath": "/java", "javaComponent": "java-runtime-epsilon", "javaArch": null})).unwrap();
        let marker = read_prepared(&paths, "x").unwrap();
        assert_eq!(marker.version_id, "26.2");
        assert_eq!(marker.java_path.as_deref(), Some("/java"));
        assert_eq!(marker.java_arch, None);
        jsonio::write(&file, &json!({"v": 2, "versionId": "26.2", "hash": "abc", "verifiedAt": 123})).unwrap();
        assert_eq!(read_prepared(&paths, "x"), None, "otra versión de formato se ignora");
    }

    #[test]
    fn playtime_text() {
        assert_eq!(format_playtime(0), "0 min");
        assert_eq!(format_playtime(-5), "0 min");
        assert_eq!(format_playtime(59 * 60_000), "59 min");
        assert_eq!(format_playtime(3_600_000), "1 h");
        assert_eq!(format_playtime(3 * 3_600_000 + 20 * 60_000 + 5_000), "3 h 20 min");
    }
}
