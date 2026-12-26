//! Registro de una partida terminada, exactamente como lo hace Electron al cerrar el juego.
//! Fuente: src/main/core/game.js:230-259, src/main/core/stats.js (fresh: 70-72; cleanSession: 84-101;
//! accumulate: 122-154; migrate: 156-167; trim: 205-212; recordSession: 222-235; countFailedLaunch: 254-261),
//! src/main/modules/statsplus.js:262-277 y docs/contrato/instancias.md §5.
//!
//! Solo se llama con el candado de modo tomado (el modo Calidad cerrado): Electron guarda stats.json desde una
//! copia en memoria y pisaría lo que se escriba con él abierto.
//!
//! De stats.json solo se toca lo que hace falta (la sesión nueva, el contador, el recorte): lo demás queda como
//! está y Electron lo normaliza con su `migrate` la próxima vez que lo carga.

use serde_json::{json, Map, Value};

use crate::instances;
use crate::jsonio;
use crate::model::{now_ms, Instance, Result, SessionRecord};
use crate::paths::{valid_segment, Paths};

/// Nombre del archivo de estadísticas dentro de `data/`.
pub const STATS_FILE: &str = "stats.json";
/// Máximo de sesiones en `sessions[]`; las más viejas se resumen en `archived` (stats.js:12, 205-212).
pub const MAX_SESSIONS: usize = 10_000;

const HOUR_MS: f64 = 3_600_000.0;
/// Una sesión más larga es un reloj roto: no se reparte por horas (stats.js:15).
const MAX_SESSION_MS: f64 = 30.0 * 86_400_000.0;
/// Último instante que representa `Date` de JavaScript: más allá no hay día ni hora que anotar.
const MAX_DATE_MS: f64 = 8.64e15;

type Object = Map<String, Value>;
/// Diferencia con UTC, en segundos, de la hora local en un instante (segundos desde la época Unix).
type UtcOffset<'a> = &'a dyn Fn(i64) -> i64;

/// Registra una partida. Dos escrituras, cada una con `jsonio::patch` (relee justo antes, conserva el orden y las
/// claves desconocidas, escritura atómica):
///
/// 1. `instances/<id>/venus-instance.json`: `lastPlayed = end`, `playtime = (playtime || 0) + (end - start)`,
///    `launches = (launches || 0) + 1`. No se toca ninguna otra clave. Si la instancia ya no existe o su archivo no
///    se puede leer, no se registra nada (game.js:257-259) y se devuelve `Ok(())`.
/// 2. `data/stats.json`: se agrega a `sessions[]` un objeto con las claves, en este orden:
///    `instanceId`, `name`, `mcVersion` (texto o null), `loader` (`preset || loader`, o `"vanilla"` si queda vacío),
///    `start`, `end`, `duration` (= end - start), `crashed`; después `code` (solo si hay código de salida) y
///    `killed: true` (solo si la cerró el launcher), como agrega statsplus (stats.js:74-82).
///    `name`, `mcVersion` y `loader` se leen de la instancia en ese momento. Si `start <= 0` o `end < start` la
///    sesión se descarta (cleanSession), pero la instancia ya quedó actualizada, igual que en Electron.
///    - Si el archivo no existe, o trae un JSON que no es un objeto, se parte de la forma de `fresh()`:
///      `{version: 2, firstUse: <ahora>, sessions: [], archived: null, milestones: {}, milestonesSeen: [], counters: {failedLaunches: 0}}`.
///    - Si existe pero no se puede interpretar: `jsonio::write` de un `fresh()` con la sesión (aparta el original
///      como `.corrupt-<ms>`).
///    - Si `sessions` pasa de [`MAX_SESSIONS`], las más viejas (por `start`) se acumulan en `archived` con el mismo
///      cálculo que `accumulate` de stats.js y se quitan de la lista.
///
/// Un error al escribir cualquiera de los dos archivos sí se devuelve (Electron lo calla).
pub fn record_session(paths: &Paths, record: &SessionRecord) -> Result<()> {
    record_in_zone(paths, record, system_zone())
}

/// Suma 1 a `counters.failedLaunches` de `data/stats.json` (statsplus.js:274-277; `countFailedLaunch` de stats.js):
/// un arranque que falló antes de abrir el juego. Crea el archivo con la forma de `fresh()` si no existe.
pub fn count_failed_launch(paths: &Paths) -> Result<()> {
    update_stats(paths, |root| {
        add(child(root, "counters", || object(json!({"failedLaunches": 0}))), "failedLaunches", 1.0);
    })
}

/// [`record_session`] con la zona horaria a la vista. `zone` es `None` donde no se sabe consultar la hora local:
/// ahí no se recorta y `sessions[]` queda con más de [`MAX_SESSIONS`] hasta que Electron guarde una partida.
fn record_in_zone(paths: &Paths, record: &SessionRecord, zone: Option<UtcOffset>) -> Result<()> {
    let Some(instance) = touch_instance(paths, record)? else {
        return Ok(());
    };
    let Some(entry) = session_entry(&instance, record) else {
        return Ok(());
    };
    update_stats(paths, |root| {
        if !matches!(root.get("sessions"), Some(Value::Array(_))) {
            root.insert("sessions".into(), Value::Array(Vec::new()));
        }
        let Some(Value::Array(sessions)) = root.get_mut("sessions") else {
            return;
        };
        sessions.push(entry.clone());
        if sessions.len() > MAX_SESSIONS {
            if let Some(zone) = zone {
                trim(root, zone);
            }
        }
    })
}

/// Anota la partida en `venus-instance.json` (game.js:242-247) y devuelve la instancia como quedó. `None` si no
/// hay nada que anotar: el id no es válido, el archivo falta, no se puede leer o no trae un objeto.
fn touch_instance(paths: &Paths, record: &SessionRecord) -> Result<Option<Instance>> {
    let id = record.instance_id.as_str();
    if !valid_segment(id) {
        return Ok(None);
    }
    let mut was_read = false;
    let result = jsonio::patch(&paths.instance_meta(id), |meta| {
        was_read = true;
        let Value::Object(meta) = meta else {
            return Ok(false);
        };
        meta.insert("lastPlayed".into(), json!(record.end));
        add(meta, "playtime", record.end as f64 - record.start as f64);
        add(meta, "launches", 1.0);
        Ok(true)
    });
    match result {
        Ok(meta @ Value::Object(_)) => Ok(Some(instances::parse(id, paths.instance(id), &meta))),
        Ok(_) => Ok(None),
        // Falló la lectura: para Electron es lo mismo que una instancia borrada.
        Err(_) if !was_read => Ok(None),
        Err(err) => Err(err),
    }
}

/// Entrada de `sessions[]` de la partida (cleanSession, stats.js:84-101, más lo que suma statsplus). `None` si
/// Electron la descartaría.
fn session_entry(instance: &Instance, record: &SessionRecord) -> Option<Value> {
    if !valid_span(record.start as f64, record.end as f64) {
        return None;
    }
    let mut entry = object(json!({
        "instanceId": instance.id,
        "name": instance.name,
        "mcVersion": non_empty(&instance.mc_version),
        "loader": non_empty(instance.stats_loader()).unwrap_or("vanilla"),
        "start": record.start,
        "end": record.end,
        "duration": record.end - record.start,
        "crashed": record.crashed,
    }));
    if let Some(code) = record.code {
        entry.insert("code".into(), json!(code));
    }
    if record.killed {
        entry.insert("killed".into(), json!(true));
    }
    Some(Value::Object(entry))
}

/// Leer-modificar-escribir de `data/stats.json`. `edit` recibe el objeto raíz: el del archivo, o el de un archivo
/// nuevo si falta, si trae un JSON que no es un objeto (migrate, stats.js:157) o si está dañado; en ese último
/// caso el original queda apartado como `.corrupt-<ms>` (stats.js:184-187).
fn update_stats(paths: &Paths, edit: impl Fn(&mut Object)) -> Result<()> {
    let file = paths.data(STATS_FILE);
    let apply = |root: &mut Value| {
        if !root.is_object() {
            *root = fresh();
        }
        if let Value::Object(root) = root {
            edit(root);
        }
    };
    jsonio::patch_or_reset(&file, |root| {
        apply(root);
        Ok(true)
    })
    .map(drop)
}

/// Datos de un archivo de estadísticas nuevo (`fresh`, stats.js:70-72).
fn fresh() -> Value {
    json!({"version": 2, "firstUse": now_ms(), "sessions": [], "archived": null, "milestones": {}, "milestonesSeen": [], "counters": {"failedLaunches": 0}})
}

// ---------------------------------------------------------------------------------------------------------------
// Recorte: las sesiones más viejas pasan al resumen `archived`
// ---------------------------------------------------------------------------------------------------------------

/// Una sesión guardada, con los valores que le da `cleanSession` (stats.js:84-101).
struct Session {
    instance_id: String,
    name: String,
    mc_version: Option<String>,
    loader: String,
    start: f64,
    end: f64,
    crashed: bool,
}

impl Session {
    /// `None` si Electron la descartaría al cargar el archivo.
    fn stored(entry: &Value) -> Option<Session> {
        let start = entry.get("start")?.as_f64()?;
        let end = entry.get("end")?.as_f64()?;
        if !valid_span(start, end) {
            return None;
        }
        let text = |key: &str| entry.get(key).and_then(Value::as_str).and_then(non_empty);
        let instance_id = text("instanceId").unwrap_or_default();
        Some(Session {
            instance_id: instance_id.to_string(),
            name: text("name").unwrap_or(instance_id).to_string(),
            mc_version: text("mcVersion").map(str::to_string),
            loader: text("loader").unwrap_or("vanilla").to_string(),
            start,
            end,
            crashed: entry.get("crashed").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

/// Lo que `cleanSession` exige de una sesión: que haya empezado y que no termine antes de empezar. Además tiene
/// que caer en fechas que `Date` represente: con otras, el `accumulate` de Electron falla.
fn valid_span(start: f64, end: f64) -> bool {
    start > 0.0 && end >= start && end <= MAX_DATE_MS
}

/// `trim` de stats.js:205-212, precedido por el filtro de `migrate` (stats.js:158): las entradas que Electron
/// descarta al cargar se quitan y no cuentan para el máximo. Las que quedan en la lista no se reescriben; se
/// ordenan por comienzo solo si hubo que archivar alguna.
fn trim(root: &mut Object, zone: UtcOffset) {
    let Some(Value::Array(list)) = root.get_mut("sessions") else {
        return;
    };
    let mut kept: Vec<(Session, Value)> = std::mem::take(list).into_iter().filter_map(|entry| Session::stored(&entry).map(|session| (session, entry))).collect();
    let excess = kept.len().saturating_sub(MAX_SESSIONS);
    let mut old = Vec::new();
    if excess > 0 {
        kept.sort_by(|a, b| a.0.start.total_cmp(&b.0.start));
        old.extend(kept.drain(..excess).map(|(session, _)| session));
    }
    *list = kept.into_iter().map(|(_, entry)| entry).collect();
    if old.is_empty() {
        return;
    }
    let mut archive = archive_from(root.get_mut("archived").map(Value::take));
    for session in &old {
        accumulate(&mut archive, session, zone);
    }
    root.insert("archived".into(), Value::Object(archive));
}

/// `emptyArchive` de stats.js:103-119.
fn empty_archive() -> Object {
    let hours = vec![0; 24];
    object(json!({
        "ms": 0,
        "sessions": 0,
        "crashes": 0,
        "firstPlay": null,
        "lastPlayed": 0,
        "longest": null,
        "days": {},
        "daySessions": {},
        "hours": hours,
        "weekdayHour": vec![hours.clone(); 7],
        "byInstance": {},
        "byVersion": {},
        "byLoader": {},
    }))
}

/// El resumen guardado completado con las claves de uno vacío (`{...emptyArchive(), ...archived}`), o uno vacío
/// si lo guardado no sirve: no es un objeto o su `ms` no es un número (migrate, stats.js:163-164).
fn archive_from(saved: Option<Value>) -> Object {
    let mut archive = empty_archive();
    if let Some(Value::Object(saved)) = saved {
        if saved.get("ms").is_some_and(Value::is_number) {
            archive.extend(saved);
        }
    }
    archive
}

/// Suma una sesión al resumen (`accumulate`, stats.js:122-154).
fn accumulate(acc: &mut Object, session: &Session, zone: UtcOffset) {
    let duration = session.end - session.start;
    add(acc, "ms", duration);
    add(acc, "sessions", 1.0);
    if session.crashed {
        add(acc, "crashes", 1.0);
    }
    let first_play = acc.get("firstPlay").and_then(Value::as_f64).map_or(session.start, |first| first.min(session.start));
    acc.insert("firstPlay".into(), number(first_play));
    raise(acc, "lastPlayed", session.end);
    let is_longest = match acc.get("longest") {
        Some(Value::Object(longest)) => longest.get("ms").and_then(Value::as_f64).is_some_and(|ms| duration > ms),
        _ => true,
    };
    if is_longest {
        let longest = json!({
            "ms": number(duration),
            "start": number(session.start),
            "end": number(session.end),
            "instanceId": session.instance_id,
            "name": session.name,
            "mcVersion": session.mc_version,
        });
        acc.insert("longest".into(), longest);
    }

    add(child(acc, "daySessions", Map::new), &local_time(session.start as i64, zone).day, 1.0);
    each_hour_chunk(session.start, session.end, zone, |at, ms| {
        let local = local_time(at, zone);
        add(child(acc, "days", Map::new), &local.day, ms);
        add_at(acc.get_mut("hours"), local.hour, ms);
        add_at(acc.get_mut("weekdayHour").and_then(|week| week.get_mut(local.weekday)), local.hour, ms);
    });

    let new_instance = || object(json!({"name": session.name, "ms": 0, "sessions": 0, "crashes": 0, "lastPlayed": 0}));
    let instance = child(child(acc, "byInstance", Map::new), &session.instance_id, new_instance);
    if !session.name.is_empty() {
        instance.insert("name".into(), json!(session.name));
    }
    add(instance, "ms", duration);
    add(instance, "sessions", 1.0);
    if session.crashed {
        add(instance, "crashes", 1.0);
    }
    raise(instance, "lastPlayed", session.end);

    for (group, key) in [("byVersion", session.mc_version.as_deref().unwrap_or("?")), ("byLoader", session.loader.as_str())] {
        let total = child(child(acc, group, Map::new), key, || object(json!({"ms": 0, "sessions": 0, "lastPlayed": 0})));
        add(total, "ms", duration);
        add(total, "sessions", 1.0);
        raise(total, "lastPlayed", session.end);
    }
}

/// Reparte `[start, end)` en tramos que no cruzan de hora local (`eachHourChunk`, stats.js:53-67). `visit` recibe
/// el instante en que empieza cada tramo y cuánto dura.
fn each_hour_chunk(start: f64, end: f64, zone: UtcOffset, mut visit: impl FnMut(i64, f64)) {
    if end <= start {
        return;
    }
    if end - start > MAX_SESSION_MS {
        visit(start as i64, end - start);
        return;
    }
    let mut at = start;
    while at < end {
        let next = next_local_hour(at as i64, zone) as f64;
        let stop = (if next > at { next } else { at + HOUR_MS }).min(end);
        visit(at as i64, stop - at);
        at = stop;
    }
}

/// Instante de la próxima hora local en punto: `new Date(año, mes, día, hora + 1).getTime()`.
///
/// Cerca de un cambio de horario esa hora puede no existir (el reloj se adelanta) o existir dos veces (se
/// atrasa). JavaScript resuelve los dos casos con la diferencia horaria anterior al cambio; la posterior solo
/// vale cuando es la única con la que esa hora existe. El resultado puede no ser posterior a `ms`: si el reloj se
/// atrasó más de una hora, la primera de las dos veces ya pasó.
fn next_local_hour(ms: i64, zone: UtcOffset) -> i64 {
    const DAY: i64 = 86_400;
    let secs = ms.div_euclid(1000);
    let wall = ((secs + zone(secs)).div_euclid(3600) + 1) * 3600;
    let (former, latter) = (zone(secs - DAY), zone(secs + DAY));
    let (early, late) = (wall - former, wall - latter);
    let only_latter_exists = zone(late) == latter && zone(early) != former;
    if only_latter_exists {
        late * 1000
    } else {
        early * 1000
    }
}

/// Lo que `accumulate` mira de una fecha local.
struct LocalTime {
    /// `dayKey` de stats.js:27-30: `AAAA-MM-DD`.
    day: String,
    /// `getHours()`: 0 a 23.
    hour: usize,
    /// `getDay()`: 0 es domingo.
    weekday: usize,
}

fn local_time(ms: i64, zone: UtcOffset) -> LocalTime {
    let secs = ms.div_euclid(1000);
    let local = secs + zone(secs);
    let days = local.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    // El 1 de enero de 1970 fue jueves.
    LocalTime { day: format!("{year}-{month:02}-{day:02}"), hour: (local.rem_euclid(86_400) / 3600) as usize, weekday: (days + 4).rem_euclid(7) as usize }
}

/// Año, mes y día del calendario gregoriano a partir de los días transcurridos desde el 1 de enero de 1970.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    // Se cuenta desde el 1 de marzo del año 0: así el día bisiesto queda al final de cada ciclo de 400 años.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 { march_month + 3 } else { march_month - 9 };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// Zona horaria del sistema, la que usa `Date` de JavaScript.
#[cfg(unix)]
fn system_zone() -> Option<UtcOffset<'static>> {
    Some(&system_offset)
}

/// Fuera de Unix este programa no sabe consultar la hora local: no se recorta (ver [`record_in_zone`]).
#[cfg(not(unix))]
fn system_zone() -> Option<UtcOffset<'static>> {
    None
}

#[cfg(unix)]
fn system_offset(unix_secs: i64) -> i64 {
    let time = unix_secs as libc::time_t;
    // SAFETY: `tm` solo tiene enteros y un puntero que puede ser nulo: puesta a cero es un valor válido.
    let mut parts: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: los dos punteros son válidos durante la llamada y `localtime_r` solo escribe en `parts`.
    if unsafe { libc::localtime_r(&time, &mut parts) }.is_null() {
        return 0;
    }
    parts.tm_gmtoff as i64
}

// ---------------------------------------------------------------------------------------------------------------
// Aritmética de JavaScript sobre valores JSON
// ---------------------------------------------------------------------------------------------------------------

/// Un número de JavaScript como valor JSON: los enteros sin decimales; NaN e infinito como `null`.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// `map[key] = (map[key] || 0) + by`. Lo que no es un número cuenta como 0.
fn add(map: &mut Object, key: &str, by: f64) {
    let current = map.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    map.insert(key.to_string(), number(current + by));
}

/// `map[key] = Math.max(map[key] || 0, value)`.
fn raise(map: &mut Object, key: &str, value: f64) {
    let current = map.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    map.insert(key.to_string(), number(current.max(value)));
}

/// `list[index] += by`. Si la lista no tiene esa casilla no se anota nada.
fn add_at(list: Option<&mut Value>, index: usize, by: f64) {
    if let Some(cell) = list.and_then(|list| list.get_mut(index)) {
        *cell = number(cell.as_f64().unwrap_or(0.0) + by);
    }
}

/// `map[key] || (map[key] = base())`: el objeto hijo, creado con `base` si falta o no es un objeto.
fn child<'a>(map: &'a mut Object, key: &str, base: impl FnOnce() -> Object) -> &'a mut Object {
    let slot = map.entry(key).or_insert(Value::Null);
    if !slot.is_object() {
        *slot = Value::Object(base());
    }
    match slot {
        Value::Object(child) => child,
        _ => unreachable!("recién se dejó un objeto en la casilla"),
    }
}

/// El mapa de un valor que se armó como objeto.
fn object(value: Value) -> Object {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn non_empty(text: &str) -> Option<&str> {
    Some(text).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::fs;

    /// Horario de Madrid entre fines de 2025 y principios de 2027: UTC+1, y UTC+2 desde el 29 de marzo hasta el
    /// 25 de octubre de 2026 (los dos cambios a la 01:00 UTC).
    fn madrid(unix_secs: i64) -> i64 {
        if (1_774_746_000..1_792_890_000).contains(&unix_secs) {
            7200
        } else {
            3600
        }
    }

    fn utc(_: i64) -> i64 {
        0
    }

    fn played(id: &str, start: i64, end: i64) -> SessionRecord {
        SessionRecord { instance_id: id.into(), start, end, crashed: false, code: Some(0), killed: false }
    }

    fn write_meta(paths: &Paths, id: &str, text: &str) {
        fs::create_dir_all(paths.instance(id)).unwrap();
        fs::write(paths.instance_meta(id), text).unwrap();
    }

    fn fabric(paths: &Paths) {
        write_meta(paths, "fabric-26.2", r#"{"id":"fabric-26.2","name":"Fabric 26.2","mcVersion":"26.2","loader":"fabric","preset":null,"lastPlayed":0,"playtime":0,"launches":0}"#);
    }

    fn write_stats(paths: &Paths, text: &str) {
        fs::create_dir_all(paths.data("")).unwrap();
        fs::write(paths.data(STATS_FILE), text).unwrap();
    }

    fn stats(paths: &Paths) -> Value {
        jsonio::read(&paths.data(STATS_FILE)).unwrap()
    }

    fn keys(value: &Value) -> Vec<&str> {
        value.as_object().unwrap().keys().map(String::as_str).collect()
    }

    fn data_files(paths: &Paths) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(paths.data("")).map(|dir| dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn instance_patch_touches_only_the_three_counters() {
        let tmp = TempDir::new("sesiones-instancia");
        let paths = Paths::new(tmp.path());
        let before = "{\n  \"id\": \"otro-id\",\n  \"name\": \"Mi Fabric\",\n  \"mcVersion\": \"26.2\",\n  \"loader\": \"fabric\",\n  \"memory\": {\n    \"override\": true,\n    \"min\": 1024,\n    \"max\": 6144\n  },\n  \"created\": 1700000000000,\n  \"lastPlayed\": 1700000500000,\n  \"playtime\": 12000000,\n  \"launches\": 4,\n  \"look\": {\n    \"desconocida\": \"sí\"\n  },\n  \"favorite\": true\n}";
        write_meta(&paths, "fabric-26.2", before);

        record_session(&paths, &played("fabric-26.2", 1_800_000_000_000, 1_800_000_090_000)).unwrap();

        let after = before.replace("1700000500000", "1800000090000").replace("12000000", "12090000").replace("\"launches\": 4", "\"launches\": 5");
        assert_eq!(fs::read_to_string(paths.instance_meta("fabric-26.2")).unwrap(), after);
        let leftovers: Vec<_> = fs::read_dir(paths.instance("fabric-26.2")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| jsonio::is_leftover(n)).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn instance_counters_start_from_zero_when_missing_or_odd() {
        let tmp = TempDir::new("sesiones-contadores");
        let paths = Paths::new(tmp.path());
        write_meta(&paths, "nueva", r#"{"name":"Nueva","zeta":1}"#);
        record_session(&paths, &played("nueva", 1000, 4000)).unwrap();
        assert_eq!(fs::read_to_string(paths.instance_meta("nueva")).unwrap(), "{\n  \"name\": \"Nueva\",\n  \"zeta\": 1,\n  \"lastPlayed\": 4000,\n  \"playtime\": 3000,\n  \"launches\": 1\n}");

        write_meta(&paths, "rara", r#"{"playtime":1500.5,"launches":null,"lastPlayed":"ayer"}"#);
        record_session(&paths, &played("rara", 1000, 1100)).unwrap();
        assert_eq!(fs::read_to_string(paths.instance_meta("rara")).unwrap(), "{\n  \"playtime\": 1600.5,\n  \"launches\": 1,\n  \"lastPlayed\": 1100\n}");
    }

    #[test]
    fn new_stats_file_has_the_fresh_shape_and_the_session_keys_in_order() {
        let tmp = TempDir::new("sesiones-nuevo");
        let paths = Paths::new(tmp.path());
        fabric(&paths);
        let before = now_ms();
        record_session(&paths, &played("fabric-26.2", 1_800_000_000_000, 1_800_000_090_000)).unwrap();

        let data = stats(&paths);
        assert_eq!(keys(&data), ["version", "firstUse", "sessions", "archived", "milestones", "milestonesSeen", "counters"]);
        let first_use = data["firstUse"].as_i64().unwrap();
        assert!((before..=now_ms()).contains(&first_use));
        let text = fs::read_to_string(paths.data(STATS_FILE)).unwrap();
        let expected = "{\n  \"version\": 2,\n  \"firstUse\": FIRST_USE,\n  \"sessions\": [\n    {\n      \"instanceId\": \"fabric-26.2\",\n      \"name\": \"Fabric 26.2\",\n      \"mcVersion\": \"26.2\",\n      \"loader\": \"fabric\",\n      \"start\": 1800000000000,\n      \"end\": 1800000090000,\n      \"duration\": 90000,\n      \"crashed\": false,\n      \"code\": 0\n    }\n  ],\n  \"archived\": null,\n  \"milestones\": {},\n  \"milestonesSeen\": [],\n  \"counters\": {\n    \"failedLaunches\": 0\n  }\n}";
        assert_eq!(text, expected.replace("FIRST_USE", &first_use.to_string()));
    }

    #[test]
    fn session_values_follow_clean_session_and_statsplus() {
        let tmp = TempDir::new("sesiones-valores");
        let paths = Paths::new(tmp.path());
        write_meta(&paths, "iris", r#"{"name":"Con Iris","mcVersion":"1.21.4","loader":"fabric","preset":"iris"}"#);
        write_meta(&paths, "vacia", r#"{"name":"","mcVersion":"","loader":""}"#);

        // Cerrada por el launcher con SIGTERM: sin código de salida.
        record_session(&paths, &SessionRecord { instance_id: "iris".into(), start: 5000, end: 9000, crashed: false, code: None, killed: true }).unwrap();
        // Java no llegó a arrancar: código -1.
        record_session(&paths, &SessionRecord { instance_id: "vacia".into(), start: 9000, end: 9000, crashed: true, code: Some(-1), killed: false }).unwrap();
        // Detenida a la fuerza: hay código y además la cerró el launcher.
        record_session(&paths, &SessionRecord { instance_id: "iris".into(), start: 9500, end: 9600, crashed: false, code: Some(137), killed: true }).unwrap();

        let data = stats(&paths);
        assert_eq!(data["sessions"][0], json!({"instanceId": "iris", "name": "Con Iris", "mcVersion": "1.21.4", "loader": "iris", "start": 5000, "end": 9000, "duration": 4000, "crashed": false, "killed": true}));
        assert_eq!(keys(&data["sessions"][0]), ["instanceId", "name", "mcVersion", "loader", "start", "end", "duration", "crashed", "killed"]);
        assert_eq!(data["sessions"][1], json!({"instanceId": "vacia", "name": "vacia", "mcVersion": null, "loader": "vanilla", "start": 9000, "end": 9000, "duration": 0, "crashed": true, "code": -1}));
        assert_eq!(keys(&data["sessions"][2]), ["instanceId", "name", "mcVersion", "loader", "start", "end", "duration", "crashed", "code", "killed"]);
        assert_eq!(data["sessions"][2]["code"], 137);
    }

    #[test]
    fn existing_stats_keep_everything_else_untouched() {
        let tmp = TempDir::new("sesiones-existente");
        let paths = Paths::new(tmp.path());
        fabric(&paths);
        // La sesión guardada es posterior a la nueva y trae una clave desconocida: no se ordena ni se reescribe.
        let before = "{\n  \"version\": 2,\n  \"firstUse\": 1766000000000,\n  \"sessions\": [\n    {\n      \"instanceId\": \"otra\",\n      \"name\": \"Otra\",\n      \"mcVersion\": null,\n      \"loader\": \"vanilla\",\n      \"start\": 1900000000000,\n      \"end\": 1900000001000,\n      \"duration\": 1000,\n      \"crashed\": true,\n      \"code\": 1,\n      \"reason\": \"Falta un mod\",\n      \"reasonKind\": \"mod\",\n      \"futura\": [\n        1\n      ]\n    }\n  ],\n  \"archived\": null,\n  \"milestones\": {\n    \"first-hour\": 1767000000000\n  },\n  \"milestonesSeen\": [\n    \"first-hour\"\n  ],\n  \"counters\": {\n    \"failedLaunches\": 3\n  },\n  \"deOtroModulo\": {\n    \"z\": 1,\n    \"a\": 2\n  }\n}";
        write_stats(&paths, before);

        record_session(&paths, &played("fabric-26.2", 1_800_000_000_000, 1_800_000_090_000)).unwrap();

        let added = "\n    },\n    {\n      \"instanceId\": \"fabric-26.2\",\n      \"name\": \"Fabric 26.2\",\n      \"mcVersion\": \"26.2\",\n      \"loader\": \"fabric\",\n      \"start\": 1800000000000,\n      \"end\": 1800000090000,\n      \"duration\": 90000,\n      \"crashed\": false,\n      \"code\": 0\n    }\n  ],\n  \"archived\": null,";
        assert_eq!(fs::read_to_string(paths.data(STATS_FILE)).unwrap(), before.replace("\n    }\n  ],\n  \"archived\": null,", added));
        assert_eq!(data_files(&paths), [STATS_FILE]);
    }

    #[test]
    fn corrupt_stats_are_set_aside_and_started_over() {
        let tmp = TempDir::new("sesiones-corrupto");
        let paths = Paths::new(tmp.path());
        fabric(&paths);
        let garbage = "{ \"version\": 2, \"sessions\": [ {";
        write_stats(&paths, garbage);

        record_session(&paths, &played("fabric-26.2", 1000, 2000)).unwrap();

        let data = stats(&paths);
        assert_eq!(keys(&data), ["version", "firstUse", "sessions", "archived", "milestones", "milestonesSeen", "counters"]);
        assert_eq!(data["sessions"].as_array().unwrap().len(), 1);
        let files = data_files(&paths);
        assert_eq!(files.len(), 2, "{files:?}");
        let aside = files.iter().find(|name| name.starts_with("stats.json.corrupt-")).expect("el original queda apartado");
        assert_eq!(fs::read_to_string(paths.data(aside)).unwrap(), garbage);

        // Un archivo vacío es como uno que falta: se reemplaza sin guardar copia (stats.js:180).
        let empty = TempDir::new("sesiones-vacio");
        let paths = Paths::new(empty.path());
        fabric(&paths);
        write_stats(&paths, "");
        record_session(&paths, &played("fabric-26.2", 1000, 2000)).unwrap();
        assert_eq!(stats(&paths)["sessions"][0]["duration"], 1000);
        assert_eq!(data_files(&paths), [STATS_FILE]);
    }

    #[test]
    fn stats_with_an_unexpected_shape_are_repaired_where_needed() {
        let tmp = TempDir::new("sesiones-forma");
        let paths = Paths::new(tmp.path());
        fabric(&paths);

        // JSON válido que no es un objeto: se empieza de cero, como migrate.
        write_stats(&paths, "[1, 2]");
        record_session(&paths, &played("fabric-26.2", 1000, 2000)).unwrap();
        let data = stats(&paths);
        assert_eq!(keys(&data), ["version", "firstUse", "sessions", "archived", "milestones", "milestonesSeen", "counters"]);
        assert_eq!(data["sessions"].as_array().unwrap().len(), 1);

        // `sessions` que no es una lista se reemplaza en su lugar; si falta, va al final.
        write_stats(&paths, r#"{"sessions":"no","counters":[],"otra":1}"#);
        record_session(&paths, &played("fabric-26.2", 3000, 4000)).unwrap();
        count_failed_launch(&paths).unwrap();
        let data = stats(&paths);
        assert_eq!(keys(&data), ["sessions", "counters", "otra"]);
        assert_eq!(data["sessions"][0]["start"], 3000);
        assert_eq!(data["counters"], json!({"failedLaunches": 1}));

        write_stats(&paths, r#"{"version":1}"#);
        record_session(&paths, &played("fabric-26.2", 5000, 6000)).unwrap();
        let data = stats(&paths);
        assert_eq!(keys(&data), ["version", "sessions"]);
        assert_eq!(data["version"], 1, "la versión la sube Electron al migrar");
        assert_eq!(data_files(&paths), [STATS_FILE]);
    }

    #[test]
    fn a_missing_or_unreadable_instance_records_nothing() {
        let tmp = TempDir::new("sesiones-sin-instancia");
        let paths = Paths::new(tmp.path());
        record_session(&paths, &played("borrada", 1000, 2000)).unwrap();
        record_session(&paths, &played("../fuera", 1000, 2000)).unwrap();
        record_session(&paths, &played("", 1000, 2000)).unwrap();

        write_meta(&paths, "rota", "{ \"name\": ");
        record_session(&paths, &played("rota", 1000, 2000)).unwrap();
        assert_eq!(fs::read_to_string(paths.instance_meta("rota")).unwrap(), "{ \"name\": ", "un archivo ilegible no se toca");

        for (id, text) in [("nula", "null"), ("lista", "[1]"), ("texto", "\"x\"")] {
            write_meta(&paths, id, text);
            record_session(&paths, &played(id, 1000, 2000)).unwrap();
            assert_eq!(fs::read_to_string(paths.instance_meta(id)).unwrap(), text);
        }
        assert!(!paths.data(STATS_FILE).exists(), "sin instancia no hay sesión");
        assert!(!paths.instance("borrada").exists());
    }

    #[test]
    fn a_session_electron_would_discard_still_counts_on_the_instance() {
        let tmp = TempDir::new("sesiones-descartada");
        let paths = Paths::new(tmp.path());
        fabric(&paths);
        // El reloj se atrasó durante la partida: end < start.
        record_session(&paths, &played("fabric-26.2", 5000, 4000)).unwrap();
        // Sin hora de inicio.
        record_session(&paths, &played("fabric-26.2", 0, 700)).unwrap();

        let meta = jsonio::read(&paths.instance_meta("fabric-26.2")).unwrap();
        assert_eq!((meta["lastPlayed"].as_i64(), meta["playtime"].as_i64(), meta["launches"].as_i64()), (Some(700), Some(-300), Some(2)));
        assert!(!paths.data(STATS_FILE).exists());
    }

    #[test]
    fn failed_launches_are_counted() {
        let tmp = TempDir::new("sesiones-fallidos");
        let paths = Paths::new(tmp.path());
        count_failed_launch(&paths).unwrap();
        let data = stats(&paths);
        assert_eq!(keys(&data), ["version", "firstUse", "sessions", "archived", "milestones", "milestonesSeen", "counters"]);
        assert_eq!(data["counters"], json!({"failedLaunches": 1}));
        assert_eq!(data["sessions"], json!([]));

        let before = "{\n  \"version\": 2,\n  \"sessions\": [],\n  \"counters\": {\n    \"otro\": 7,\n    \"failedLaunches\": 3\n  },\n  \"milestones\": {\n    \"a\": 1\n  }\n}";
        write_stats(&paths, before);
        count_failed_launch(&paths).unwrap();
        count_failed_launch(&paths).unwrap();
        assert_eq!(fs::read_to_string(paths.data(STATS_FILE)).unwrap(), before.replace("\"failedLaunches\": 3", "\"failedLaunches\": 5"));

        // Sin `counters` (o con algo que no es un objeto) se crea, como migrate.
        write_stats(&paths, r#"{"version":2,"sessions":[]}"#);
        count_failed_launch(&paths).unwrap();
        assert_eq!(fs::read_to_string(paths.data(STATS_FILE)).unwrap(), "{\n  \"version\": 2,\n  \"sessions\": [],\n  \"counters\": {\n    \"failedLaunches\": 1\n  }\n}");

        write_stats(&paths, "no es json");
        count_failed_launch(&paths).unwrap();
        assert_eq!(stats(&paths)["counters"]["failedLaunches"], 1);
        assert!(data_files(&paths).iter().any(|name| name.starts_with("stats.json.corrupt-")));
    }

    // ----- Recorte -----

    const KEEP_BASE: i64 = 1_793_534_400_000; // 2026-11-01 12:00 UTC

    fn kept(i: i64) -> Value {
        let start = KEEP_BASE + i * 600_000;
        json!({"instanceId": "fabric-26.2", "name": "Fabric 26.2", "mcVersion": "26.2", "loader": "fabric", "start": start, "end": start + 300_000, "duration": 300_000, "crashed": false, "code": 0})
    }

    fn old(instance_id: &str, name: &str, mc_version: Value, loader: &str, start: i64, end: i64, crashed: bool) -> Value {
        json!({"instanceId": instance_id, "name": name, "mcVersion": mc_version, "loader": loader, "start": start, "end": end, "duration": end - start, "crashed": crashed})
    }

    /// 10 000 sesiones recientes y, mezcladas, seis viejas y una inválida. Es el mismo archivo con el que se corrió
    /// el stats.js real para obtener [`NODE_ARCHIVE`].
    fn crowded_stats() -> Value {
        let midnight_crossing = old("fabric-26.2", "Fabric 26.2", json!("26.2"), "fabric", 1_768_084_800_000, 1_768_090_530_000, false); // 10-01 23:40 a 11-01 01:15:30
        let clock_forward = old("vanilla-1.21", "Vanilla", json!("1.21.4"), "vanilla", 1_774_744_200_000, 1_774_751_400_000, true); // 29-03 01:30 a 04:30
        let clock_back = old("iris", "Iris", Value::Null, "iris", 1_792_887_300_000, 1_792_896_300_000, false); // 25-10 02:15 a 03:45
        let broken_clock = old("fabric-26.2", "Fabric viejo", json!("26.2"), "fabric", 1_767_261_600_000, 1_767_261_600_000 + 40 * 86_400_000, true); // 40 días
        let instant = old("sin-nombre", "", json!("26.2"), "quilt", 1_777_982_400_000, 1_777_982_400_000, false);
        let nameless = old("", "", json!(""), "", 1_777_982_400_000, 1_777_982_401_000, false);
        let invalid = old("fabric-26.2", "Fabric 26.2", json!("26.2"), "fabric", 100, 50, false);

        let mut sessions = vec![midnight_crossing];
        sessions.extend((0..5000).map(kept));
        sessions.extend([invalid, clock_forward, clock_back]);
        sessions.extend((5000..10_000).map(kept));
        sessions.extend([broken_clock, instant, nameless]);
        json!({
            "version": 2,
            "firstUse": 1_766_000_000_000i64,
            "sessions": sessions,
            "archived": {"ms": 5000, "sessions": 2, "days": {"2025-12-31": 5000}, "byLoader": {"fabric": {"ms": 5000, "sessions": 2, "lastPlayed": 1_767_200_000_000i64}}, "nota": "clave desconocida"},
            "milestones": {"first-hour": 1_767_000_000_000i64},
            "milestonesSeen": ["first-hour"],
            "counters": {"failedLaunches": 3},
        })
    }

    /// `archived` que dejó el stats.js real (Node, `TZ=Europe/Madrid`) al registrar una partida más sobre
    /// [`crowded_stats`].
    const NODE_ARCHIVE: &str = r#"{"ms":3478236000,"sessions":9,"crashes":2,"firstPlay":1767261600000,"lastPlayed":1793534700000,"longest":{"ms":3456000000,"start":1767261600000,"end":1770717600000,"instanceId":"fabric-26.2","name":"Fabric viejo","mcVersion":"26.2"},"days":{"2025-12-31":5000,"2026-01-01":3456000000,"2026-01-10":1200000,"2026-01-11":4530000,"2026-03-29":7200000,"2026-05-05":1000,"2026-10-25":9000000,"2026-11-01":300000},"daySessions":{"2026-01-01":1,"2026-01-10":1,"2026-03-29":1,"2026-05-05":2,"2026-10-25":1,"2026-11-01":1},"hours":[3600000,2730000,6300000,6300000,1800000,0,0,0,0,0,0,3456000000,0,300000,1000,0,0,0,0,0,0,0,0,1200000],"weekdayHour":[[3600000,2730000,6300000,6300000,1800000,0,0,0,0,0,0,0,0,300000,0,0,0,0,0,0,0,0,0,0],[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],[0,0,0,0,0,0,0,0,0,0,0,0,0,0,1000,0,0,0,0,0,0,0,0,0],[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],[0,0,0,0,0,0,0,0,0,0,0,3456000000,0,0,0,0,0,0,0,0,0,0,0,0],[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1200000]],"byInstance":{"fabric-26.2":{"name":"Fabric 26.2","ms":3462030000,"sessions":3,"crashes":1,"lastPlayed":1793534700000},"vanilla-1.21":{"name":"Vanilla","ms":7200000,"sessions":1,"crashes":1,"lastPlayed":1774751400000},"sin-nombre":{"name":"sin-nombre","ms":0,"sessions":1,"crashes":0,"lastPlayed":1777982400000},"":{"name":"","ms":1000,"sessions":1,"crashes":0,"lastPlayed":1777982401000},"iris":{"name":"Iris","ms":9000000,"sessions":1,"crashes":0,"lastPlayed":1792896300000}},"byVersion":{"26.2":{"ms":3462030000,"sessions":4,"lastPlayed":1793534700000},"1.21.4":{"ms":7200000,"sessions":1,"lastPlayed":1774751400000},"?":{"ms":9001000,"sessions":2,"lastPlayed":1792896300000}},"byLoader":{"fabric":{"ms":3462035000,"sessions":5,"lastPlayed":1793534700000},"vanilla":{"ms":7201000,"sessions":2,"lastPlayed":1777982401000},"quilt":{"ms":0,"sessions":1,"lastPlayed":1777982400000},"iris":{"ms":9000000,"sessions":1,"lastPlayed":1792896300000}},"nota":"clave desconocida"}"#;

    #[test]
    fn past_the_limit_the_oldest_sessions_are_archived_like_electron() {
        let tmp = TempDir::new("sesiones-recorte");
        let paths = Paths::new(tmp.path());
        fabric(&paths);
        jsonio::write(&paths.data(STATS_FILE), &crowded_stats()).unwrap();
        let start = KEEP_BASE + 10_000 * 600_000 + 1000;

        record_in_zone(&paths, &played("fabric-26.2", start, start + 3_723_000), Some(&madrid)).unwrap();

        let data = stats(&paths);
        assert_eq!(serde_json::to_string(&data["archived"]).unwrap(), NODE_ARCHIVE);
        let sessions = data["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), MAX_SESSIONS);
        assert_eq!(sessions[0], kept(1), "las viejas, la inválida y la primera reciente ya no están");
        assert_eq!(sessions[9998], kept(9999));
        assert_eq!(sessions[9999]["start"], start);
        assert!(sessions.windows(2).all(|pair| pair[0]["start"].as_i64() < pair[1]["start"].as_i64()), "quedan ordenadas por comienzo");
        assert_eq!(keys(&data), ["version", "firstUse", "sessions", "archived", "milestones", "milestonesSeen", "counters"]);
        assert_eq!(data["counters"], json!({"failedLaunches": 3}));
        assert_eq!(data["milestonesSeen"], json!(["first-hour"]));
    }

    #[test]
    fn without_a_local_zone_nothing_is_trimmed() {
        let tmp = TempDir::new("sesiones-sin-zona");
        let paths = Paths::new(tmp.path());
        fabric(&paths);
        let sessions: Vec<Value> = (0..10_000).map(kept).collect();
        jsonio::write(&paths.data(STATS_FILE), &json!({"version": 2, "sessions": sessions, "archived": null})).unwrap();

        record_in_zone(&paths, &played("fabric-26.2", 1000, 2000), None).unwrap();

        let data = stats(&paths);
        assert_eq!(data["sessions"].as_array().unwrap().len(), MAX_SESSIONS + 1);
        assert_eq!(data["sessions"][0], kept(0));
        assert_eq!(data["sessions"][10_000]["start"], 1000, "sin recorte tampoco se ordena");
        assert_eq!(data["archived"], Value::Null);
    }

    #[test]
    fn trim_ignores_what_electron_drops_and_starts_an_archive_when_there_is_none() {
        let entries = |extra: Vec<Value>| -> Object {
            let mut sessions: Vec<Value> = (0..10_000).map(kept).collect();
            sessions.extend(extra);
            object(json!({"sessions": sessions}))
        };

        // 10 000 válidas y dos que Electron descarta: no hay nada que archivar.
        let mut root = entries(vec![json!({"start": "ayer", "end": 5}), json!(null)]);
        trim(&mut root, &utc);
        assert_eq!(root["sessions"].as_array().unwrap().len(), MAX_SESSIONS);
        assert!(!root.contains_key("archived"));

        // Una de más y un `archived` que no sirve (sin `ms`): se parte de un resumen vacío, al final del objeto.
        let mut root = entries(vec![json!({"instanceId": "x", "start": 1000, "end": 4000, "crashed": true})]);
        root.insert("archived".into(), json!({"sessions": 99}));
        root.insert("counters".into(), json!({}));
        trim(&mut root, &utc);
        assert_eq!(root.keys().collect::<Vec<_>>(), ["sessions", "archived", "counters"]);
        let archive = &root["archived"];
        assert_eq!(keys(archive), ["ms", "sessions", "crashes", "firstPlay", "lastPlayed", "longest", "days", "daySessions", "hours", "weekdayHour", "byInstance", "byVersion", "byLoader"]);
        assert_eq!((archive["ms"].as_i64(), archive["sessions"].as_i64(), archive["crashes"].as_i64()), (Some(3000), Some(1), Some(1)));
        assert_eq!(archive["longest"], json!({"ms": 3000, "start": 1000, "end": 4000, "instanceId": "x", "name": "x", "mcVersion": null}));
        assert_eq!(archive["days"], json!({"1970-01-01": 3000}));
        assert_eq!(archive["byInstance"], json!({"x": {"name": "x", "ms": 3000, "sessions": 1, "crashes": 1, "lastPlayed": 4000}}));
        assert_eq!(archive["byVersion"], json!({"?": {"ms": 3000, "sessions": 1, "lastPlayed": 4000}}));
        assert_eq!(archive["byLoader"], json!({"vanilla": {"ms": 3000, "sessions": 1, "lastPlayed": 4000}}));
        assert_eq!(archive["weekdayHour"][4][0], 3000, "el 1 de enero de 1970 fue jueves");
    }

    // ----- Hora local -----

    fn chunks(start: i64, end: i64, zone: UtcOffset) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        each_hour_chunk(start as f64, end as f64, zone, |at, ms| out.push((at, ms as i64)));
        out
    }

    #[test]
    fn hour_chunks_follow_the_local_clock() {
        const MIN: i64 = 60_000;
        let t = 1_768_084_800_000; // 22:40 UTC
        assert_eq!(chunks(t, t + 95 * MIN, &utc), [(t, 20 * MIN), (t + 20 * MIN, 60 * MIN), (t + 80 * MIN, 15 * MIN)]);
        // Katmandú (UTC+5:45): las horas en punto caen a los 15 minutos de cada hora UTC.
        let kathmandu = |_: i64| 5 * 3600 + 45 * 60;
        assert_eq!(chunks(t, t + 95 * MIN, &kathmandu), [(t, 35 * MIN), (t + 35 * MIN, 60 * MIN)]);
        // Terranova (UTC-3:30).
        let st_johns = |_: i64| -(3 * 3600 + 30 * 60);
        assert_eq!(chunks(t, t + 60 * MIN, &st_johns), [(t, 50 * MIN), (t + 50 * MIN, 10 * MIN)]);

        assert!(chunks(t, t, &utc).is_empty(), "una sesión sin duración no reparte nada");
        assert!(chunks(t, t - 1, &utc).is_empty());
        let long = 31 * 24 * 60 * MIN;
        assert_eq!(chunks(t, t + long, &utc), [(t, long)], "más de 30 días: un solo tramo");
        assert_eq!(chunks(t, t + 30 * 24 * 60 * MIN, &utc).len(), 30 * 24 + 1);
    }

    #[test]
    fn hour_chunks_across_clock_changes() {
        const MIN: i64 = 60_000;
        // El reloj se adelanta: de la 01:30 se pasa a las 03:00 a la media hora (las 02:00 no existen).
        let forward = 1_774_744_200_000;
        assert_eq!(chunks(forward, forward + 120 * MIN, &madrid), [(forward, 30 * MIN), (forward + 30 * MIN, 60 * MIN), (forward + 90 * MIN, 30 * MIN)]);
        let hours: Vec<usize> = chunks(forward, forward + 120 * MIN, &madrid).iter().map(|(at, _)| local_time(*at, &madrid).hour).collect();
        assert_eq!(hours, [1, 3, 4]);

        // El reloj se atrasa: las 02:00 a 03:00 ocurren dos veces y cuentan como una sola hora 2 larga.
        let back = 1_792_887_300_000; // 02:15, todavía en horario de verano
        assert_eq!(chunks(back, back + 150 * MIN, &madrid), [(back, 105 * MIN), (back + 105 * MIN, 45 * MIN)]);
        let second_pass = back + 60 * MIN; // 02:15 por segunda vez
        assert_eq!(chunks(second_pass, second_pass + 60 * MIN, &madrid), [(second_pass, 45 * MIN), (second_pass + 45 * MIN, 15 * MIN)]);
    }

    /// Los tramos que da el `eachHourChunk` real (Node, `TZ=Antarctica/Troll`) con cambios de dos horas.
    #[test]
    fn hour_chunks_across_a_two_hour_clock_change() {
        const MIN: i64 = 60_000;
        // Estación Troll: UTC en invierno y UTC+2 en verano, con los cambios en los mismos instantes que Madrid.
        let troll = |unix_secs: i64| madrid(unix_secs) * 2 - 7200;
        let hours = |list: &[(i64, i64)]| list.iter().map(|(at, _)| local_time(*at, &troll).hour).collect::<Vec<_>>();

        // De las 03:00 se vuelve a la 01:00. Empezando a la 01:30 de la primera vuelta, las 02:00 llegan a la
        // media hora y las 03:00 recién después de repetir dos horas.
        let back = 1_792_890_000_000;
        let first_pass = chunks(back - 90 * MIN, back + 150 * MIN, &troll);
        assert_eq!(first_pass, [(back - 90 * MIN, 30 * MIN), (back - 60 * MIN, 180 * MIN), (back + 120 * MIN, 30 * MIN)]);
        assert_eq!(hours(&first_pass), [1, 2, 3]);
        // A la 01:30 de la segunda vuelta, las 02:00 que calcula JavaScript son las de la primera, que ya pasaron:
        // el tramo dura una hora de reloj (stats.js:63).
        let second_pass = chunks(back + 30 * MIN, back + 150 * MIN, &troll);
        assert_eq!(second_pass, [(back + 30 * MIN, 60 * MIN), (back + 90 * MIN, 30 * MIN), (back + 120 * MIN, 30 * MIN)]);
        assert_eq!(hours(&second_pass), [1, 2, 3]);

        // De la 01:00 se salta a las 03:00.
        let forward = 1_774_746_000_000;
        let jump = chunks(forward - 30 * MIN, forward + 90 * MIN, &troll);
        assert_eq!(jump, [(forward - 30 * MIN, 30 * MIN), (forward, 60 * MIN), (forward + 60 * MIN, 30 * MIN)]);
        assert_eq!(hours(&jump), [0, 3, 4]);
    }

    #[test]
    fn local_dates_match_javascript() {
        let at = |ms: i64, zone: UtcOffset| {
            let local = local_time(ms, zone);
            (local.day, local.hour, local.weekday)
        };
        assert_eq!(at(0, &utc), ("1970-01-01".to_string(), 0, 4));
        assert_eq!(at(1_709_249_400_000, &utc), ("2024-02-29".to_string(), 23, 4));
        assert_eq!(at(1_709_249_400_000, &madrid), ("2024-03-01".to_string(), 0, 5));
        let buenos_aires = |_: i64| -3 * 3600;
        assert_eq!(at(1_767_225_600_000, &buenos_aires), ("2025-12-31".to_string(), 21, 3));
        assert_eq!(at(1_792_887_300_000, &madrid), ("2026-10-25".to_string(), 2, 0));
        assert_eq!(at(951_782_400_000, &utc), ("2000-02-29".to_string(), 0, 2));
        assert_eq!(at(-1000, &utc), ("1969-12-31".to_string(), 23, 3));
    }

    #[cfg(unix)]
    #[test]
    fn the_system_zone_answers_with_a_real_offset() {
        let zone = system_zone().expect("en Unix hay zona del sistema");
        let offset = zone(now_ms() / 1000);
        assert!((-16 * 3600..=16 * 3600).contains(&offset), "{offset}");
        assert_eq!(local_time(now_ms(), zone).day.len(), 10);
    }

    #[test]
    fn numbers_are_written_like_javascript() {
        assert_eq!(jsonio::stringify(&number(3.0)), "3");
        assert_eq!(jsonio::stringify(&number(-0.0)), "0");
        assert_eq!(jsonio::stringify(&number(1600.5)), "1600.5");
        assert_eq!(number(f64::NAN), Value::Null);
        let mut map = Map::new();
        add(&mut map, "n", 2.0);
        add(&mut map, "n", 0.5);
        raise(&mut map, "max", 7.0);
        raise(&mut map, "max", 3.0);
        assert_eq!(Value::Object(map), json!({"n": 2.5, "max": 7}));
    }
}
