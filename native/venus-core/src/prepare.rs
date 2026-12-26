//! Deja en disco todo lo que una versión YA INSTALADA necesita para arrancar: repone lo que falte y tenga URL,
//! rehace la copia del jar para el loader, extrae nativos antiguos y prepara la carpeta del juego.
//! Fuente: src/main/core/minecraft.js (installAssets: 286-321; mapResourcesToGameDir: 323-336; installVersion:
//! 352-390; extractNatives: 413-433), src/main/core/launch.js:134-138 y docs/contrato/minecraft-archivos.md §6-9.
//!
//! No instala loaders ni corre instaladores: lo que no tiene URL y falta se deriva al modo Calidad
//! (`ErrorCode::LibraryMissing` / `ClientJarMissing`, que dan `Error::needs_quality()`).
//! No lee ni escribe `.venus/prepared.json`.
//!
//! Todo lo que este módulo copia o extrae pasa por un temporal propio en la misma carpeta
//! (`<nombre>.<pid>-<n>.part`) y un `rename`: nunca queda un archivo a medias con el nombre final. Si el proceso
//! muere en el medio, el temporal termina en `.part`: lo alcanzan la limpieza de descargas viejas y el filtro de
//! exportación de Electron.

use std::collections::HashSet;
use std::fmt::Display;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Map, Value};
use zip::ZipArchive;

use crate::files;
use crate::jsonio;
use crate::model::{
    display_path, now_ms, CancelFlag, DownloadItem, DownloadOptions, DownloadSettings, DownloadWindow, Error, ErrorCode, Event, Events, LibraryFile, ResolvedVersion, Result, Stage,
    VerifyMode,
};
use crate::osproc;
use crate::paths::{valid_segment, Paths};
use crate::versions;

/// URL base de los objetos de assets (minecraft.js:16).
pub const RESOURCES_URL: &str = "https://resources.download.minecraft.net";
/// Descargas a la vez por defecto para jar, librerías y logging (minecraft.js:370).
pub const LIBRARY_CONCURRENCY: u32 = 16;
/// Descargas a la vez por defecto para objetos de assets (minecraft.js:305).
pub const ASSET_CONCURRENCY: u32 = 32;

/// Textos del progreso (`minecraft.libraries` y `minecraft.assets` de src/main/i18n/es/minecraft.js).
const LIBRARIES_LABEL: &str = "Librerías";
const ASSETS_LABEL: &str = "Recursos";
/// Subcarpetas que launch.js:136 crea siempre dentro de la carpeta de nativos.
const NATIVE_SUBDIRS: [&str; 4] = ["java", "jna", "lwjgl", "netty"];
/// Marcador de la extracción de nativos: guarda la firma de los jars ya extraídos (minecraft.js:416). Lo comparten
/// los dos modos, así que acá se escribe exactamente la firma que calcula Electron.
const NATIVES_MARKER: &str = ".extracted";
/// Marcador propio para los nativos que Electron no lista (`LibraryFile::optional`). Electron no lo mira ni lo
/// pisa: cada programa encuentra su marcador como lo dejó y no se vuelve a extraer en cada cambio de modo.
const OPTIONAL_NATIVES_MARKER: &str = ".extracted-rendimiento";
/// Tamaño del bloque con el que se vuelca cada entrada de un jar de nativos.
const EXTRACT_BUFFER: usize = 64 * 1024;

/// Para que dos operaciones de este proceso nunca compartan temporal.
static TEMP_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Archivos de la versión sin contar los objetos de assets, en este orden (installVersion):
/// 1. jar del cliente → `versions/<root_id>/<root_id>.jar` con `client_download` (url, sha1, size). Si no hay de
///    dónde bajarlo (sin `client_download` o con la URL vacía) y el jar no existe → `Err(ClientJarMissing)`.
/// 2. cada librería de `resolved.libraries` con URLs, salvo las `optional` (Electron no las exige: van en
///    [`optional_items`]). Una librería SIN URLs que no existe en disco → `Err(LibraryMissing)` con su nombre en
///    `detail`; si existe, se omite de la lista.
/// 3. el archivo de logging (`resolved.logging`), si hay.
/// 4. el índice de assets → `paths.asset_index(id)` con url, sha1 y size, si hay.
pub fn version_items(paths: &Paths, resolved: &ResolvedVersion) -> Result<Vec<DownloadItem>> {
    let mut items = file_items(paths, resolved)?;
    items.extend(index_item(paths, resolved)?);
    Ok(items)
}

/// Archivos que se intentan reponer pero cuya falta no impide jugar: los jars de nativos `optional` que tienen de
/// dónde bajarse. Electron no los lista (ni `installVersion` ni `quickVerify`), así que una instancia que el modo
/// Calidad da por completa no puede quedar sin arrancar acá por uno de ellos.
pub fn optional_items(resolved: &ResolvedVersion) -> Vec<DownloadItem> {
    resolved.libraries.iter().filter(|library| library.optional && !library.urls.is_empty()).map(|library| library.to_download()).collect()
}

/// Objetos del índice de assets ya presente en disco, únicos por hash:
/// URL `RESOURCES_URL/<2 hex>/<hash>` → `paths.asset_object(hash)`, `sha1 = hash`, `size`, `name = hash`.
/// Lista vacía si la versión no tiene índice. El índice (miles de entradas) se suelta al terminar.
/// `Err(NotFound)` si el índice no está en disco; `Err(InvalidData)` si un objeto no trae un sha1 válido.
pub fn asset_items(paths: &Paths, resolved: &ResolvedVersion) -> Result<Vec<DownloadItem>> {
    match &resolved.asset_index {
        Some(reference) => object_items(paths, &jsonio::read(&index_path(paths, &reference.id)?)?),
        None => Ok(Vec::new()),
    }
}

/// Verifica y repone los archivos de la versión (installVersion + installAssets). Antes de cada tanda se emite
/// `Event::Stage(Verifying)` y se pregunta a `files::missing` qué falta; `Event::Stage(Downloading)` y
/// `files::download_all` solo si falta algo, y solo con lo que falta. Con las descargas programadas activadas
/// (`downloads.schedule`) y fuera de su franja horaria, lo que falta no se baja: `Err(Offline)` con el horario en
/// el mensaje. Con todo en disco la franja no cambia nada.
/// 1. Jar, librerías y logging (concurrencia [`LIBRARY_CONCURRENCY`], etiqueta "Librerías"), con `verify`.
///    Después, en una tanda aparte, [`optional_items`]: si no se pueden bajar (sin conexión, error del servidor)
///    se emite `Event::Warning` y se sigue; solo una cancelación corta.
/// 2. El índice de assets, siempre verificado por sha1, como en minecraft.js:291.
/// 3. [`asset_items`] (concurrencia [`ASSET_CONCURRENCY`], etiqueta "Recursos"), con `verify`.
/// 4. Si el índice trae `virtual: true`: copia cada objeto a `assets/virtual/<id>/<nombre>` si falta
///    (con control de que el destino quede dentro de esa carpeta).
/// 5. Si `resolved.is_child()`: copia el jar de la raíz a `versions/<id>/<id>.jar` si falta o difiere el tamaño.
pub fn ensure_version(paths: &Paths, resolved: &ResolvedVersion, downloads: &DownloadSettings, verify: VerifyMode, events: &Events, cancel: &CancelFlag) -> Result<()> {
    let fetcher = Fetcher { missing: &files::missing, download: &|items, options| files::download_all(items, options, events, cancel), minute_of_day: &local_minute_of_day };
    ensure_with(paths, resolved, downloads, verify, events, cancel, &fetcher)
}

/// Prepara `natives/<resolved.id>/` y devuelve su ruta (launch.js:134-136; extractNatives):
/// - crea la carpeta;
/// - toma las librerías con `natives == true` que Electron también lista (las que no son `optional`); firma = sus
///   `rel` unidos por `|`; si el archivo `.extracted` de la carpeta ya tiene esa firma, no extrae nada (sin nativos
///   y sin marcador la firma vacía coincide: no se escribe);
/// - de cada jar que exista, extrae toda entrada que no sea carpeta ni empiece por un prefijo de `exclude`,
///   leyendo el zip por bloques (crate `zip`, solo deflate) y descartando rutas que salgan de la carpeta (zip-slip).
///   Un jar que no se puede leer como zip → `Err(Verify)`; una entrada que no se puede escribir se saltea;
/// - escribe `.extracted` con la firma;
/// - hace lo mismo con los nativos `optional` y su propio marcador `.extracted-rendimiento`, que solo se escribe
///   cuando todos esos jars estaban y se pudieron extraer (uno ausente o dañado se reintenta la próxima vez y no
///   corta el arranque);
/// - crea siempre las subcarpetas `java`, `jna`, `lwjgl`, `netty`.
pub fn extract_natives(paths: &Paths, resolved: &ResolvedVersion) -> Result<PathBuf> {
    let dir = paths.natives(folder_id(resolved)?);
    create_dir(&dir)?;
    extract_old_natives(&dir, resolved)?;
    for sub in NATIVE_SUBDIRS {
        create_dir(&dir.join(sub))?;
    }
    Ok(dir)
}

/// Crea la carpeta del juego y, si el índice de assets trae `map_to_resources: true` (versiones pre-1.6), copia
/// cada objeto a `<game_dir>/resources/<nombre>` si falta (mapResourcesToGameDir). Un índice ausente o ilegible y
/// un objeto ausente se ignoran.
pub fn prepare_game_dir(paths: &Paths, resolved: &ResolvedVersion, game_dir: &Path) -> Result<()> {
    create_dir(game_dir)?;
    let Some(reference) = &resolved.asset_index else { return Ok(()) };
    let Ok(index_file) = index_path(paths, &reference.id) else { return Ok(()) };
    let Ok(Some(index)) = jsonio::read_opt(&index_file) else { return Ok(()) };
    if !truthy(index.get("map_to_resources")) {
        return Ok(());
    }
    let base = game_dir.join("resources");
    for (name, object) in objects(&index).into_iter().flatten() {
        let (Some(dest), Some(hash)) = (safe_join(&base, name), object_hash(object)) else { continue };
        if dest.exists() {
            continue;
        }
        create_parent(&dest)?;
        // Igual que minecraft.js:334: si el objeto no está, el juego arranca sin ese recurso.
        let _ = copy_file(&paths.asset_object(hash), &dest);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Lista de archivos
// ---------------------------------------------------------------------------------------------------------------

/// Jar del cliente, librerías con URL y logging: lo que installVersion baja en la primera tanda.
fn file_items(paths: &Paths, resolved: &ResolvedVersion) -> Result<Vec<DownloadItem>> {
    let mut items = Vec::with_capacity(resolved.libraries.len() + 2);
    let jar = versions::client_jar(paths, resolved);
    let client = resolved.client_download.as_ref();
    if !client.is_some_and(|client| !client.url.is_empty()) && !jar.exists() {
        return Err(Error::new(ErrorCode::ClientJarMissing, format!("Falta el .jar de {}", resolved.root_id)).with_detail(resolved.root_id.as_str()));
    }
    if let Some(client) = client {
        items.push(DownloadItem { name: format!("{}.jar", resolved.root_id), urls: url_list(&client.url), path: jar, sha1: client.sha1.clone(), size: client.size });
    }
    for library in resolved.libraries.iter().filter(|library| !library.optional) {
        if !library.urls.is_empty() {
            items.push(library.to_download());
        } else if !library.path.exists() {
            let message = format!("Falta la librería {} (la tiene que generar el instalador)", library.name);
            return Err(Error::new(ErrorCode::LibraryMissing, message).with_detail(library.name.as_str()));
        }
    }
    if let Some(logging) = &resolved.logging {
        items.push(DownloadItem { name: logging.id.clone(), urls: url_list(&logging.url), path: logging.path.clone(), sha1: logging.sha1.clone(), size: logging.size });
    }
    Ok(items)
}

/// El índice de assets como descarga, si la versión tiene.
fn index_item(paths: &Paths, resolved: &ResolvedVersion) -> Result<Option<DownloadItem>> {
    let Some(reference) = &resolved.asset_index else { return Ok(None) };
    let path = index_path(paths, &reference.id)?;
    Ok(Some(DownloadItem { name: format!("{}.json", reference.id), urls: url_list(&reference.url), path, sha1: reference.sha1.clone(), size: reference.size }))
}

/// `assets/virtual/<id>/`: de ahí leen los recursos por nombre las versiones con índice `virtual`.
fn virtual_dir(paths: &Paths, id: &str) -> PathBuf {
    paths.assets().join("virtual").join(id)
}

/// `assets/indexes/<id>.json`. El id sale del JSON de versión y termina siendo un nombre de archivo y de carpeta
/// (`assets/virtual/<id>`): tiene que ser un solo segmento de ruta.
fn index_path(paths: &Paths, id: &str) -> Result<PathBuf> {
    if valid_segment(id) {
        Ok(paths.asset_index(id))
    } else {
        Err(Error::new(ErrorCode::InvalidData, format!("El índice de recursos tiene un id que no sirve como nombre de archivo: {id}")).with_detail(id))
    }
}

/// Una URL del JSON como lista: vacía si el JSON no la trae (igual que `.filter(Boolean)` de http.js:934).
fn url_list(url: &str) -> Vec<String> {
    if url.is_empty() {
        Vec::new()
    } else {
        vec![url.to_owned()]
    }
}

/// `objects` del índice: nombre del recurso → `{hash, size}`.
fn objects(index: &Value) -> Option<&Map<String, Value>> {
    index.get("objects").and_then(Value::as_object)
}

/// sha1 de un objeto del índice. Tiene que ser hexadecimal de 40 caracteres: forma parte de la ruta y de la URL.
fn object_hash(object: &Value) -> Option<&str> {
    object.get("hash").and_then(Value::as_str).filter(|hash| hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Los objetos del índice como descargas, sin repetir hash y en el orden del archivo (minecraft.js:293-303).
fn object_items(paths: &Paths, index: &Value) -> Result<Vec<DownloadItem>> {
    let Some(objects) = objects(index) else { return Ok(Vec::new()) };
    let mut seen = HashSet::with_capacity(objects.len());
    let mut items = Vec::new();
    for (name, object) in objects {
        let Some(hash) = object_hash(object) else {
            return Err(Error::new(ErrorCode::InvalidData, format!("El índice de recursos trae un objeto sin sha1 válido: {name}")).with_detail(name.as_str()));
        };
        if seen.insert(hash) {
            items.push(DownloadItem {
                name: hash.to_owned(),
                urls: vec![format!("{RESOURCES_URL}/{}/{hash}", &hash[..2])],
                path: paths.asset_object(hash),
                sha1: Some(hash.to_owned()),
                size: object.get("size").and_then(Value::as_u64),
            });
        }
    }
    Ok(items)
}

/// Verdadero como lo entiende JavaScript en `if (index.virtual)`.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Verificación y descarga
// ---------------------------------------------------------------------------------------------------------------

/// `files::missing`: los elementos que no sirven tal como están en disco.
type MissingFn<'a> = &'a dyn Fn(&[DownloadItem], VerifyMode) -> Result<Vec<DownloadItem>>;
/// `files::download_all` con los eventos y la cancelación ya puestos.
type DownloadFn<'a> = &'a dyn Fn(&[DownloadItem], &DownloadOptions) -> Result<()>;

/// Lo que `ensure_version` usa de `files` y del reloj, separado para que las pruebas pongan un descargador y una
/// hora de mentira.
struct Fetcher<'a> {
    missing: MissingFn<'a>,
    download: DownloadFn<'a>,
    /// Minuto del día en la hora local (0 a 1439).
    minute_of_day: &'a dyn Fn() -> u16,
}

/// Minuto del día en la hora local, como `minutesOfDay(new Date())` de downloadschedule/window.js.
fn local_minute_of_day() -> u16 {
    let (hour, minute, _) = osproc::local_clock(now_ms());
    (hour * 60 + minute) as u16
}

/// Una pasada de `ensure_version`: recuerda la etapa anunciada para no repetir el mismo evento.
struct Run<'a> {
    downloads: &'a DownloadSettings,
    events: &'a Events,
    cancel: &'a CancelFlag,
    fetcher: &'a Fetcher<'a>,
    stage: Option<Stage>,
}

impl Run<'_> {
    fn announce(&mut self, stage: Stage) {
        if self.stage != Some(stage) {
            self.stage = Some(stage);
            self.events.emit(Event::Stage(stage));
        }
    }

    /// Comprueba una tanda y baja solo lo que falta.
    fn fetch(&mut self, items: &[DownloadItem], verify: VerifyMode, default_concurrency: u32, label: &str) -> Result<()> {
        self.cancel.check()?;
        self.announce(Stage::Verifying);
        let pending = (self.fetcher.missing)(items, verify)?;
        if pending.is_empty() {
            return Ok(());
        }
        self.cancel.check()?;
        // Descargas programadas: fuera de la franja Electron deja todo en pausa hasta que abra o el usuario elija
        // «Bajar ahora», un permiso que vive solo en su memoria. Acá no se baja nada a espaldas de ese horario.
        if let Some(window) = self.downloads.schedule.filter(|window| !window.contains((self.fetcher.minute_of_day)())) {
            let message = format!(
                "Faltan archivos y las descargas están programadas de {} a {}. Esperá a ese horario o abrí el modo Calidad y elegí «Bajar ahora».",
                DownloadWindow::clock(window.from),
                DownloadWindow::clock(window.to)
            );
            return Err(Error::new(ErrorCode::Offline, message).with_detail(pending[0].name.as_str()));
        }
        self.announce(Stage::Downloading);
        let options = DownloadOptions { settings: *self.downloads, default_concurrency, verify, label: label.to_owned() };
        (self.fetcher.download)(&pending, &options)
    }

    /// Tanda de lo que Electron no exige: si no se puede bajar se avisa y se sigue. Solo corta una cancelación.
    fn fetch_optional(&mut self, items: &[DownloadItem], verify: VerifyMode) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        match self.fetch(items, verify, LIBRARY_CONCURRENCY, LIBRARIES_LABEL) {
            Err(err) if err.code != ErrorCode::Cancelled => {
                let warning = format!("No se pudieron bajar archivos nativos que el modo Calidad no usa ({}). El juego se abre igual; si no arranca, probá de nuevo con conexión a internet.", err.message);
                self.events.emit(Event::Warning(warning));
                Ok(())
            }
            other => other,
        }
    }
}

fn ensure_with(paths: &Paths, resolved: &ResolvedVersion, downloads: &DownloadSettings, verify: VerifyMode, events: &Events, cancel: &CancelFlag, fetcher: &Fetcher) -> Result<()> {
    let mut run = Run { downloads, events, cancel, fetcher, stage: None };
    run.announce(Stage::Verifying);
    run.fetch(&file_items(paths, resolved)?, verify, LIBRARY_CONCURRENCY, LIBRARIES_LABEL)?;
    run.fetch_optional(&optional_items(resolved), verify)?;

    if let (Some(reference), Some(index)) = (&resolved.asset_index, index_item(paths, resolved)?) {
        let index_file = index.path.clone();
        run.fetch(&[index], VerifyMode::Hash, LIBRARY_CONCURRENCY, LIBRARIES_LABEL)?;
        // El índice ya leído se suelta acá: durante la descarga solo queda la lista de objetos.
        let (items, is_virtual) = {
            let index = jsonio::read(&index_file)?;
            (object_items(paths, &index)?, truthy(index.get("virtual")))
        };
        run.fetch(&items, verify, ASSET_CONCURRENCY, ASSETS_LABEL)?;
        drop(items);
        if is_virtual {
            cancel.check()?;
            copy_virtual_assets(paths, &index_file, &virtual_dir(paths, &reference.id))?;
        }
    }

    cancel.check()?;
    if resolved.is_child() {
        copy_child_jar(paths, resolved)?;
    }
    Ok(())
}

/// Índices con `virtual: true` (el `legacy` de 1.6 a 1.7.2): copia cada objeto con su nombre a `base` si falta
/// (minecraft.js:310-319).
fn copy_virtual_assets(paths: &Paths, index_file: &Path, base: &Path) -> Result<()> {
    let index = jsonio::read(index_file)?;
    for (name, object) in objects(&index).into_iter().flatten() {
        let (Some(dest), Some(hash)) = (safe_join(base, name), object_hash(object)) else { continue };
        if dest.exists() {
            continue;
        }
        create_parent(&dest)?;
        let source = paths.asset_object(hash);
        copy_file(&source, &dest).map_err(|err| Error::io(format!("copiar {} a {}", source.display(), dest.display()), &err))?;
    }
    Ok(())
}

/// Los loaders necesitan el .jar del cliente con el nombre de su propia versión (minecraft.js:379-388); además es el
/// jar que va al classpath y el que exige `quickVerify`.
fn copy_child_jar(paths: &Paths, resolved: &ResolvedVersion) -> Result<()> {
    let target = paths.version_jar(folder_id(resolved)?);
    let source = versions::client_jar(paths, resolved);
    let source_size = fs::metadata(&source).map_err(|err| Error::io(format!("leer {}", source.display()), &err))?.len();
    if fs::metadata(&target).is_ok_and(|current| current.len() == source_size) {
        return Ok(());
    }
    create_parent(&target)?;
    copy_file(&source, &target).map_err(|err| Error::io(format!("copiar {} a {}", source.display(), target.display()), &err))
}

// ---------------------------------------------------------------------------------------------------------------
// Nativos de formato antiguo
// ---------------------------------------------------------------------------------------------------------------

/// `extractNatives` sin la creación de la carpeta: marcador, extracción y marcador nuevo. Los jars que Electron
/// lista van con su mismo marcador y sus mismas reglas; los `optional`, con un marcador propio.
fn extract_old_natives(dir: &Path, resolved: &ResolvedVersion) -> Result<()> {
    let (optional, listed): (Vec<&LibraryFile>, Vec<&LibraryFile>) = resolved.libraries.iter().filter(|library| library.natives).partition(|library| library.optional);
    extract_group(dir, NATIVES_MARKER, &listed, true)?;
    extract_group(dir, OPTIONAL_NATIVES_MARKER, &optional, false)
}

/// Extrae un grupo de jars de nativos si la firma del grupo (sus `rel` unidos por `|`) no es la que guarda
/// `marker_name`. Con `required`, igual que Electron: un jar ausente se saltea, uno dañado es un error y el
/// marcador se escribe siempre. Sin `required`, un jar ausente o dañado deja el marcador sin escribir para que se
/// vuelva a intentar en el próximo arranque.
fn extract_group(dir: &Path, marker_name: &str, jars: &[&LibraryFile], required: bool) -> Result<()> {
    let signature = jars.iter().map(|library| library.rel.as_str()).collect::<Vec<_>>().join("|");
    let marker = dir.join(marker_name);
    if fs::read_to_string(&marker).unwrap_or_default() == signature {
        return Ok(());
    }
    let mut complete = true;
    for library in jars {
        let extracted = library.path.exists() && match extract_jar(&library.path, dir, &library.exclude) {
            Ok(()) => true,
            Err(err) if required => return Err(err),
            Err(_) => false,
        };
        complete &= extracted;
    }
    if !required && !complete {
        return Ok(());
    }
    fs::write(&marker, signature).map_err(|err| Error::io(format!("escribir {}", marker.display()), &err))
}

/// Extrae un jar de nativos en `dir`. El zip se recorre entrada por entrada y cada una se vuelca por bloques:
/// en memoria solo quedan el directorio central del zip y un bloque.
fn extract_jar(jar: &Path, dir: &Path, exclude: &[String]) -> Result<()> {
    let file = File::open(jar).map_err(|err| Error::io(format!("abrir {}", jar.display()), &err))?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(|err| damaged_jar(jar, err))?;
    let mut buffer = vec![0u8; EXTRACT_BUFFER];
    for position in 0..archive.len() {
        let mut entry = archive.by_index(position).map_err(|err| damaged_jar(jar, err))?;
        let name = entry.name();
        if entry.is_dir() || exclude.iter().any(|prefix| name.starts_with(prefix.as_str())) {
            continue;
        }
        let Some(dest) = safe_join(dir, name) else { continue };
        create_parent(&dest)?;
        write_entry(&mut entry, &dest, &mut buffer).map_err(|err| damaged_jar(jar, err))?;
    }
    Ok(())
}

fn damaged_jar(jar: &Path, why: impl Display) -> Error {
    Error::new(ErrorCode::Verify, format!("El archivo de nativos {} está dañado: {why}", jar.display())).with_detail(display_path(jar))
}

/// Vuelca una entrada del zip en `dest`. Devuelve error solo si falla la LECTURA (zip dañado). Si el archivo no se
/// puede escribir se deja como estaba, igual que Electron (minecraft.js:429): en Windows puede tenerlo tomado una
/// partida abierta, y entonces ya está extraído.
fn write_entry(entry: &mut impl Read, dest: &Path, buffer: &mut [u8]) -> io::Result<()> {
    let temp = temp_beside(dest);
    let Ok(mut out) = File::create(&temp) else { return Ok(()) };
    let outcome = loop {
        match entry.read(buffer) {
            Ok(0) => break Ok(true),
            Ok(read) => {
                if out.write_all(&buffer[..read]).is_err() {
                    break Ok(false);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => break Err(err),
        }
    };
    drop(out);
    if !matches!(outcome, Ok(true)) || fs::rename(&temp, dest).is_err() {
        let _ = fs::remove_file(&temp);
    }
    outcome.map(|_| ())
}

// ---------------------------------------------------------------------------------------------------------------
// Rutas y copias
// ---------------------------------------------------------------------------------------------------------------

/// `resolved.id` como nombre de carpeta (`natives/<id>`, `versions/<id>`). Sale del campo `id` del JSON de versión,
/// así que antes de escribir se comprueba que sea un solo segmento de ruta.
fn folder_id(resolved: &ResolvedVersion) -> Result<&str> {
    if valid_segment(&resolved.id) {
        Ok(&resolved.id)
    } else {
        Err(Error::new(ErrorCode::InvalidData, format!("El id de versión no sirve como nombre de carpeta: {}", resolved.id)).with_detail(resolved.id.as_str()))
    }
}

/// Une a `base` una ruta relativa que viene de afuera (el nombre de una entrada de zip o de un recurso del índice),
/// sin salir de `base`: el control `path.resolve(base, nombre).startsWith(base + sep)` de Electron.
/// `None` si la ruta es absoluta, sube con `..` por encima de `base` o no nombra ningún archivo.
fn safe_join(base: &Path, name: &str) -> Option<PathBuf> {
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    if name.starts_with(separators) || name.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in name.split(separators) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            // En Windows `C:` o `archivo:flujo` no son nombres de archivo dentro de la carpeta.
            _ if cfg!(windows) && part.contains(':') => return None,
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.iter().fold(base.to_path_buf(), |path, part| path.join(part)))
}

fn create_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|err| Error::io(format!("crear {}", dir.display()), &err))
}

fn create_parent(path: &Path) -> Result<()> {
    path.parent().map_or(Ok(()), create_dir)
}

/// Temporal propio al lado de `dest` (misma carpeta, para que el `rename` final sea atómico).
fn temp_beside(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}-{}.part", std::process::id(), TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
    dest.with_file_name(name)
}

/// Copia `source` a `dest` pasando por un temporal.
fn copy_file(source: &Path, dest: &Path) -> io::Result<()> {
    let temp = temp_beside(dest);
    let copied = fs::copy(source, &temp).and_then(|_| fs::rename(&temp, dest));
    if copied.is_err() {
        let _ = fs::remove_file(&temp);
    }
    copied
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;
    use crate::model::{AssetIndexRef, ClientDownload, JavaRequirement, LoggingConfig};
    use crate::testutil::TempDir;

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const HASH_C: &str = "cccccccccccccccccccccccccccccccccccccccc";

    fn version(id: &str, root_id: &str) -> ResolvedVersion {
        ResolvedVersion {
            id: id.into(),
            root_id: root_id.into(),
            chain: vec![id.into()],
            version_type: None,
            main_class: "Main".into(),
            minecraft_arguments: None,
            jvm_arguments: vec![],
            game_arguments: vec![],
            default_user_jvm: None,
            libraries: vec![],
            asset_index: None,
            assets: None,
            java: JavaRequirement { component: "jre-legacy".into(), major: 8 },
            logging: None,
            client_download: None,
            hash: String::new(),
            has_arm64_mac_natives: false,
        }
    }

    fn library(paths: &Paths, name: &str, rel: &str, urls: &[&str]) -> LibraryFile {
        LibraryFile {
            name: name.into(),
            rel: rel.into(),
            path: paths.library(rel),
            urls: urls.iter().map(|url| url.to_string()).collect(),
            sha1: None,
            size: None,
            classpath: true,
            natives: false,
            exclude: vec![],
            optional: false,
        }
    }

    fn natives_library(paths: &Paths, rel: &str, exclude: &[&str]) -> LibraryFile {
        LibraryFile { classpath: false, natives: true, exclude: exclude.iter().map(|prefix| prefix.to_string()).collect(), ..library(paths, "org.lwjgl:lwjgl-platform:2.9.4:natives-linux", rel, &[]) }
    }

    fn client(size: u64) -> ClientDownload {
        ClientDownload { url: "https://piston-data.mojang.com/client.jar".into(), sha1: Some(HASH_C.into()), size: Some(size) }
    }

    fn index_ref(id: &str) -> AssetIndexRef {
        AssetIndexRef { id: id.into(), url: format!("https://piston-meta.mojang.com/{id}.json"), sha1: Some(HASH_C.into()), size: None }
    }

    fn put(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn put_index(paths: &Paths, id: &str, json: &str) {
        put(&paths.asset_index(id), json.as_bytes());
    }

    fn put_zip(path: &Path, entries: &[(&str, &[u8], CompressionMethod)]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut writer = ZipWriter::new(File::create(path).unwrap());
        for (name, bytes, method) in entries {
            let options = SimpleFileOptions::default().compression_method(*method);
            if name.ends_with('/') {
                writer.add_directory(*name, options).unwrap();
            } else {
                writer.start_file(*name, options).unwrap();
                writer.write_all(bytes).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// Descargador de mentira: "falta" lo que no existe, y "bajar" escribe el contenido preparado (o `x`).
    #[derive(Default)]
    struct FakeFiles {
        contents: HashMap<PathBuf, Vec<u8>>,
        failure: Option<Error>,
        /// Franja de descargas programadas y minuto del día "actual".
        schedule: Option<DownloadWindow>,
        minute: u16,
        checks: RefCell<Vec<(Vec<String>, VerifyMode)>>,
        batches: RefCell<Vec<(Vec<String>, DownloadOptions)>>,
    }

    impl FakeFiles {
        fn missing(&self, items: &[DownloadItem], mode: VerifyMode) -> Result<Vec<DownloadItem>> {
            self.checks.borrow_mut().push((items.iter().map(|item| item.name.clone()).collect(), mode));
            Ok(items.iter().filter(|item| !item.path.exists()).cloned().collect())
        }

        fn download(&self, items: &[DownloadItem], options: &DownloadOptions) -> Result<()> {
            self.batches.borrow_mut().push((items.iter().map(|item| item.name.clone()).collect(), options.clone()));
            if let Some(failure) = &self.failure {
                return Err(failure.clone());
            }
            for item in items {
                put(&item.path, self.contents.get(&item.path).map_or(b"x".as_slice(), Vec::as_slice));
            }
            Ok(())
        }

        fn ensure(&self, paths: &Paths, resolved: &ResolvedVersion, verify: VerifyMode, events: &Events, cancel: &CancelFlag) -> Result<()> {
            let settings = DownloadSettings { max_kbps: 512, concurrency: 0, offline: false, schedule: self.schedule };
            let fetcher = Fetcher { missing: &|items, mode| self.missing(items, mode), download: &|items, options| self.download(items, options), minute_of_day: &|| self.minute };
            ensure_with(paths, resolved, &settings, verify, events, cancel, &fetcher)
        }
    }

    fn stage_recorder() -> (Events, Arc<Mutex<Vec<Stage>>>) {
        let stages = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stages);
        let events = Events::new(move |event| {
            if let Event::Stage(stage) = event {
                sink.lock().unwrap().push(stage);
            }
        });
        (events, stages)
    }

    #[test]
    fn version_items_follow_install_order() {
        let temp = TempDir::new("prepare-items");
        let paths = Paths::new(temp.path());
        let mut resolved = version("fabric-loader-0.16-1.21", "1.21");
        resolved.client_download = Some(client(10));
        let mut with_url = library(&paths, "net.fabricmc:fabric-loader:0.16", "net/fabricmc/fabric-loader/0.16/fabric-loader-0.16.jar", &["https://maven.fabricmc.net/a.jar", "https://libraries.minecraft.net/a.jar"]);
        with_url.sha1 = Some(HASH_A.into());
        with_url.size = Some(7);
        let generated = library(&paths, "net.minecraftforge:forge:47:client", "net/minecraftforge/forge/47/forge-47-client.jar", &[]);
        put(&generated.path, b"generado");
        resolved.libraries = vec![with_url.clone(), generated];
        resolved.logging = Some(LoggingConfig { argument: "-Dlog4j.configurationFile=${path}".into(), id: "client-1.21.2.xml".into(), url: "https://piston-data.mojang.com/log.xml".into(), sha1: Some(HASH_B.into()), size: Some(3), path: paths.log_config("client-1.21.2.xml") });
        resolved.asset_index = Some(index_ref("17"));

        let items = version_items(&paths, &resolved).unwrap();
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["1.21.jar", "net.fabricmc:fabric-loader:0.16", "client-1.21.2.xml", "17.json"]);
        assert_eq!(items[0], DownloadItem { name: "1.21.jar".into(), urls: vec!["https://piston-data.mojang.com/client.jar".into()], path: paths.version_jar("1.21"), sha1: Some(HASH_C.into()), size: Some(10) });
        assert_eq!(items[1], with_url.to_download());
        assert_eq!(items[1].urls.len(), 2);
        assert_eq!(items[2].path, paths.log_config("client-1.21.2.xml"));
        assert_eq!(items[2].size, Some(3));
        assert_eq!(items[3], DownloadItem { name: "17.json".into(), urls: vec!["https://piston-meta.mojang.com/17.json".into()], path: paths.asset_index("17"), sha1: Some(HASH_C.into()), size: None });
    }

    #[test]
    fn library_without_url_must_already_exist() {
        let temp = TempDir::new("prepare-nourl");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.20.1-forge-47", "1.20.1");
        resolved.client_download = Some(client(10));
        resolved.libraries = vec![library(&paths, "net.minecraftforge:forge:47:client", "net/minecraftforge/forge/47/forge-47-client.jar", &[])];

        let err = version_items(&paths, &resolved).unwrap_err();
        assert_eq!(err.code, ErrorCode::LibraryMissing);
        assert_eq!(err.detail.as_deref(), Some("net.minecraftforge:forge:47:client"));
        assert!(err.needs_quality());
    }

    #[test]
    fn client_jar_without_download_must_already_exist() {
        let temp = TempDir::new("prepare-jar");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.0-custom", "1.0-custom");

        let err = version_items(&paths, &resolved).unwrap_err();
        assert_eq!(err.code, ErrorCode::ClientJarMissing);
        assert_eq!(err.detail.as_deref(), Some("1.0-custom"));
        assert!(err.needs_quality());

        // Una URL vacía tampoco sirve para bajarlo.
        resolved.client_download = Some(ClientDownload { url: String::new(), sha1: None, size: Some(3) });
        assert_eq!(version_items(&paths, &resolved).unwrap_err().code, ErrorCode::ClientJarMissing);

        put(&paths.version_jar("1.0-custom"), b"jar");
        let items = version_items(&paths, &resolved).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].urls.is_empty());
        assert_eq!(items[0].size, Some(3));

        // Sin `downloads.client` el jar que ya está no se verifica ni se baja.
        resolved.client_download = None;
        assert!(version_items(&paths, &resolved).unwrap().is_empty());
    }

    #[test]
    fn asset_items_are_unique_by_hash() {
        let temp = TempDir::new("prepare-assets");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.21", "1.21");
        assert!(asset_items(&paths, &resolved).unwrap().is_empty());

        resolved.asset_index = Some(index_ref("17"));
        assert_eq!(asset_items(&paths, &resolved).unwrap_err().code, ErrorCode::NotFound);

        put_index(&paths, "17", &format!(r#"{{"objects":{{"minecraft/sounds/z.ogg":{{"hash":"{HASH_B}","size":20}},"icons/icon.png":{{"hash":"{HASH_A}","size":10}},"copia.ogg":{{"hash":"{HASH_B}","size":20}}}}}}"#));
        let items = asset_items(&paths, &resolved).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0],
            DownloadItem { name: HASH_B.into(), urls: vec![format!("https://resources.download.minecraft.net/bb/{HASH_B}")], path: paths.assets().join("objects").join("bb").join(HASH_B), sha1: Some(HASH_B.into()), size: Some(20) }
        );
        assert_eq!(items[1].name, HASH_A);
        assert_eq!(items[1].size, Some(10));

        put_index(&paths, "17", r#"{"objects":{"x":{"hash":"../../../fuera","size":1}}}"#);
        let err = asset_items(&paths, &resolved).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidData);
        assert_eq!(err.detail.as_deref(), Some("x"));

        put_index(&paths, "17", "{}");
        assert!(asset_items(&paths, &resolved).unwrap().is_empty());
    }

    #[test]
    fn asset_index_id_must_be_a_single_segment() {
        let temp = TempDir::new("prepare-indexid");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.21", "1.21");
        put(&paths.version_jar("1.21"), b"jar");
        resolved.asset_index = Some(index_ref("../../fuera"));
        assert_eq!(version_items(&paths, &resolved).unwrap_err().code, ErrorCode::InvalidData);
        assert_eq!(asset_items(&paths, &resolved).unwrap_err().code, ErrorCode::InvalidData);
        // Al lanzar no se copia nada, pero la carpeta del juego se crea igual.
        let game_dir = temp.path().join("instances").join("uno");
        prepare_game_dir(&paths, &resolved, &game_dir).unwrap();
        assert!(game_dir.is_dir());
    }

    #[test]
    fn ensure_only_verifies_when_nothing_is_missing() {
        let temp = TempDir::new("prepare-ensure-ok");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.21", "1.21");
        resolved.client_download = Some(client(3));
        resolved.libraries = vec![library(&paths, "a:b:1", "a/b/1/b-1.jar", &["https://libraries.minecraft.net/a/b/1/b-1.jar"])];
        resolved.asset_index = Some(index_ref("17"));
        put(&paths.version_jar("1.21"), b"jar");
        put(&resolved.libraries[0].path, b"lib");
        put_index(&paths, "17", &format!(r#"{{"objects":{{"a.png":{{"hash":"{HASH_A}","size":1}}}}}}"#));
        put(&paths.asset_object(HASH_A), b"a");

        let fake = FakeFiles::default();
        let (events, stages) = stage_recorder();
        fake.ensure(&paths, &resolved, VerifyMode::Size, &events, &CancelFlag::new()).unwrap();

        assert_eq!(*stages.lock().unwrap(), [Stage::Verifying]);
        assert!(fake.batches.borrow().is_empty());
        let checks = fake.checks.borrow();
        assert_eq!(checks.len(), 3);
        assert_eq!(checks[0], (vec!["1.21.jar".to_string(), "a:b:1".to_string()], VerifyMode::Size));
        // El índice se comprueba siempre por sha1, aunque el resto vaya por tamaño.
        assert_eq!(checks[1], (vec!["17.json".to_string()], VerifyMode::Hash));
        assert_eq!(checks[2], (vec![HASH_A.to_string()], VerifyMode::Size));
        // Una versión que no hereda no recibe copia del jar ni carpeta virtual.
        assert_eq!(file_names(&paths.version_dir("1.21")), ["1.21.jar"]);
        assert!(!paths.assets().join("virtual").exists());
    }

    #[test]
    fn ensure_downloads_what_is_missing_in_two_batches() {
        let temp = TempDir::new("prepare-ensure-missing");
        let paths = Paths::new(temp.path());
        let mut resolved = version("fabric-loader-0.16-1.21", "1.21");
        resolved.client_download = Some(client(9));
        let present = library(&paths, "a:present:1", "a/present/1/present-1.jar", &["https://libraries.minecraft.net/p.jar"]);
        let absent = library(&paths, "a:absent:1", "a/absent/1/absent-1.jar", &["https://maven.fabricmc.net/a.jar"]);
        put(&present.path, b"lib");
        resolved.libraries = vec![absent, present];
        resolved.asset_index = Some(index_ref("17"));
        put(&paths.asset_object(HASH_A), b"a");

        let mut fake = FakeFiles::default();
        fake.contents.insert(paths.version_jar("1.21"), b"jar-nuevo".to_vec());
        fake.contents.insert(paths.asset_index("17"), format!(r#"{{"objects":{{"a.png":{{"hash":"{HASH_A}","size":1}},"b.png":{{"hash":"{HASH_B}","size":1}}}}}}"#).into_bytes());
        let (events, stages) = stage_recorder();
        fake.ensure(&paths, &resolved, VerifyMode::Hash, &events, &CancelFlag::new()).unwrap();

        // Solo se anuncia una etapa cuando cambia.
        assert_eq!(*stages.lock().unwrap(), [Stage::Verifying, Stage::Downloading, Stage::Verifying, Stage::Downloading, Stage::Verifying, Stage::Downloading]);
        let batches = fake.batches.borrow();
        assert_eq!(batches.len(), 3);
        // Al descargador solo llega lo que falta.
        assert_eq!(batches[0].0, ["1.21.jar", "a:absent:1"]);
        assert_eq!(batches[0].1, DownloadOptions { settings: DownloadSettings { max_kbps: 512, concurrency: 0, offline: false, schedule: None }, default_concurrency: 16, verify: VerifyMode::Hash, label: "Librerías".into() });
        assert_eq!(batches[1].0, ["17.json"]);
        assert_eq!(batches[1].1.verify, VerifyMode::Hash);
        assert_eq!(batches[2].0, [HASH_B]);
        assert_eq!((batches[2].1.default_concurrency, batches[2].1.label.as_str(), batches[2].1.verify), (32, "Recursos", VerifyMode::Hash));
        // El jar de la raíz queda copiado con el nombre del loader, sin temporales al lado.
        assert_eq!(fs::read(paths.version_jar("fabric-loader-0.16-1.21")).unwrap(), b"jar-nuevo");
        assert_eq!(file_names(&paths.version_dir("fabric-loader-0.16-1.21")), ["fabric-loader-0.16-1.21.jar"]);
    }

    #[test]
    fn ensure_redoes_the_child_jar_only_when_the_size_differs() {
        let temp = TempDir::new("prepare-ensure-jar");
        let paths = Paths::new(temp.path());
        let resolved = version("1.20.1-forge-47", "1.20.1");
        let child = paths.version_jar("1.20.1-forge-47");
        put(&paths.version_jar("1.20.1"), b"cliente");
        let fake = FakeFiles::default();
        let ensure = || fake.ensure(&paths, &resolved, VerifyMode::Size, &Events::none(), &CancelFlag::new());

        // Mismo tamaño: no se toca aunque el contenido sea otro (minecraft.js:384).
        put(&child, b"CLIENTE");
        ensure().unwrap();
        assert_eq!(fs::read(&child).unwrap(), b"CLIENTE");

        put(&child, b"viejo");
        ensure().unwrap();
        assert_eq!(fs::read(&child).unwrap(), b"cliente");

        fs::remove_dir_all(paths.version_dir("1.20.1-forge-47")).unwrap();
        ensure().unwrap();
        assert_eq!(fs::read(&child).unwrap(), b"cliente");
        assert!(fake.batches.borrow().is_empty());
    }

    #[test]
    fn ensure_copies_virtual_assets() {
        let temp = TempDir::new("prepare-ensure-virtual");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.6.4", "1.6.4");
        resolved.asset_index = Some(index_ref("legacy"));
        put(&paths.version_jar("1.6.4"), b"jar");
        put_index(
            &paths,
            "legacy",
            &format!(r#"{{"virtual":true,"objects":{{"sounds/step/grass1.ogg":{{"hash":"{HASH_A}","size":1}},"../../fuera.ogg":{{"hash":"{HASH_B}","size":1}},"lang/en_US.lang":{{"hash":"{HASH_B}","size":1}}}}}}"#),
        );
        let base = virtual_dir(&paths, "legacy");
        assert_eq!(base, paths.assets().join("virtual").join("legacy"));
        put(&base.join("lang").join("en_US.lang"), b"ya estaba");

        let fake = FakeFiles::default();
        fake.ensure(&paths, &resolved, VerifyMode::Size, &Events::none(), &CancelFlag::new()).unwrap();

        assert_eq!(fs::read(base.join("sounds").join("step").join("grass1.ogg")).unwrap(), b"x");
        assert_eq!(fs::read(base.join("lang").join("en_US.lang")).unwrap(), b"ya estaba");
        assert!(!paths.assets().join("fuera.ogg").exists());
        assert_eq!(file_names(&base.join("sounds").join("step")), ["grass1.ogg"]);
    }

    #[test]
    fn ensure_stops_on_errors_and_cancellation() {
        let temp = TempDir::new("prepare-ensure-fail");
        let paths = Paths::new(temp.path());
        let mut resolved = version("fabric-loader-0.16-1.21", "1.21");
        resolved.client_download = Some(client(3));
        resolved.asset_index = Some(index_ref("17"));

        let fake = FakeFiles { failure: Some(Error::new(ErrorCode::Offline, "sin conexión")), ..FakeFiles::default() };
        let err = fake.ensure(&paths, &resolved, VerifyMode::Size, &Events::none(), &CancelFlag::new()).unwrap_err();
        assert_eq!(err.code, ErrorCode::Offline);
        assert_eq!(fake.batches.borrow().len(), 1);
        assert!(!paths.version_dir("fabric-loader-0.16-1.21").exists());

        let cancel = CancelFlag::new();
        cancel.cancel();
        let fake = FakeFiles::default();
        let (events, stages) = stage_recorder();
        assert_eq!(fake.ensure(&paths, &resolved, VerifyMode::Size, &events, &cancel).unwrap_err().code, ErrorCode::Cancelled);
        assert!(fake.checks.borrow().is_empty());
        assert_eq!(*stages.lock().unwrap(), [Stage::Verifying]);

        // Una librería sin URL que falta corta antes de preguntar por el resto.
        resolved.libraries = vec![library(&paths, "generada:por:instalador", "generada/por/instalador/por-instalador.jar", &[])];
        let fake = FakeFiles::default();
        assert_eq!(fake.ensure(&paths, &resolved, VerifyMode::Size, &Events::none(), &CancelFlag::new()).unwrap_err().code, ErrorCode::LibraryMissing);
        assert!(fake.checks.borrow().is_empty());
    }

    /// `settings.downloads.schedule`: fuera de la franja no se baja nada; con todo en disco no molesta.
    #[test]
    fn scheduled_downloads_wait_for_their_window() {
        let temp = TempDir::new("prepare-horario");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.21", "1.21");
        resolved.client_download = Some(client(3));
        resolved.libraries = vec![library(&paths, "a:b:1", "a/b/1/b-1.jar", &["https://libraries.minecraft.net/a/b/1/b-1.jar"])];
        put(&paths.version_jar("1.21"), b"jar");
        let night = Some(DownloadWindow { from: 2 * 60, to: 8 * 60 });

        let outside = FakeFiles { schedule: night, minute: 15 * 60, ..FakeFiles::default() };
        let (events, stages) = stage_recorder();
        let err = outside.ensure(&paths, &resolved, VerifyMode::Size, &events, &CancelFlag::new()).unwrap_err();
        assert_eq!(err.code, ErrorCode::Offline);
        assert!(err.message.contains("de 02:00 a 08:00") && err.message.contains("Bajar ahora"), "{}", err.message);
        assert_eq!(err.detail.as_deref(), Some("a:b:1"));
        assert!(outside.batches.borrow().is_empty(), "fuera de la franja no se baja nada");
        assert_eq!(*stages.lock().unwrap(), [Stage::Verifying], "ni se anuncia la descarga");

        let inside = FakeFiles { schedule: night, minute: 3 * 60, ..FakeFiles::default() };
        inside.ensure(&paths, &resolved, VerifyMode::Size, &Events::none(), &CancelFlag::new()).unwrap();
        assert_eq!(inside.batches.borrow().len(), 1);

        // Ya no falta nada: la franja no impide jugar.
        let complete = FakeFiles { schedule: night, minute: 15 * 60, ..FakeFiles::default() };
        complete.ensure(&paths, &resolved, VerifyMode::Size, &Events::none(), &CancelFlag::new()).unwrap();
        assert!(complete.batches.borrow().is_empty());
    }

    #[test]
    fn natives_are_extracted_once_per_signature() {
        let temp = TempDir::new("prepare-natives");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.12.2", "1.12.2");
        let lwjgl = natives_library(&paths, "org/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-linux.jar", &["META-INF/"]);
        let absent = natives_library(&paths, "net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5-natives-linux.jar", &["META-INF/"]);
        let big = vec![7u8; 200_000];
        put_zip(
            &lwjgl.path,
            &[
                ("META-INF/", b"", CompressionMethod::Stored),
                ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0", CompressionMethod::Deflated),
                ("liblwjgl64.so", &big, CompressionMethod::Deflated),
                ("sub/", b"", CompressionMethod::Stored),
                ("sub/libopenal64.so", b"openal", CompressionMethod::Stored),
                ("../fuera.so", b"zip-slip", CompressionMethod::Stored),
                ("sub/../../../fuera2.so", b"zip-slip", CompressionMethod::Stored),
                ("/abs.so", b"zip-slip", CompressionMethod::Stored),
            ],
        );
        resolved.libraries = vec![library(&paths, "a:b:1", "a/b/1/b-1.jar", &[]), lwjgl.clone(), absent.clone()];
        // El jar de prueba trae de verdad las rutas tramposas, tal cual.
        let archive = ZipArchive::new(File::open(&lwjgl.path).unwrap()).unwrap();
        assert!(["../fuera.so", "sub/../../../fuera2.so", "/abs.so"].iter().all(|name| archive.file_names().any(|stored| stored == *name)));

        let dir = extract_natives(&paths, &resolved).unwrap();
        assert_eq!(dir, paths.natives("1.12.2"));
        // Lo extraído, el marcador y las cuatro subcarpetas; nada de META-INF ni temporales.
        assert_eq!(file_names(&dir), [".extracted", "java", "jna", "liblwjgl64.so", "lwjgl", "netty", "sub"]);
        assert_eq!(fs::read(dir.join("liblwjgl64.so")).unwrap(), big);
        assert_eq!(file_names(&dir.join("sub")), ["libopenal64.so"]);
        assert_eq!(fs::read(dir.join("sub").join("libopenal64.so")).unwrap(), b"openal");
        assert!(!temp.path().join("natives").join("fuera.so").exists());
        assert!(!temp.path().join("fuera2.so").exists());
        assert_eq!(fs::read_to_string(dir.join(".extracted")).unwrap(), format!("{}|{}", lwjgl.rel, absent.rel));

        // Misma firma: no se vuelve a extraer.
        fs::remove_file(dir.join("liblwjgl64.so")).unwrap();
        extract_natives(&paths, &resolved).unwrap();
        assert!(!dir.join("liblwjgl64.so").exists());

        // Otra firma: se extrae de nuevo y se pisa lo que había.
        put(&dir.join("sub").join("libopenal64.so"), b"viejo");
        resolved.libraries.pop();
        extract_natives(&paths, &resolved).unwrap();
        assert_eq!(fs::read(dir.join("liblwjgl64.so")).unwrap(), big);
        assert_eq!(fs::read(dir.join("sub").join("libopenal64.so")).unwrap(), b"openal");
        assert_eq!(fs::read_to_string(dir.join(".extracted")).unwrap(), lwjgl.rel);
    }

    /// 1.12.2 con la entrada repetida de text2speech: lo que Electron da por completo arranca sin red, y el
    /// marcador compartido queda con la firma de Electron.
    #[test]
    fn optional_natives_never_block_the_launch() {
        let temp = TempDir::new("prepare-opcional");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.12.2", "1.12.2");
        put(&paths.version_jar("1.12.2"), b"jar");
        let lwjgl = natives_library(&paths, "org/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-linux.jar", &["META-INF/"]);
        put_zip(&lwjgl.path, &[("liblwjgl64.so", b"lwjgl", CompressionMethod::Stored)]);
        let rescued = LibraryFile {
            name: "com.mojang:text2speech:1.10.3:natives-linux".into(),
            urls: vec!["https://libraries.minecraft.net/t2s-linux.jar".into()],
            optional: true,
            ..natives_library(&paths, "com/mojang/text2speech/1.10.3/text2speech-1.10.3-natives-linux.jar", &["META-INF/"])
        };
        resolved.libraries = vec![LibraryFile { urls: vec!["https://libraries.minecraft.net/lwjgl-linux.jar".into()], ..lwjgl.clone() }, rescued.clone()];

        assert_eq!(version_items(&paths, &resolved).unwrap().iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), [lwjgl.name.as_str()], "el rescatado no es obligatorio");
        assert_eq!(optional_items(&resolved), [rescued.to_download()]);

        // Sin conexión: la tanda obligatoria no tiene nada que bajar, la opcional falla y solo queda un aviso.
        let offline = FakeFiles { failure: Some(Error::new(ErrorCode::Offline, "El modo sin conexión está activado")), ..FakeFiles::default() };
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&warnings);
        let events = Events::new(move |event| {
            if let Event::Warning(text) = event {
                sink.lock().unwrap().push(text);
            }
        });
        offline.ensure(&paths, &resolved, VerifyMode::Size, &events, &CancelFlag::new()).unwrap();
        assert_eq!(offline.batches.borrow().iter().map(|(names, _)| names.clone()).collect::<Vec<_>>(), [vec![rescued.name.clone()]]);
        let warnings = warnings.lock().unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("El modo sin conexión está activado") && warnings[0].contains("El juego se abre igual"), "{}", warnings[0]);

        // Una cancelación sí corta, también en la tanda opcional.
        let cancelled = FakeFiles { failure: Some(Error::new(ErrorCode::Cancelled, "Operación cancelada.")), ..FakeFiles::default() };
        assert_eq!(cancelled.ensure(&paths, &resolved, VerifyMode::Size, &Events::none(), &CancelFlag::new()).unwrap_err().code, ErrorCode::Cancelled);

        // Nativos: `.extracted` lleva solo lo que Electron lista; el jar rescatado que falta no escribe su marcador.
        let dir = extract_natives(&paths, &resolved).unwrap();
        assert_eq!(fs::read_to_string(dir.join(".extracted")).unwrap(), lwjgl.rel, "la misma firma que escribe Electron");
        assert!(!dir.join(".extracted-rendimiento").exists(), "falta el jar: se reintenta la próxima vez");

        // Con conexión se baja, se extrae y queda anotado en el marcador propio.
        put_zip(&rescued.path, &[("libtext2speech.so", b"voz", CompressionMethod::Stored), ("META-INF/MANIFEST.MF", b"no", CompressionMethod::Stored)]);
        extract_natives(&paths, &resolved).unwrap();
        assert_eq!(fs::read(dir.join("libtext2speech.so")).unwrap(), b"voz");
        assert_eq!(fs::read_to_string(dir.join(".extracted-rendimiento")).unwrap(), rescued.rel);
        assert_eq!(fs::read_to_string(dir.join(".extracted")).unwrap(), lwjgl.rel);

        // Alternando con Electron (que reescribe `.extracted` con su firma, la misma) nada se vuelve a extraer.
        fs::remove_file(dir.join("liblwjgl64.so")).unwrap();
        fs::remove_file(dir.join("libtext2speech.so")).unwrap();
        fs::write(dir.join(".extracted"), &lwjgl.rel).unwrap();
        extract_natives(&paths, &resolved).unwrap();
        assert!(!dir.join("liblwjgl64.so").exists() && !dir.join("libtext2speech.so").exists());

        // Un jar opcional dañado tampoco corta: queda para el próximo intento.
        fs::remove_file(dir.join(".extracted-rendimiento")).unwrap();
        put(&rescued.path, b"esto no es un zip");
        extract_natives(&paths, &resolved).unwrap();
        assert!(!dir.join(".extracted-rendimiento").exists());
    }

    #[test]
    fn natives_exclude_prefixes_come_from_the_library() {
        let temp = TempDir::new("prepare-natives-exclude");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.8.9", "1.8.9");
        let jar = natives_library(&paths, "x/natives.jar", &["doc/", "lib"]);
        put_zip(
            &jar.path,
            &[("doc/leer.txt", b"no", CompressionMethod::Stored), ("libfuera.so", b"no", CompressionMethod::Stored), ("META-INF/MANIFEST.MF", b"si", CompressionMethod::Stored), ("openal.so", b"si", CompressionMethod::Stored)],
        );
        resolved.libraries = vec![jar];
        let dir = extract_natives(&paths, &resolved).unwrap();
        assert_eq!(file_names(&dir), [".extracted", "META-INF", "java", "jna", "lwjgl", "netty", "openal.so"]);
    }

    #[test]
    fn modern_versions_get_folders_but_no_marker() {
        let temp = TempDir::new("prepare-natives-modern");
        let paths = Paths::new(temp.path());
        let mut resolved = version("fabric-loader-0.16-1.21", "1.21");
        resolved.libraries = vec![library(&paths, "org.lwjgl:lwjgl:3.3.3:natives-linux", "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar", &[])];

        let dir = extract_natives(&paths, &resolved).unwrap();
        assert_eq!(dir, paths.natives("fabric-loader-0.16-1.21"));
        assert_eq!(file_names(&dir), ["java", "jna", "lwjgl", "netty"]);

        // Un marcador viejo de cuando la versión tenía nativos se reemplaza por la firma vacía.
        put(&dir.join(".extracted"), b"x/natives.jar");
        extract_natives(&paths, &resolved).unwrap();
        assert_eq!(fs::read_to_string(dir.join(".extracted")).unwrap(), "");
    }

    #[test]
    fn damaged_natives_jar_is_an_error() {
        let temp = TempDir::new("prepare-natives-bad");
        let paths = Paths::new(temp.path());
        let mut resolved = version("1.12.2", "1.12.2");
        let jar = natives_library(&paths, "x/natives.jar", &["META-INF/"]);
        put(&jar.path, b"esto no es un zip");
        resolved.libraries = vec![jar.clone()];

        let err = extract_natives(&paths, &resolved).unwrap_err();
        assert_eq!(err.code, ErrorCode::Verify);
        assert_eq!(err.detail.as_deref(), Some(jar.path.to_str().unwrap()));
        // Sin marcador: la próxima vez se intenta de nuevo.
        assert!(!paths.natives("1.12.2").join(".extracted").exists());

        // Un zip bien formado con una entrada que no pasa su CRC: también es un jar dañado, y no deja temporales.
        put_zip(&jar.path, &[("libuno.so", b"uno", CompressionMethod::Stored), ("libdos.so", b"contenido-original", CompressionMethod::Stored)]);
        let mut bytes = fs::read(&jar.path).unwrap();
        let at = bytes.windows(18).position(|window| window == b"contenido-original").unwrap();
        bytes[at] ^= 0xff;
        fs::write(&jar.path, bytes).unwrap();
        assert_eq!(extract_natives(&paths, &resolved).unwrap_err().code, ErrorCode::Verify);
        assert_eq!(file_names(&paths.natives("1.12.2")), ["libuno.so"]);

        resolved.id = "../fuera".into();
        assert_eq!(extract_natives(&paths, &resolved).unwrap_err().code, ErrorCode::InvalidData);
        assert!(!temp.path().join("fuera").exists());
    }

    #[test]
    fn game_dir_gets_resources_only_for_map_to_resources() {
        let temp = TempDir::new("prepare-gamedir");
        let paths = Paths::new(temp.path());
        let game_dir = temp.path().join("instances").join("vieja");
        let mut resolved = version("1.5.2", "1.5.2");

        // Sin índice: solo se crea la carpeta.
        prepare_game_dir(&paths, &resolved, &game_dir).unwrap();
        assert!(file_names(&game_dir).is_empty());

        // Índice moderno o ausente: tampoco se copia nada.
        resolved.asset_index = Some(index_ref("pre-1.6"));
        prepare_game_dir(&paths, &resolved, &game_dir).unwrap();
        put_index(&paths, "pre-1.6", &format!(r#"{{"objects":{{"a.ogg":{{"hash":"{HASH_A}","size":1}}}}}}"#));
        put(&paths.asset_object(HASH_A), b"sonido");
        prepare_game_dir(&paths, &resolved, &game_dir).unwrap();
        assert!(file_names(&game_dir).is_empty());

        put_index(
            &paths,
            "pre-1.6",
            &format!(
                r#"{{"map_to_resources":true,"objects":{{"newsound/a.ogg":{{"hash":"{HASH_A}","size":6}},"ausente.ogg":{{"hash":"{HASH_B}","size":1}},"../fuera.ogg":{{"hash":"{HASH_A}","size":6}},"ya/esta.ogg":{{"hash":"{HASH_A}","size":6}}}}}}"#
            ),
        );
        put(&game_dir.join("resources").join("ya").join("esta.ogg"), b"mio");
        prepare_game_dir(&paths, &resolved, &game_dir).unwrap();

        let resources = game_dir.join("resources");
        assert_eq!(fs::read(resources.join("newsound").join("a.ogg")).unwrap(), b"sonido");
        assert_eq!(fs::read(resources.join("ya").join("esta.ogg")).unwrap(), b"mio");
        assert_eq!(file_names(&resources), ["newsound", "ya"]);
        assert_eq!(file_names(&game_dir), ["resources"]);

        // Un índice ilegible no impide lanzar.
        put_index(&paths, "pre-1.6", "{ roto");
        prepare_game_dir(&paths, &resolved, &game_dir).unwrap();
    }

    #[test]
    fn safe_join_never_leaves_the_base() {
        let base = Path::new("/datos/natives/1.12.2");
        assert_eq!(safe_join(base, "liblwjgl.so"), Some(base.join("liblwjgl.so")));
        assert_eq!(safe_join(base, "a//b/./c.so"), Some(base.join("a").join("b").join("c.so")));
        assert_eq!(safe_join(base, "a/../b.so"), Some(base.join("b.so")));
        for outside in ["", ".", "a/..", "..", "../x", "a/../../x", "/etc/passwd", "a/\0b"] {
            assert_eq!(safe_join(base, outside), None, "{outside:?}");
        }
    }

    #[test]
    fn truthy_matches_javascript() {
        let index: Value = serde_json::from_str(r#"{"si":true,"no":false,"cero":0,"uno":1,"vacio":"","texto":"false","nulo":null,"objeto":{}}"#).unwrap();
        let truthy_keys: Vec<&str> = ["si", "no", "cero", "uno", "vacio", "texto", "nulo", "objeto", "falta"].into_iter().filter(|key| truthy(index.get(key))).collect();
        assert_eq!(truthy_keys, ["si", "uno", "texto", "objeto"]);
    }
}
