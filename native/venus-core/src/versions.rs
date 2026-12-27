//! Versiones de Minecraft ya instaladas: cadena `inheritsFrom`, fusión, librerías → archivos, rutas de assets y
//! verificación rápida. Todo sale del disco: este módulo no usa la red ni escribe nada.
//! Fuente: src/main/core/minecraft.js (libKey: 100-104; childReplacesLegacyArgs: 108-114; mergeChain: 117-170;
//! resolveVersionLocal: 186-205; libraryFiles: 215-262; allLibraryFiles: 264-276; loggingFile: 345-349;
//! assetsGameDir: 338-343; quickVerify: 394-410), `parseMaven`/`mavenPath` de src/main/core/util.js:130-146 y
//! docs/contrato/minecraft-archivos.md §3-9, loaders.md, lanzamiento.md §2.
//!
//! Los JSON de versión nunca se reescriben (Electron compara su sha1 y el hash de la cadena).
//!
//! Los JSON se leen con las reglas de JavaScript: un campo "vale" cuando es truthy (`if (v.campo)`), y solo se
//! usan los textos que son cadenas no vacías. Lo que en Electron termina en un `TypeError` o en una ruta con
//! `undefined` acá es `Err(InvalidData)`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::java;
use crate::jsonio;
use crate::model::{AssetIndexRef, ClientDownload, Error, ErrorCode, Features, Host, JavaRequirement, LibraryFile, LoggingConfig, ResolvedVersion, Result};
use crate::paths::{self, Paths};
use crate::rules;

/// Máximo de JSON en una cadena de herencia (minecraft.js:192: falla cuando ya hay más de 8 y queda otro por leer).
pub const MAX_CHAIN: usize = 9;

/// Espejos maven que se prueban, en orden, para las librerías sin `downloads` (minecraft.js:17-23).
pub const MAVEN_MIRRORS: [&str; 5] =
    ["https://libraries.minecraft.net/", "https://maven.minecraftforge.net/", "https://maven.neoforged.net/releases/", "https://maven.fabricmc.net/", "https://repo1.maven.org/maven2/"];

/// Maven viejo de Forge (sin TLS) que figura en los JSON anteriores a 1.13 y su reemplazo (minecraft.js:234).
const OLD_FORGE_MAVEN: &str = "http://files.minecraftforge.net/maven/";
const NEW_FORGE_MAVEN: &str = "https://maven.minecraftforge.net/";

/// Prefijo que no se extrae de un jar de nativos cuando la librería no trae `extract.exclude` (minecraft.js:258).
const DEFAULT_NATIVES_EXCLUDE: &str = "META-INF/";

/// Cadena de JSON de versión leída del disco.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionChain {
    /// Documentos de hijo a raíz.
    pub documents: Vec<Value>,
    /// sha1 (hex) de concatenar `"<id>\n<texto crudo>\n"` de cada eslabón, de hijo a raíz, donde `<id>` es el id
    /// con el que se buscó el archivo (minecraft.js:188-204). Es el mismo valor que `hash` de prepared.json.
    pub hash: String,
}

// ---------------------------------------------------------------------------------------------------------------
// Lectura de JSON con las reglas de JavaScript
// ---------------------------------------------------------------------------------------------------------------

/// `Boolean(valor)` de JavaScript.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Campo presente y truthy.
fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|v| truthy(v))
}

/// Campo de texto no vacío.
fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn sha1_of(value: &Value) -> Option<String> {
    text(value, "sha1").map(str::to_string)
}

fn size_of(value: &Value) -> Option<u64> {
    value.get("size").and_then(Value::as_u64)
}

fn invalid(message: impl Into<String>, detail: &str) -> Error {
    Error::new(ErrorCode::InvalidData, message).with_detail(detail)
}

// ---------------------------------------------------------------------------------------------------------------
// Coordenadas maven
// ---------------------------------------------------------------------------------------------------------------

/// Partes de `grupo:artefacto:versión[:clasificador][@ext]` (`parseMaven`, util.js:130-140).
struct Coordinate<'a> {
    group: &'a str,
    artifact: Option<&'a str>,
    version: Option<&'a str>,
    /// Vacío si no tiene.
    classifier: &'a str,
    ext: &'a str,
}

fn parse_maven(name: &str) -> Coordinate<'_> {
    let (coords, ext) = name.split_once('@').unwrap_or((name, "jar"));
    let mut parts = coords.split(':');
    let group = parts.next().unwrap_or_default();
    Coordinate { group, artifact: parts.next(), version: parts.next(), classifier: parts.next().unwrap_or_default(), ext }
}

/// Ruta relativa de una coordenada maven `grupo:artefacto:versión[:clasificador][@ext]` (ext por defecto `jar`):
/// `grupo/con/barras/artefacto/versión/artefacto-versión[-clasificador].ext`.
/// `Err(InvalidData)` si faltan grupo, artefacto o versión.
pub fn maven_path(name: &str) -> Result<String> {
    let coordinate = parse_maven(name);
    match (coordinate.artifact, coordinate.version) {
        (Some(artifact), Some(version)) if !coordinate.group.is_empty() && !artifact.is_empty() && !version.is_empty() => {
            let group = coordinate.group.replace('.', "/");
            let suffix = if coordinate.classifier.is_empty() { String::new() } else { format!("-{}", coordinate.classifier) };
            Ok(format!("{group}/{artifact}/{version}/{artifact}-{version}{suffix}.{}", coordinate.ext))
        }
        _ => Err(invalid(format!("La librería «{name}» no es una coordenada maven completa"), name)),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Cadena de herencia
// ---------------------------------------------------------------------------------------------------------------

fn version_missing(id: &str) -> Error {
    Error::new(ErrorCode::VersionMissing, format!("La versión {id} no existe o no está instalada")).with_detail(id)
}

/// Lee la cadena `inheritsFrom` empezando por `id`, solo desde `versions/<id>/<id>.json`.
/// - Cada id se valida con `paths::valid_version_id`; uno inválido o un archivo ausente → `Err(VersionMissing)`
///   con el id en `detail`.
/// - Más de [`MAX_CHAIN`] documentos → `Err(InheritanceTooDeep)`.
/// - El texto se lee crudo (`jsonio::read_text`) para el hash y se interpreta aparte; JSON roto → `Err(CorruptFile)`.
pub fn read_chain(paths: &Paths, id: &str) -> Result<VersionChain> {
    let mut documents = Vec::new();
    let mut hasher = Sha1::new();
    let mut current = id.to_string();
    loop {
        if !paths::valid_version_id(&current) {
            return Err(version_missing(&current));
        }
        let file = paths.version_json(&current);
        let raw = jsonio::read_text(&file)?.ok_or_else(|| version_missing(&current))?;
        let document: Value = jsonio::parse_text(&raw)
            .map_err(|e| Error::new(ErrorCode::CorruptFile, format!("{} no se puede leer como JSON: {e}", file.display())).with_detail(file.to_string_lossy()))?;
        hasher.update(current.as_bytes());
        hasher.update(b"\n");
        hasher.update(raw.as_bytes());
        hasher.update(b"\n");
        let parent = field(&document, "inheritsFrom").cloned();
        documents.push(document);
        let Some(parent) = parent else {
            break;
        };
        if documents.len() >= MAX_CHAIN {
            return Err(Error::new(ErrorCode::InheritanceTooDeep, "La cadena de herencia de versiones es demasiado larga").with_detail(id));
        }
        match parent {
            Value::String(next) => current = next,
            // Un `inheritsFrom` que no es texto nunca es un id válido (minecraft.js:192).
            other => return Err(version_missing(&other.to_string())),
        }
    }
    Ok(VersionChain { documents, hash: format!("{:x}", hasher.finalize()) })
}

// ---------------------------------------------------------------------------------------------------------------
// Fusión
// ---------------------------------------------------------------------------------------------------------------

/// `id` de un documento que nombra carpetas (`versions/<id>/`, `natives/<id>/`): tiene que ser un id de versión
/// válido para que no pueda salirse de ellas.
fn folder_id(document: &Value) -> Result<&str> {
    match document.get("id").and_then(Value::as_str) {
        Some(id) if paths::valid_version_id(id) => Ok(id),
        Some(id) => Err(invalid(format!("El JSON de versión trae un id inválido: «{id}»"), id)),
        None => Err(invalid("El JSON de versión no trae `id`", "id")),
    }
}

/// `childReplacesLegacyArgs` (minecraft.js:108-114): un hijo que trae la lista nueva de argumentos completa, con el
/// nombre del jugador, reemplaza a los `minecraftArguments` heredados.
fn child_replaces_legacy_args(documents: &[Value]) -> bool {
    let children = &documents[..documents.len().saturating_sub(1)];
    if children.iter().any(|doc| field(doc, "minecraftArguments").is_some()) {
        return false;
    }
    children.iter().any(|doc| {
        let game = doc.get("arguments").and_then(|arguments| arguments.get("game")).and_then(Value::as_array);
        game.is_some_and(|list| list.iter().any(|arg| arg.as_str().is_some_and(|s| s.contains("${auth_player_name}"))))
    })
}

/// `Object.keys(valor).length > 0`: la condición con la que un `logging` pisa al heredado (minecraft.js:150).
fn has_keys(value: &Value) -> bool {
    match value {
        Value::Object(map) => !map.is_empty(),
        Value::Array(list) => !list.is_empty(),
        Value::String(s) => !s.is_empty(),
        _ => false,
    }
}

/// `assetIndex` de la fusión. El id nombra `assets/indexes/<id>.json`: tiene que ser un solo segmento de ruta.
fn asset_index_ref(value: &Value) -> Result<AssetIndexRef> {
    let id = text(value, "id").filter(|id| paths::valid_segment(id)).ok_or_else(|| invalid("El índice de assets de la versión no trae un `id` válido", "assetIndex.id"))?;
    Ok(AssetIndexRef { id: id.to_string(), url: text(value, "url").unwrap_or_default().to_string(), sha1: sha1_of(value), size: size_of(value) })
}

/// `javaVersion` con los valores por defecto de instances.js:452 y java.js:364: componente `jre-legacy`; versión
/// mayor `Number(majorVersion)`, si no la de la tabla de componentes, si no 8.
fn java_requirement(java_version: Option<&Value>) -> JavaRequirement {
    let component = java_version.and_then(|java| text(java, "component")).unwrap_or("jre-legacy");
    let declared = java_version.and_then(|java| java.get("majorVersion")).and_then(|major| match major {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    });
    let major = declared.filter(|major| *major > 0).or_else(|| java::component_major(component)).unwrap_or(8);
    JavaRequirement { component: component.to_string(), major }
}

/// `loggingFile` (minecraft.js:345-349) más `logging.client.argument`. `None` si no hay archivo, si su id no es un
/// nombre de archivo simple o si falta el argumento (sin él la configuración no se puede pasar a la JVM).
fn logging_config(paths: &Paths, logging: Option<&Value>) -> Option<LoggingConfig> {
    let client = logging?.get("client")?;
    let file = field(client, "file")?;
    let id = text(file, "id").filter(|id| paths::valid_segment(id))?;
    let argument = text(client, "argument")?;
    Some(LoggingConfig {
        argument: argument.to_string(),
        id: id.to_string(),
        url: text(file, "url").unwrap_or_default().to_string(),
        sha1: sha1_of(file),
        size: size_of(file),
        path: paths.log_config(id),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Librerías
// ---------------------------------------------------------------------------------------------------------------

/// `grupo:artefacto:clasificador` de una librería; la versión no entra (minecraft.js:100-104).
type LibraryId<'a> = (&'a str, Option<&'a str>, &'a str);

fn with_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_string()
    } else {
        format!("{url}/")
    }
}

/// Ruta absoluta de una librería a partir de su ruta relativa a `libraries/`, que viene del JSON de versión: no
/// puede subir de carpeta ni nombrar otra unidad de disco, y el resultado tiene que quedar dentro de `libraries/`
/// (en Windows una ruta que empieza con `\` no escapa porque `Paths::library` también separa por esa barra).
fn library_path(paths: &Paths, name: &str, rel: &str) -> Result<PathBuf> {
    let outside = || invalid(format!("La librería «{name}» apunta fuera de la carpeta de librerías"), name);
    if rel.split(['/', '\\']).any(|segment| segment == ".." || segment.contains(':')) {
        return Err(outside());
    }
    let path = paths.library(rel);
    if path.starts_with(paths.libraries()) {
        Ok(path)
    } else {
        Err(outside())
    }
}

/// Archivo principal de una librería (`libraryFiles`, minecraft.js:219-236): `None` si solo trae nativos.
fn artifact_file(paths: &Paths, lib: &Value, name: &str) -> Result<Option<LibraryFile>> {
    let (rel, urls, source) = if let Some(artifact) = lib.get("downloads").and_then(|downloads| field(downloads, "artifact")) {
        let rel = match text(artifact, "path") {
            Some(path) => path.to_string(),
            None => maven_path(name)?,
        };
        (rel, text(artifact, "url").map(|url| vec![url.to_string()]).unwrap_or_default(), artifact)
    } else if field(lib, "natives").is_none() {
        let rel = maven_path(name)?;
        let own = text(lib, "url").map(with_slash);
        let mut urls: Vec<String> = Vec::with_capacity(MAVEN_MIRRORS.len() + 1);
        for base in own.iter().map(String::as_str).chain(MAVEN_MIRRORS) {
            let url = match base.strip_prefix(OLD_FORGE_MAVEN) {
                Some(rest) => format!("{NEW_FORGE_MAVEN}{rest}{rel}"),
                None => format!("{base}{rel}"),
            };
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        (rel, urls, lib)
    } else {
        return Ok(None);
    };
    let path = library_path(paths, name, &rel)?;
    Ok(Some(LibraryFile { name: name.to_string(), path, rel, urls, sha1: sha1_of(source), size: size_of(source), classpath: true, natives: false, exclude: Vec::new(), optional: false }))
}

/// Jar de nativos de formato antiguo para este sistema (`libraryFiles`, minecraft.js:237-260): `None` si la
/// librería no trae `natives[host.os_name]`.
fn natives_file(paths: &Paths, lib: &Value, name: &str, host: &Host) -> Result<Option<LibraryFile>> {
    let Some(template) = lib.get("natives").and_then(|natives| text(natives, &host.os_name)) else {
        return Ok(None);
    };
    let classifier = template.replacen("${arch}", host.arch_bits(), 1);
    let native_name = format!("{name}:{classifier}");
    let info = lib.get("downloads").and_then(|downloads| downloads.get("classifiers")).and_then(|classifiers| field(classifiers, &classifier));
    let (rel, urls) = match info {
        Some(info) => {
            let rel = match text(info, "path") {
                Some(path) => path.to_string(),
                None => maven_path(&native_name)?,
            };
            (rel, text(info, "url").map(|url| vec![url.to_string()]).unwrap_or_default())
        }
        None => {
            let rel = maven_path(&native_name)?;
            let url = format!("{}{rel}", with_slash(text(lib, "url").unwrap_or(MAVEN_MIRRORS[0])));
            (rel, vec![url])
        }
    };
    let path = library_path(paths, name, &rel)?;
    let exclude = match lib.get("extract").and_then(|extract| extract.get("exclude")) {
        Some(Value::Array(prefixes)) => prefixes.iter().filter_map(|prefix| prefix.as_str().map(str::to_string)).collect(),
        _ => vec![DEFAULT_NATIVES_EXCLUDE.to_string()],
    };
    Ok(Some(LibraryFile {
        name: native_name,
        path,
        rel,
        urls,
        sha1: info.and_then(sha1_of),
        size: info.and_then(size_of),
        classpath: false,
        natives: true,
        exclude,
        optional: false,
    }))
}

/// `hasArm64MacNatives` (platform.js:44-50) para una librería: la coordenada termina en `:natives-macos-arm64`,
/// `natives.osx` apunta a ese clasificador o `downloads.classifiers` lo trae.
fn brings_arm64_mac_natives(lib: &Value, name: &str) -> bool {
    const CLASSIFIER: &str = "natives-macos-arm64";
    name.strip_suffix(CLASSIFIER).is_some_and(|rest| rest.ends_with(':'))
        || lib.get("natives").and_then(|natives| natives.get("osx")).and_then(Value::as_str) == Some(CLASSIFIER)
        || lib.get("downloads").and_then(|downloads| downloads.get("classifiers")).and_then(|classifiers| field(classifiers, CLASSIFIER)).is_some()
}

/// Lo que sale de recorrer las librerías de la cadena.
struct MergedLibraries {
    files: Vec<LibraryFile>,
    has_arm64_mac_natives: bool,
}

/// Librerías de toda la cadena, filtradas, sin duplicados y traducidas a archivos (minecraft.js:155-166 y 264-276).
fn merge_libraries(paths: &Paths, documents: &[Value], host: &Host) -> Result<MergedLibraries> {
    let no_features = Features::new();
    // Claves de `libKey`: el identificador y si la entrada es "solo nativos".
    let mut seen_keys: HashSet<(LibraryId<'_>, bool)> = HashSet::new();
    // Identificadores que ya aportaron un jar de nativos para este sistema.
    let mut with_natives: HashSet<LibraryId<'_>> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut files = Vec::new();
    let mut has_arm64_mac_natives = false;
    for document in documents {
        let Some(libraries) = document.get("libraries").and_then(Value::as_array) else {
            continue;
        };
        for lib in libraries {
            let Some(name) = field(lib, "name") else {
                continue;
            };
            if !rules::rules_allow(&rules::parse_rules(lib.get("rules")), &no_features, host) {
                continue;
            }
            if lib.get("clientreq") == Some(&Value::Bool(false)) {
                continue;
            }
            let name = name.as_str().ok_or_else(|| invalid("Una librería de la versión trae un `name` que no es texto", &name.to_string()))?;
            let coordinate = parse_maven(name);
            let id: LibraryId<'_> = (coordinate.group, coordinate.artifact, coordinate.classifier);
            let has_natives = field(lib, "natives").is_some();
            let has_artifact = lib.get("downloads").and_then(|downloads| field(downloads, "artifact")).is_some();
            let mut kept = Vec::with_capacity(2);
            if seen_keys.insert((id, has_natives && !has_artifact)) {
                // Las librerías que Electron conserva: sobre ellas pregunta `hasArm64MacNatives`.
                has_arm64_mac_natives |= brings_arm64_mac_natives(lib, name);
                kept.extend(artifact_file(paths, lib, name)?);
                kept.extend(natives_file(paths, lib, name, host)?);
            } else if has_artifact && !with_natives.contains(&id) {
                // Único punto donde no se sigue a `mergeChain`: los JSON de 1.13 a 1.18 listan cada librería de
                // LWJGL dos veces, primero sola y después con `artifact` + `natives` + `classifiers`. Electron
                // descarta la segunda entrada entera por tener la misma clave y pierde los nativos (el juego no
                // encuentra liblwjgl); acá se conserva solo su jar de nativos, marcado como opcional: Electron no
                // lo exige ni lo baja, así que su falta no puede impedir una partida que el modo Calidad sí lanza.
                // El classpath queda igual.
                kept.extend(natives_file(paths, lib, name, host)?.map(|file| LibraryFile { optional: true, ..file }));
            }
            if kept.iter().any(|file| file.natives) {
                with_natives.insert(id);
            }
            for file in kept {
                if seen_paths.insert(file.path.to_string_lossy().to_lowercase()) {
                    files.push(file);
                }
            }
        }
    }
    Ok(MergedLibraries { files, has_arm64_mac_natives })
}

/// Fusiona la cadena como `mergeChain` + `allLibraryFiles`:
/// - `id`, `version_type` del hijo (`type` del hijo o de la raíz); `root_id` de la raíz; `chain` con los `id` de los
///   documentos. Los `id` del hijo y de la raíz tienen que ser ids de versión válidos (nombran carpetas).
/// - Recorriendo de raíz a hijo, el hijo pisa: `mainClass`, `minecraftArguments`, `assetIndex`, `assets`,
///   `javaVersion`, `logging` (si no es `{}`), `downloads` (solo si trae `client`).
/// - `arguments.jvm` y `arguments.game` se concatenan, raíz primero; `arguments["default-user-jvm"]` lo pisa el hijo.
///   Se convierten con `rules::parse_arguments`.
/// - Si hay más de un documento, quedó un `minecraftArguments` y ningún hijo trae `minecraftArguments` pero algún
///   hijo trae `arguments.game` con un texto que contiene `${auth_player_name}`, `minecraft_arguments` queda `None`.
/// - Librerías: de hijo a raíz; se saltan las que no tienen `name`, las que no pasan `rules` (con features vacías y
///   `host`) y las de `clientreq === false`; sin duplicados por `grupo:artefacto:clasificador` (más `@natives` si
///   tiene `natives` y no `downloads.artifact`); la versión NO entra en la clave (gana la del hijo).
///   Diferencia con Electron: de una entrada repetida que trae `natives` y `downloads.artifact` se conserva el jar
///   de nativos si esa librería todavía no aportó ninguno para este sistema (JSON de 1.13 a 1.18), con
///   `optional = true`: se intenta bajar y extraer, pero no es un archivo obligatorio.
/// - `has_arm64_mac_natives`: alguna librería de las que Electron conserva cumple `hasArm64MacNatives`.
/// - Cada librería se traduce a archivos (`libraryFiles`):
///   - con `downloads.artifact`: `rel = artifact.path || maven_path(name)`, `urls = [artifact.url]` o vacío si la
///     URL está vacía, `sha1`, `size`, classpath;
///   - sin artifact ni `natives`: ruta maven; URLs = `lib.url` (con `/` final) y luego [`MAVEN_MIRRORS`], cada una
///     seguida de la ruta, cambiando el prefijo `http://files.minecraftforge.net/maven/` por
///     `https://maven.minecraftforge.net/` y sin repetir; `sha1 = lib.sha1`, `size = lib.size`; classpath;
///   - además, si `lib.natives[host.os_name]`: clasificador con `${arch}` → `host.arch_bits()`; datos de
///     `downloads.classifiers[clasificador]` (`path || maven_path(name:clasificador)`, `[url]` o vacío si la URL
///     está vacía, sha1, size) o, si no hay, ruta maven sobre `lib.url || MAVEN_MIRRORS[0]`;
///     `name = "<name>:<clasificador>"`, fuera del classpath, `natives = true`,
///     `exclude = lib.extract.exclude || ["META-INF/"]`.
///
///   Segundo filtro de duplicados por ruta absoluta en minúsculas (minecraft.js:269). Una ruta que sale de
///   `libraries/` (`..`) → `Err(InvalidData)`, igual que un `name` que hace falta para armar la ruta y no es una
///   coordenada maven completa.
/// - `assetIndex`: su `id` tiene que ser un nombre de archivo simple, si no `Err(InvalidData)`. `assets`: si falta,
///   el id del índice. `java`: `javaVersion` o `{jre-legacy, 8}`; si falta `majorVersion`, el de
///   `java::component_major`, y si tampoco, 8.
/// - `logging`: solo si `logging.client.file` existe con un `id` que sea un nombre de archivo simple y hay
///   `logging.client.argument`; `path = paths.log_config(file.id)`.
/// - `client_download`: `downloads.client` de la fusión.
/// - `mainClass` ausente o cadena vacía → `Err(InvalidData)`.
pub fn merge_chain(paths: &Paths, chain: &VersionChain, host: &Host) -> Result<ResolvedVersion> {
    let documents = chain.documents.as_slice();
    let (Some(top), Some(root)) = (documents.first(), documents.last()) else {
        return Err(invalid("La cadena de versiones está vacía", "chain"));
    };
    let id = folder_id(top)?;
    let root_id = folder_id(root)?;

    let mut main_class = None;
    let mut minecraft_arguments = None;
    let mut jvm_arguments = Vec::new();
    let mut game_arguments = Vec::new();
    let mut default_user_jvm = None;
    let mut asset_index = None;
    let mut assets = None;
    let mut java_version = None;
    let mut logging = None;
    let mut client = None;
    for document in documents.iter().rev() {
        if let Some(value) = text(document, "mainClass") {
            main_class = Some(value);
        }
        if let Some(value) = text(document, "minecraftArguments") {
            minecraft_arguments = Some(value);
        }
        if let Some(arguments) = field(document, "arguments") {
            game_arguments.extend(rules::parse_arguments(arguments.get("game")));
            jvm_arguments.extend(rules::parse_arguments(arguments.get("jvm")));
            if let Some(list) = arguments.get("default-user-jvm").filter(|list| list.is_array()) {
                default_user_jvm = Some(rules::parse_arguments(Some(list)));
            }
        }
        if let Some(value) = field(document, "assetIndex") {
            asset_index = Some(value);
        }
        if let Some(value) = text(document, "assets") {
            assets = Some(value);
        }
        if let Some(value) = field(document, "javaVersion") {
            java_version = Some(value);
        }
        if let Some(value) = document.get("logging").filter(|value| has_keys(value)) {
            logging = Some(value);
        }
        if let Some(value) = document.get("downloads").and_then(|downloads| field(downloads, "client")) {
            client = Some(value);
        }
    }
    if documents.len() > 1 && minecraft_arguments.is_some() && child_replaces_legacy_args(documents) {
        minecraft_arguments = None;
    }
    let main_class = main_class.ok_or_else(|| invalid(format!("El JSON de la versión {id} no trae `mainClass`"), id))?;
    let libraries = merge_libraries(paths, documents, host)?;
    let asset_index = asset_index.map(asset_index_ref).transpose()?;
    let assets = assets.map(str::to_string).or_else(|| asset_index.as_ref().map(|index| index.id.clone()));

    Ok(ResolvedVersion {
        id: id.to_string(),
        root_id: root_id.to_string(),
        chain: documents.iter().map(|document| document.get("id").and_then(Value::as_str).unwrap_or_default().to_string()).collect(),
        version_type: text(top, "type").or_else(|| text(root, "type")).map(str::to_string),
        main_class: main_class.to_string(),
        minecraft_arguments: minecraft_arguments.map(str::to_string),
        jvm_arguments,
        game_arguments,
        default_user_jvm,
        libraries: libraries.files,
        asset_index,
        assets,
        java: java_requirement(java_version),
        logging: logging_config(paths, logging),
        client_download: client.map(|client| ClientDownload { url: text(client, "url").unwrap_or_default().to_string(), sha1: sha1_of(client), size: size_of(client) }),
        hash: chain.hash.clone(),
        has_arm64_mac_natives: libraries.has_arm64_mac_natives,
    })
}

/// `read_chain` + `merge_chain`: lo que hace `resolveVersionLocal`.
pub fn resolve_local(paths: &Paths, id: &str, host: &Host) -> Result<ResolvedVersion> {
    merge_chain(paths, &read_chain(paths, id)?, host)
}

/// Jar del cliente: `versions/<root_id>/<root_id>.jar` (`clientJarPath`).
pub fn client_jar(paths: &Paths, resolved: &ResolvedVersion) -> PathBuf {
    paths.version_jar(&resolved.root_id)
}

/// Jar que va al final del classpath: `versions/<id>/<id>.jar` si existe (la copia con el nombre del loader),
/// si no el de la raíz (launch.js:144-145).
pub fn classpath_jar(paths: &Paths, resolved: &ResolvedVersion) -> PathBuf {
    let own = paths.version_jar(&resolved.id);
    if own.exists() {
        own
    } else {
        client_jar(paths, resolved)
    }
}

/// `${game_assets}` (`assetsGameDir`): `pre-1.6` → `<gameDir>/resources`; `legacy` → `assets/virtual/legacy`;
/// el resto → `assets/`. El id que se mira es el del índice o, si no hay, `assets`.
pub fn assets_game_dir(paths: &Paths, resolved: &ResolvedVersion, game_dir: &Path) -> PathBuf {
    let id = resolved.asset_index.as_ref().map(|index| index.id.as_str()).filter(|id| !id.is_empty()).or(resolved.assets.as_deref());
    match id {
        Some("pre-1.6") => game_dir.join("resources"),
        Some("legacy") => paths.assets().join("virtual").join("legacy"),
        _ => paths.assets(),
    }
}

/// `check` de `quickVerify` (minecraft.js:396-399): archivo regular con el tamaño conocido o, sin tamaño conocido
/// (ausente o 0), no vacío. Cualquier error de `stat` cuenta como ausente.
fn is_present(file: &Path, size: Option<u64>) -> bool {
    match fs::metadata(file) {
        Ok(meta) if meta.is_file() => match size.filter(|expected| *expected > 0) {
            Some(expected) => meta.len() == expected,
            None => meta.len() > 0,
        },
        _ => false,
    }
}

/// Chequeo barato de `quickVerify`: solo `stat`, sin hashes ni red. Devuelve las rutas que faltan (lista vacía =
/// todo presente). Falta un archivo si no existe, no es un archivo, su tamaño difiere del conocido o, sin tamaño
/// conocido, está vacío. Se miran: el jar de la raíz y, si `is_child()`, también `versions/<id>/<id>.jar` (ambos
/// con `client_download.size`); cada librería que no es `optional` (`size`); el índice de assets
/// (`asset_index.size`) y el archivo de logging (`size`). No mira los objetos de assets.
pub fn quick_verify(paths: &Paths, resolved: &ResolvedVersion) -> Result<Vec<PathBuf>> {
    let client_size = resolved.client_download.as_ref().and_then(|client| client.size);
    let mut expected = vec![(client_jar(paths, resolved), client_size)];
    if resolved.is_child() {
        expected.push((paths.version_jar(&resolved.id), client_size));
    }
    expected.extend(resolved.libraries.iter().filter(|library| !library.optional).map(|library| (library.path.clone(), library.size)));
    if let Some(index) = &resolved.asset_index {
        expected.push((paths.asset_index(&index.id), index.size));
    }
    if let Some(logging) = &resolved.logging {
        expected.push((logging.path.clone(), logging.size));
    }
    Ok(expected.into_iter().filter(|(file, size)| !is_present(file, *size)).map(|(file, _)| file).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Argument;
    use crate::testutil::TempDir;
    use serde_json::json;

    fn host(os: &str, arch: &str) -> Host {
        let os_version = match os {
            "windows" => "10.0.19045",
            "osx" => "24.1.0",
            _ => "6.18.2-arch2-1",
        };
        Host { os_name: os.into(), arch: arch.into(), os_version: os_version.into() }
    }

    fn linux() -> Host {
        host("linux", "x64")
    }

    /// Fusiona documentos en memoria (de hijo a raíz) sobre una raíz de datos ficticia: la fusión no toca el disco.
    fn merged(documents: Vec<Value>, host: &Host) -> Result<ResolvedVersion> {
        merge_chain(&Paths::new("/datos"), &VersionChain { documents, hash: "hash-de-prueba".into() }, host)
    }

    fn rels(resolved: &ResolvedVersion) -> Vec<&str> {
        resolved.libraries.iter().map(|library| library.rel.as_str()).collect()
    }

    fn library<'a>(resolved: &'a ResolvedVersion, name: &str) -> &'a LibraryFile {
        resolved.libraries.iter().find(|library| library.name == name).unwrap_or_else(|| panic!("falta la librería {name}"))
    }

    fn plain(values: &[&str]) -> Vec<Argument> {
        values.iter().map(|value| Argument::plain(*value)).collect()
    }

    fn only_on(os: &str) -> Value {
        json!([{"action": "allow", "os": {"name": os}}])
    }

    fn not_on_osx() -> Value {
        json!([{"action": "allow"}, {"action": "disallow", "os": {"name": "osx"}}])
    }

    /// `downloads` con un artefacto de 11 bytes en el maven de Mojang.
    fn art(path: &str) -> Value {
        json!({"artifact": {"path": path, "url": format!("https://libraries.minecraft.net/{path}"), "sha1": "a1", "size": 11}})
    }

    fn save(paths: &Paths, id: &str, raw: &str) {
        fs::create_dir_all(paths.version_dir(id)).unwrap();
        fs::write(paths.version_json(id), raw).unwrap();
    }

    fn put(file: &Path, size: usize) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, vec![b'a'; size]).unwrap();
    }

    /// Versión moderna (1.19+): todo con `downloads.artifact`, nativos como librerías normales con reglas.
    fn vanilla() -> Value {
        json!({
            "id": "1.21",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "assetIndex": {"id": "17", "url": "https://meta.example/17.json", "sha1": "b2", "size": 400, "totalSize": 9000},
            "javaVersion": {"component": "java-runtime-delta", "majorVersion": 21},
            "downloads": {"client": {"url": "https://data.example/client.jar", "sha1": "c3", "size": 50}, "server": {"url": "https://data.example/server.jar"}},
            "logging": {"client": {
                "argument": "-Dlog4j.configurationFile=${path}",
                "file": {"id": "client-1.21.2.xml", "url": "https://data.example/client-1.21.2.xml", "sha1": "d4", "size": 7},
                "type": "log4j2-xml"
            }},
            "arguments": {
                "game": ["--username", "${auth_player_name}", {"rules": [{"action": "allow", "features": {"has_custom_resolution": true}}], "value": ["--width", "${resolution_width}"]}],
                "jvm": [
                    {"rules": only_on("osx"), "value": ["-XstartOnFirstThread"]},
                    {"rules": [{"action": "allow", "os": {"arch": "x86"}}], "value": "-Xss1M"},
                    "-Djava.library.path=${natives_directory}",
                    "-cp",
                    "${classpath}"
                ],
                "default-user-jvm": [{"value": ["-Xms2G", "-XX:+UseZGC"]}]
            },
            "libraries": [
                {"name": "com.mojang:brigadier:1.3.10", "downloads": art("com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar")},
                {"name": "org.lwjgl:lwjgl:3.3.3", "downloads": art("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar")},
                {"name": "org.lwjgl:lwjgl:3.3.3:natives-linux", "downloads": art("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar"), "rules": only_on("linux")},
                {"name": "org.lwjgl:lwjgl:3.3.3:natives-macos", "downloads": art("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos.jar"), "rules": only_on("osx")},
                {"name": "org.lwjgl:lwjgl:3.3.3:natives-macos-arm64", "downloads": art("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos-arm64.jar"), "rules": only_on("osx")},
                {"name": "org.lwjgl:lwjgl:3.3.3:natives-windows", "downloads": art("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-windows.jar"), "rules": only_on("windows")},
                {"name": "org.ow2.asm:asm:9.6", "downloads": art("org/ow2/asm/asm/9.6/asm-9.6.jar")}
            ]
        })
    }

    /// Perfil de Fabric: sin `downloads`; librerías `{name, url, sha1, size}` y una `{name, url}`.
    fn fabric() -> Value {
        json!({
            "id": "fabric-loader-0.16.0-1.21",
            "inheritsFrom": "1.21",
            "type": "release",
            "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
            "arguments": {"game": [], "jvm": ["-DFabricMcEmu= net.minecraft.client.main.Main "]},
            "libraries": [
                {"name": "org.ow2.asm:asm:9.7.1", "url": "https://maven.fabricmc.net/", "md5": "m", "sha1": "e5", "sha256": "s", "sha512": "t", "size": 126},
                {"name": "net.fabricmc:fabric-loader:0.16.0", "url": "https://maven.fabricmc.net/"}
            ]
        })
    }

    /// Versión antigua (1.12): `minecraftArguments`, LWJGL 2 y jars de nativos que se extraen.
    fn legacy() -> Value {
        json!({
            "id": "1.12.2",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name} --version ${version_name}",
            "assetIndex": {"id": "legacy", "url": "https://meta.example/legacy.json", "sha1": "b2", "size": 300},
            "downloads": {"client": {"url": "https://data.example/1.12.2.jar", "sha1": "c3", "size": 60}},
            "libraries": [
                {"name": "org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209", "downloads": art("org/lwjgl/lwjgl/lwjgl/2.9.4-nightly-20150209/lwjgl-2.9.4-nightly-20150209.jar"), "rules": not_on_osx()},
                {"name": "org.lwjgl.lwjgl:lwjgl:2.9.2-nightly-20140822", "downloads": art("org/lwjgl/lwjgl/lwjgl/2.9.2-nightly-20140822/lwjgl-2.9.2-nightly-20140822.jar"), "rules": only_on("osx")},
                {
                    "name": "org.lwjgl.lwjgl:lwjgl-platform:2.9.4-nightly-20150209",
                    "natives": {"linux": "natives-linux", "osx": "natives-osx", "windows": "natives-windows"},
                    "extract": {"exclude": ["META-INF/", "docs/"]},
                    "downloads": {"classifiers": {
                        "natives-linux": {"path": "org/lwjgl/lwjgl/lwjgl-platform/2.9.4-nightly-20150209/lwjgl-platform-2.9.4-nightly-20150209-natives-linux.jar", "url": "https://libraries.minecraft.net/platform-linux.jar", "sha1": "f6", "size": 31},
                        "natives-osx": {"url": "https://libraries.minecraft.net/platform-osx.jar", "sha1": "f7", "size": 32},
                        "natives-windows": {"path": "nativos/platform-windows.jar", "url": "", "size": 33}
                    }}
                },
                {"name": "net.java.jinput:jinput-platform:2.0.5", "natives": {"linux": "natives-linux", "windows": "natives-windows-${arch}"}, "url": "https://repo.example/maven"},
                {"name": "net.java.jinput:jinput-platform:2.0.5", "downloads": art("net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5.jar")},
                {"name": "tv.twitch:twitch-platform:5.16", "natives": {"windows": "natives-windows-${arch}"}, "extract": {"exclude": []}, "rules": [{"action": "allow"}, {"action": "disallow", "os": {"name": "linux"}}]},
                {"name": "net.minecraft:launchwrapper:1.12", "downloads": art("net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar")},
                {"name": "org.ow2.asm:asm-all:5.0.3", "downloads": {"artifact": {"url": "https://libraries.minecraft.net/org/ow2/asm/asm-all/5.0.3/asm-all-5.0.3.jar", "sha1": "a1", "size": 12}}}
            ]
        })
    }

    #[test]
    fn maven_path_follows_maven_layout() {
        assert_eq!(maven_path("org.ow2.asm:asm:9.6").unwrap(), "org/ow2/asm/asm/9.6/asm-9.6.jar");
        assert_eq!(maven_path("org.lwjgl:lwjgl:3.3.3:natives-linux").unwrap(), "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar");
        assert_eq!(maven_path("de.oceanlabs.mcp:mcp_config:1.20.1@zip").unwrap(), "de/oceanlabs/mcp/mcp_config/1.20.1/mcp_config-1.20.1.zip");
        assert_eq!(maven_path("net.minecraft:client:1.20.1:slim@jar").unwrap(), "net/minecraft/client/1.20.1/client-1.20.1-slim.jar");
        assert_eq!(maven_path("sin-puntos:a:1").unwrap(), "sin-puntos/a/1/a-1.jar");
        // Una quinta parte se ignora, igual que en `parseMaven`.
        assert_eq!(maven_path("g:a:1:c:sobra").unwrap(), "g/a/1/a-1-c.jar");
        for bad in ["", "solo-grupo", "grupo:artefacto", "grupo::1", ":a:1", "grupo:a:", "@zip"] {
            let err = maven_path(bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidData, "{bad:?}");
            assert_eq!(err.detail.as_deref(), Some(bad));
        }
    }

    #[test]
    fn chain_is_read_child_to_root_and_hashed_over_raw_text() {
        let tmp = TempDir::new("versions-chain");
        let paths = Paths::new(tmp.path());
        // El texto crudo (saltos de línea de Windows, tabuladores, sin salto final) entra tal cual en el hash.
        let child = "{\"id\":\"fabric-loader-0.16.0-1.21\",\"inheritsFrom\":\"1.21\",\"mainClass\":\"Knot\"}\n";
        let root = "{\r\n  \"id\": \"1.21\",\r\n  \"mainClass\": \"Main\" ,\t\"type\":\"release\"\r\n}";
        save(&paths, "fabric-loader-0.16.0-1.21", child);
        save(&paths, "1.21", root);

        let chain = read_chain(&paths, "fabric-loader-0.16.0-1.21").unwrap();
        assert_eq!(chain.documents.len(), 2);
        assert_eq!(chain.documents[0]["id"], "fabric-loader-0.16.0-1.21");
        assert_eq!(chain.documents[1]["id"], "1.21");
        // Valores calculados aparte: sha1("<id>\n<crudo>\n" de hijo a raíz), como `resolveVersionLocal`.
        assert_eq!(chain.hash, "1aecf42072f1c257f4b641f3cf4502ccf8f25e45");
        assert_eq!(read_chain(&paths, "1.21").unwrap().hash, "9d15dcea032a7be4bf2131e40cf74ef196c80805");

        let resolved = resolve_local(&paths, "fabric-loader-0.16.0-1.21", &linux()).unwrap();
        assert_eq!(resolved.hash, chain.hash);
        assert_eq!(resolved.chain, vec!["fabric-loader-0.16.0-1.21", "1.21"]);
        // Leer no reescribe ni crea nada.
        assert_eq!(fs::read_to_string(paths.version_json("1.21")).unwrap(), root);
        assert_eq!(fs::read_dir(paths.version_dir("1.21")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn chain_reports_missing_invalid_and_corrupt_links() {
        let tmp = TempDir::new("versions-chain-errors");
        let paths = Paths::new(tmp.path());

        let missing = read_chain(&paths, "1.21").unwrap_err();
        assert_eq!(missing.code, ErrorCode::VersionMissing);
        assert_eq!(missing.detail.as_deref(), Some("1.21"));
        assert!(missing.needs_quality());
        for bad in ["", "../1.21", "a/b", " 1.21", ".."] {
            assert_eq!(read_chain(&paths, bad).unwrap_err().code, ErrorCode::VersionMissing, "{bad:?}");
        }

        save(&paths, "hijo", r#"{"id": "hijo", "inheritsFrom": "padre", "mainClass": "Main"}"#);
        let parent = read_chain(&paths, "hijo").unwrap_err();
        assert_eq!(parent.code, ErrorCode::VersionMissing);
        assert_eq!(parent.detail.as_deref(), Some("padre"), "el detalle nombra el eslabón que falta");

        save(&paths, "escapa", r#"{"id": "escapa", "inheritsFrom": "../../otro", "mainClass": "Main"}"#);
        assert_eq!(read_chain(&paths, "escapa").unwrap_err().code, ErrorCode::VersionMissing);
        // "true" sería un id válido, pero un `inheritsFrom` que no es texto nunca se busca.
        save(&paths, "true", r#"{"id": "true", "mainClass": "Main"}"#);
        save(&paths, "raro", r#"{"id": "raro", "inheritsFrom": true, "mainClass": "Main"}"#);
        assert_eq!(read_chain(&paths, "raro").unwrap_err().code, ErrorCode::VersionMissing);

        save(&paths, "roto", "{ \"id\": \"roto\", ");
        let corrupt = read_chain(&paths, "roto").unwrap_err();
        assert_eq!(corrupt.code, ErrorCode::CorruptFile);
        assert_eq!(corrupt.detail.as_deref(), Some(paths.version_json("roto").to_string_lossy().as_ref()));

        // Un `inheritsFrom` falsy termina la cadena.
        for (id, ending) in [("fin-vacio", "\"\""), ("fin-nulo", "null"), ("fin-falso", "false"), ("fin-cero", "0")] {
            save(&paths, id, &format!(r#"{{"id": "{id}", "inheritsFrom": {ending}, "mainClass": "Main"}}"#));
            assert_eq!(read_chain(&paths, id).unwrap().documents.len(), 1, "{id}");
        }
    }

    #[test]
    fn chain_allows_nine_documents_and_rejects_more() {
        let tmp = TempDir::new("versions-chain-depth");
        let paths = Paths::new(tmp.path());
        save(&paths, "n1", r#"{"id": "n1", "mainClass": "Main1"}"#);
        for level in 2..=10 {
            save(&paths, &format!("n{level}"), &format!(r#"{{"id": "n{level}", "inheritsFrom": "n{}", "mainClass": "Main{level}"}}"#, level - 1));
        }
        let nine = read_chain(&paths, "n9").unwrap();
        assert_eq!(nine.documents.len(), MAX_CHAIN);
        assert_eq!(merge_chain(&paths, &nine, &linux()).unwrap().root_id, "n1");

        let ten = read_chain(&paths, "n10").unwrap_err();
        assert_eq!(ten.code, ErrorCode::InheritanceTooDeep);

        save(&paths, "ciclo-a", r#"{"id": "ciclo-a", "inheritsFrom": "ciclo-b"}"#);
        save(&paths, "ciclo-b", r#"{"id": "ciclo-b", "inheritsFrom": "ciclo-a"}"#);
        assert_eq!(read_chain(&paths, "ciclo-a").unwrap_err().code, ErrorCode::InheritanceTooDeep);
    }

    #[test]
    fn vanilla_modern_resolves_for_each_system() {
        let resolved = merged(vec![vanilla()], &linux()).unwrap();
        assert_eq!(resolved.id, "1.21");
        assert_eq!(resolved.root_id, "1.21");
        assert_eq!(resolved.chain, vec!["1.21"]);
        assert!(!resolved.is_child());
        assert_eq!(resolved.version_type.as_deref(), Some("release"));
        assert_eq!(resolved.main_class, "net.minecraft.client.main.Main");
        assert_eq!(resolved.minecraft_arguments, None);
        assert_eq!(resolved.hash, "hash-de-prueba");
        assert_eq!(
            rels(&resolved),
            vec![
                "com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar",
                "org/ow2/asm/asm/9.6/asm-9.6.jar",
            ]
        );
        let lwjgl = library(&resolved, "org.lwjgl:lwjgl:3.3.3:natives-linux");
        assert_eq!(lwjgl.path, PathBuf::from("/datos/libraries/org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar"));
        assert_eq!(lwjgl.urls, vec!["https://libraries.minecraft.net/org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar"]);
        assert_eq!(lwjgl.sha1.as_deref(), Some("a1"));
        assert_eq!(lwjgl.size, Some(11));
        // Los nativos modernos son librerías normales: van al classpath y no se extraen.
        assert!(resolved.libraries.iter().all(|library| library.classpath && !library.natives && library.exclude.is_empty()));

        // Los argumentos conservan sus reglas; se aplanan recién al lanzar.
        let none = Features::new();
        assert_eq!(rules::flatten_args(&resolved.jvm_arguments, &none, &linux()), vec!["-Djava.library.path=${natives_directory}", "-cp", "${classpath}"]);
        assert_eq!(rules::flatten_args(&resolved.game_arguments, &none, &linux()), vec!["--username", "${auth_player_name}"]);
        assert_eq!(resolved.jvm_arguments.len(), 5);
        assert_eq!(resolved.game_arguments.len(), 3);
        assert_eq!(resolved.default_user_jvm.as_ref().map(|args| rules::flatten_args(args, &none, &linux())), Some(vec!["-Xms2G".to_string(), "-XX:+UseZGC".to_string()]));

        assert_eq!(resolved.asset_index, Some(AssetIndexRef { id: "17".into(), url: "https://meta.example/17.json".into(), sha1: Some("b2".into()), size: Some(400) }));
        assert_eq!(resolved.assets.as_deref(), Some("17"), "sin `assets` vale el id del índice");
        assert_eq!(resolved.java, JavaRequirement { component: "java-runtime-delta".into(), major: 21 });
        assert_eq!(
            resolved.logging,
            Some(LoggingConfig {
                argument: "-Dlog4j.configurationFile=${path}".into(),
                id: "client-1.21.2.xml".into(),
                url: "https://data.example/client-1.21.2.xml".into(),
                sha1: Some("d4".into()),
                size: Some(7),
                path: PathBuf::from("/datos/assets/log_configs/client-1.21.2.xml"),
            })
        );
        assert_eq!(resolved.client_download, Some(ClientDownload { url: "https://data.example/client.jar".into(), sha1: Some("c3".into()), size: Some(50) }));

        let windows = merged(vec![vanilla()], &host("windows", "x64")).unwrap();
        assert_eq!(
            rels(&windows),
            vec![
                "com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-windows.jar",
                "org/ow2/asm/asm/9.6/asm-9.6.jar",
            ]
        );
        assert_eq!(rules::flatten_args(&windows.jvm_arguments, &none, &host("windows", "ia32"))[0], "-Xss1M");

        let mac = host("osx", "arm64");
        let osx = merged(vec![vanilla()], &mac).unwrap();
        assert_eq!(
            rels(&osx),
            vec![
                "com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos-arm64.jar",
                "org/ow2/asm/asm/9.6/asm-9.6.jar",
            ]
        );
        assert_eq!(rules::flatten_args(&osx.jvm_arguments, &none, &mac)[0], "-XstartOnFirstThread");
    }

    #[test]
    fn fabric_child_goes_first_and_wins_duplicates() {
        let resolved = merged(vec![fabric(), vanilla()], &linux()).unwrap();
        assert_eq!(resolved.id, "fabric-loader-0.16.0-1.21");
        assert_eq!(resolved.root_id, "1.21");
        assert_eq!(resolved.chain, vec!["fabric-loader-0.16.0-1.21", "1.21"]);
        assert!(resolved.is_child());
        assert_eq!(resolved.main_class, "net.fabricmc.loader.impl.launch.knot.KnotClient");
        // Librerías del hijo primero; el ASM de vanilla (9.6) desaparece: la versión no entra en la clave.
        assert_eq!(
            rels(&resolved),
            vec![
                "org/ow2/asm/asm/9.7.1/asm-9.7.1.jar",
                "net/fabricmc/fabric-loader/0.16.0/fabric-loader-0.16.0.jar",
                "com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar",
                "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar",
            ]
        );
        let asm = library(&resolved, "org.ow2.asm:asm:9.7.1");
        // `lib.url` primero y después los espejos, sin repetir el de Fabric.
        assert_eq!(
            asm.urls,
            vec![
                "https://maven.fabricmc.net/org/ow2/asm/asm/9.7.1/asm-9.7.1.jar",
                "https://libraries.minecraft.net/org/ow2/asm/asm/9.7.1/asm-9.7.1.jar",
                "https://maven.minecraftforge.net/org/ow2/asm/asm/9.7.1/asm-9.7.1.jar",
                "https://maven.neoforged.net/releases/org/ow2/asm/asm/9.7.1/asm-9.7.1.jar",
                "https://repo1.maven.org/maven2/org/ow2/asm/asm/9.7.1/asm-9.7.1.jar",
            ]
        );
        assert_eq!((asm.sha1.as_deref(), asm.size), (Some("e5"), Some(126)), "sha256/sha512/md5 se ignoran");
        assert!(asm.classpath && !asm.natives);
        let loader = library(&resolved, "net.fabricmc:fabric-loader:0.16.0");
        assert_eq!((loader.sha1.as_deref(), loader.size), (None, None));
        assert_eq!(loader.urls.len(), 5);

        // Argumentos: raíz primero, hijo después; el argumento con espacios sigue siendo UNO.
        assert_eq!(
            rules::flatten_args(&resolved.jvm_arguments, &Features::new(), &linux()),
            vec!["-Djava.library.path=${natives_directory}", "-cp", "${classpath}", "-DFabricMcEmu= net.minecraft.client.main.Main "]
        );
        assert_eq!(resolved.game_arguments.len(), 3, "el `game: []` del hijo no agrega nada");
        // Lo que el hijo no trae se hereda.
        assert_eq!(resolved.java.component, "java-runtime-delta");
        assert_eq!(resolved.asset_index.as_ref().map(|index| index.id.as_str()), Some("17"));
        assert!(resolved.default_user_jvm.is_some());
        assert!(resolved.logging.is_some());
        assert_eq!(resolved.client_download.as_ref().and_then(|client| client.size), Some(50));
    }

    #[test]
    fn forge_style_libraries() {
        // Forge viejo: `{name, url}` con el maven sin TLS, `clientreq`, y `minecraftArguments` propio.
        let old_forge = json!({
            "id": "1.12.2-forge-14.23.5.2860",
            "inheritsFrom": "1.12.2",
            "mainClass": "net.minecraft.launchwrapper.Launch",
            "minecraftArguments": "--username ${auth_player_name} --tweakClass net.minecraftforge.fml.common.launcher.FMLTweaker",
            "libraries": [
                {"name": "net.minecraftforge:forge:1.12.2-14.23.5.2860", "url": "http://files.minecraftforge.net/maven/"},
                {"name": "org.ow2.asm:asm-all:5.2", "url": "http://files.minecraftforge.net/maven", "serverreq": true, "clientreq": true},
                {"name": "net.minecraft:launchwrapper:1.12", "serverreq": true},
                {"name": "org.scala-lang:scala-library:2.11.1", "url": "https://repo1.maven.org/maven2", "sha1": "a9", "size": 13},
                {"name": "com.typesafe:config:1.2.1@zip", "url": "https://otro.example/repo/"},
                {"name": "solo:servidor:1.0", "clientreq": false}
            ]
        });
        let resolved = merged(vec![old_forge, legacy()], &linux()).unwrap();
        assert_eq!(resolved.main_class, "net.minecraft.launchwrapper.Launch");
        assert_eq!(resolved.minecraft_arguments.as_deref(), Some("--username ${auth_player_name} --tweakClass net.minecraftforge.fml.common.launcher.FMLTweaker"));
        assert!(resolved.jvm_arguments.is_empty() && resolved.game_arguments.is_empty());
        let names: Vec<&str> = resolved.libraries.iter().filter(|library| library.classpath).map(|library| library.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "net.minecraftforge:forge:1.12.2-14.23.5.2860",
                "org.ow2.asm:asm-all:5.2",
                "net.minecraft:launchwrapper:1.12",
                "org.scala-lang:scala-library:2.11.1",
                "com.typesafe:config:1.2.1@zip",
                "org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209",
                "net.java.jinput:jinput-platform:2.0.5",
            ],
            "sin la librería de servidor ni las de vanilla que el hijo reemplaza"
        );
        let forge = library(&resolved, "net.minecraftforge:forge:1.12.2-14.23.5.2860");
        // El maven viejo pasa a https y por eso coincide con el segundo espejo: no se repite.
        assert_eq!(
            forge.urls,
            vec![
                "https://maven.minecraftforge.net/net/minecraftforge/forge/1.12.2-14.23.5.2860/forge-1.12.2-14.23.5.2860.jar",
                "https://libraries.minecraft.net/net/minecraftforge/forge/1.12.2-14.23.5.2860/forge-1.12.2-14.23.5.2860.jar",
                "https://maven.neoforged.net/releases/net/minecraftforge/forge/1.12.2-14.23.5.2860/forge-1.12.2-14.23.5.2860.jar",
                "https://maven.fabricmc.net/net/minecraftforge/forge/1.12.2-14.23.5.2860/forge-1.12.2-14.23.5.2860.jar",
                "https://repo1.maven.org/maven2/net/minecraftforge/forge/1.12.2-14.23.5.2860/forge-1.12.2-14.23.5.2860.jar",
            ]
        );
        assert_eq!(library(&resolved, "org.ow2.asm:asm-all:5.2").urls[0], "https://maven.minecraftforge.net/org/ow2/asm/asm-all/5.2/asm-all-5.2.jar", "se agrega la barra final");
        // El launchwrapper del hijo no trae `downloads`: gana igual, con ruta maven y solo espejos.
        let wrapper = library(&resolved, "net.minecraft:launchwrapper:1.12");
        assert_eq!(wrapper.urls.len(), 5);
        assert_eq!(wrapper.urls[0], "https://libraries.minecraft.net/net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar");
        assert_eq!((wrapper.sha1.as_deref(), wrapper.size), (None, None));
        let scala = library(&resolved, "org.scala-lang:scala-library:2.11.1");
        assert_eq!(scala.urls.len(), 5, "repo1 sin barra final es el mismo espejo");
        assert_eq!(scala.urls[0], "https://repo1.maven.org/maven2/org/scala-lang/scala-library/2.11.1/scala-library-2.11.1.jar");
        let config = library(&resolved, "com.typesafe:config:1.2.1@zip");
        assert_eq!(config.rel, "com/typesafe/config/1.2.1/config-1.2.1.zip");
        assert_eq!(config.urls.len(), 6);

        // Forge / NeoForge moderno: artefactos con URL vacía (los genera el instalador) y argumentos propios.
        let modern = json!({
            "id": "neoforge-21.1.1",
            "inheritsFrom": "1.21",
            "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
            "arguments": {
                "game": ["--launchTarget", "forgeclient"],
                "jvm": ["-DignoreList=bootstraplauncher,${version_name}.jar", "-p", "${library_directory}/a.jar${classpath_separator}${library_directory}/b.jar"]
            },
            "libraries": [
                {"name": "net.neoforged:neoforge:21.1.1:client", "downloads": {"artifact": {"path": "net/neoforged/neoforge/21.1.1/neoforge-21.1.1-client.jar", "url": "", "sha1": "b7", "size": 14}}},
                {"name": "org.ow2.asm:asm:9.7", "downloads": {"artifact": {"url": "https://maven.neoforged.net/releases/org/ow2/asm/asm/9.7/asm-9.7.jar", "sha1": "b8", "size": 15}}}
            ]
        });
        let resolved = merged(vec![modern, vanilla()], &linux()).unwrap();
        let client = library(&resolved, "net.neoforged:neoforge:21.1.1:client");
        assert!(client.urls.is_empty(), "URL vacía = solo existe en disco");
        assert_eq!((client.sha1.as_deref(), client.size, client.classpath), (Some("b7"), Some(14), true));
        let asm = library(&resolved, "org.ow2.asm:asm:9.7");
        assert_eq!(asm.rel, "org/ow2/asm/asm/9.7/asm-9.7.jar", "sin `path` se usa la ruta maven");
        assert_eq!(asm.urls, vec!["https://maven.neoforged.net/releases/org/ow2/asm/asm/9.7/asm-9.7.jar"]);
        assert_eq!(rels(&resolved)[..2], ["net/neoforged/neoforge/21.1.1/neoforge-21.1.1-client.jar", "org/ow2/asm/asm/9.7/asm-9.7.jar"]);
        assert!(!rels(&resolved).contains(&"org/ow2/asm/asm/9.6/asm-9.6.jar"));
        assert_eq!(
            rules::flatten_args(&resolved.jvm_arguments, &Features::new(), &linux()),
            vec![
                "-Djava.library.path=${natives_directory}",
                "-cp",
                "${classpath}",
                "-DignoreList=bootstraplauncher,${version_name}.jar",
                "-p",
                "${library_directory}/a.jar${classpath_separator}${library_directory}/b.jar",
            ]
        );
        assert_eq!(rules::flatten_args(&resolved.game_arguments, &Features::new(), &linux()), vec!["--username", "${auth_player_name}", "--launchTarget", "forgeclient"]);
    }

    #[test]
    fn child_with_new_arguments_replaces_legacy_ones() {
        let babric = json!({
            "id": "babric", "inheritsFrom": "1.12.2", "mainClass": "Knot",
            "arguments": {"game": ["--username", "${auth_player_name}", "--gameDir", "${game_directory}"], "jvm": ["-Dfabric.gameVersion=b1.7.3"]}
        });
        let resolved = merged(vec![babric.clone(), legacy()], &linux()).unwrap();
        assert_eq!(resolved.minecraft_arguments, None);
        assert_eq!(resolved.game_arguments, plain(&["--username", "${auth_player_name}", "--gameDir", "${game_directory}"]));
        assert_eq!(resolved.jvm_arguments, plain(&["-Dfabric.gameVersion=b1.7.3"]));

        // Sin el nombre del jugador en la lista nueva, los argumentos viejos siguen valiendo.
        let partial = json!({"id": "parcial", "inheritsFrom": "1.12.2", "arguments": {"game": ["--demo", {"value": "${auth_player_name}"}]}});
        let resolved = merged(vec![partial, legacy()], &linux()).unwrap();
        assert_eq!(resolved.minecraft_arguments.as_deref(), Some("--username ${auth_player_name} --version ${version_name}"));
        assert_eq!(resolved.game_arguments.len(), 2);

        // Si cualquier hijo trae `minecraftArguments`, no se anula nada.
        let middle = json!({"id": "medio", "inheritsFrom": "1.12.2", "minecraftArguments": "--medio"});
        let top = json!({"id": "arriba", "inheritsFrom": "medio", "arguments": {"game": ["${auth_player_name}"]}});
        assert_eq!(merged(vec![top, middle, legacy()], &linux()).unwrap().minecraft_arguments.as_deref(), Some("--medio"));

        // Un solo documento con los dos formatos conserva ambos.
        let both = json!({"id": "solo", "mainClass": "Main", "minecraftArguments": "--viejo", "arguments": {"game": ["${auth_player_name}"]}});
        let resolved = merged(vec![both], &linux()).unwrap();
        assert_eq!(resolved.minecraft_arguments.as_deref(), Some("--viejo"));
        assert_eq!(resolved.game_arguments, plain(&["${auth_player_name}"]));
    }

    #[test]
    fn old_natives_for_each_system() {
        let resolved = merged(vec![legacy()], &linux()).unwrap();
        assert_eq!(
            rels(&resolved),
            vec![
                "org/lwjgl/lwjgl/lwjgl/2.9.4-nightly-20150209/lwjgl-2.9.4-nightly-20150209.jar",
                "org/lwjgl/lwjgl/lwjgl-platform/2.9.4-nightly-20150209/lwjgl-platform-2.9.4-nightly-20150209-natives-linux.jar",
                "net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5-natives-linux.jar",
                "net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5.jar",
                "net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar",
                "org/ow2/asm/asm-all/5.0.3/asm-all-5.0.3.jar",
            ],
            "la entrada solo de nativos y la del artefacto de jinput tienen claves distintas"
        );
        let platform = library(&resolved, "org.lwjgl.lwjgl:lwjgl-platform:2.9.4-nightly-20150209:natives-linux");
        assert!(platform.natives && !platform.classpath);
        assert_eq!(platform.urls, vec!["https://libraries.minecraft.net/platform-linux.jar"]);
        assert_eq!((platform.sha1.as_deref(), platform.size), (Some("f6"), Some(31)));
        assert_eq!(platform.exclude, vec!["META-INF/", "docs/"]);
        // Sin `downloads.classifiers`: ruta maven sobre `lib.url`, sin hash ni tamaño, y la exclusión por defecto.
        let jinput = library(&resolved, "net.java.jinput:jinput-platform:2.0.5:natives-linux");
        assert_eq!(jinput.urls, vec!["https://repo.example/maven/net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5-natives-linux.jar"]);
        assert_eq!((jinput.sha1.as_deref(), jinput.size), (None, None));
        assert_eq!(jinput.exclude, vec!["META-INF/"]);
        assert!(jinput.natives && !jinput.classpath);
        assert_eq!(resolved.minecraft_arguments.as_deref(), Some("--username ${auth_player_name} --version ${version_name}"));
        assert_eq!(resolved.java, JavaRequirement { component: "jre-legacy".into(), major: 8 });
        assert_eq!(resolved.assets.as_deref(), Some("legacy"));
        assert_eq!(assets_game_dir(&Paths::new("/datos"), &resolved, Path::new("/juego")), PathBuf::from("/datos/assets/virtual/legacy"));

        // Windows de 32 bits: `${arch}` vale 32; twitch no trae URL propia y sale del primer espejo.
        let windows = merged(vec![legacy()], &host("windows", "ia32")).unwrap();
        assert_eq!(
            rels(&windows),
            vec![
                "org/lwjgl/lwjgl/lwjgl/2.9.4-nightly-20150209/lwjgl-2.9.4-nightly-20150209.jar",
                "nativos/platform-windows.jar",
                "net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5-natives-windows-32.jar",
                "net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5.jar",
                "tv/twitch/twitch-platform/5.16/twitch-platform-5.16-natives-windows-32.jar",
                "net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar",
                "org/ow2/asm/asm-all/5.0.3/asm-all-5.0.3.jar",
            ]
        );
        let twitch = library(&windows, "tv.twitch:twitch-platform:5.16:natives-windows-32");
        assert_eq!(twitch.urls, vec!["https://libraries.minecraft.net/tv/twitch/twitch-platform/5.16/twitch-platform-5.16-natives-windows-32.jar"]);
        assert!(twitch.exclude.is_empty(), "una lista vacía de exclusiones se respeta");
        let platform = library(&windows, "org.lwjgl.lwjgl:lwjgl-platform:2.9.4-nightly-20150209:natives-windows");
        assert!(platform.urls.is_empty(), "clasificador con URL vacía = solo en disco");
        assert_eq!((platform.sha1.as_deref(), platform.size), (None, Some(33)));
        let windows64 = merged(vec![legacy()], &host("windows", "x64")).unwrap();
        assert!(rels(&windows64).contains(&"net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5-natives-windows-64.jar"));
        let arm = merged(vec![legacy()], &host("windows", "arm64")).unwrap();
        assert!(rels(&arm).contains(&"tv/twitch/twitch-platform/5.16/twitch-platform-5.16-natives-windows-64.jar"), "todo lo que no es ia32 vale 64");

        // macOS: otra versión de LWJGL por reglas; clasificador sin `path` → ruta maven; jinput no tiene nativos de Mac.
        let osx = merged(vec![legacy()], &host("osx", "x64")).unwrap();
        assert_eq!(
            rels(&osx),
            vec![
                "org/lwjgl/lwjgl/lwjgl/2.9.2-nightly-20140822/lwjgl-2.9.2-nightly-20140822.jar",
                "org/lwjgl/lwjgl/lwjgl-platform/2.9.4-nightly-20150209/lwjgl-platform-2.9.4-nightly-20150209-natives-osx.jar",
                "net/java/jinput/jinput-platform/2.0.5/jinput-platform-2.0.5.jar",
                "net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar",
                "org/ow2/asm/asm-all/5.0.3/asm-all-5.0.3.jar",
            ]
        );
        let platform = library(&osx, "org.lwjgl.lwjgl:lwjgl-platform:2.9.4-nightly-20150209:natives-osx");
        assert_eq!(platform.urls, vec!["https://libraries.minecraft.net/platform-osx.jar"]);
        assert_eq!(platform.path, PathBuf::from("/datos/libraries/org/lwjgl/lwjgl/lwjgl-platform/2.9.4-nightly-20150209/lwjgl-platform-2.9.4-nightly-20150209-natives-osx.jar"));
    }

    #[test]
    fn duplicated_entry_with_natives_keeps_its_natives_jar() {
        // 1.13 a 1.18: cada librería de LWJGL figura sola y, más abajo, otra vez con `natives` + `classifiers`.
        let classifiers = json!({
            "natives-linux": {"path": "org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2-natives-linux.jar", "url": "https://libraries.minecraft.net/lwjgl-linux.jar", "sha1": "c1", "size": 21},
            "natives-windows": {"path": "org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2-natives-windows.jar", "url": "https://libraries.minecraft.net/lwjgl-windows.jar", "sha1": "c2", "size": 22}
        });
        let mut with_natives = json!({"name": "org.lwjgl:lwjgl:3.2.2", "natives": {"linux": "natives-linux", "windows": "natives-windows"}, "rules": not_on_osx()});
        with_natives["downloads"] = art("org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2.jar");
        with_natives["downloads"]["classifiers"] = classifiers;
        let version = json!({
            "id": "1.16.5",
            "mainClass": "net.minecraft.client.main.Main",
            "libraries": [
                {"name": "org.lwjgl:lwjgl:3.2.2", "downloads": art("org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2.jar"), "rules": not_on_osx()},
                {"name": "com.mojang:brigadier:1.0.17", "downloads": art("com/mojang/brigadier/1.0.17/brigadier-1.0.17.jar")},
                with_natives.clone(),
                with_natives.clone()
            ]
        });
        let resolved = merged(vec![version.clone()], &linux()).unwrap();
        assert_eq!(
            rels(&resolved),
            vec!["org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2.jar", "com/mojang/brigadier/1.0.17/brigadier-1.0.17.jar", "org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2-natives-linux.jar"],
            "el jar principal una sola vez y los nativos una sola vez"
        );
        let natives = library(&resolved, "org.lwjgl:lwjgl:3.2.2:natives-linux");
        assert!(natives.natives && !natives.classpath);
        assert!(natives.optional, "Electron no lista ese jar: no puede ser un archivo obligatorio");
        assert!(resolved.libraries.iter().filter(|library| library.optional).count() == 1);
        assert_eq!((natives.sha1.as_deref(), natives.size), (Some("c1"), Some(21)));
        // El classpath es el mismo que arma Electron.
        let classpath: Vec<&str> = resolved.libraries.iter().filter(|library| library.classpath).map(|library| library.rel.as_str()).collect();
        assert_eq!(classpath, vec!["org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2.jar", "com/mojang/brigadier/1.0.17/brigadier-1.0.17.jar"]);
        assert!(rels(&merged(vec![version], &host("osx", "arm64")).unwrap()).iter().all(|rel| !rel.contains("lwjgl")), "en Mac las reglas la dejan afuera");

        // Si la entrada con nativos va primera se conserva entera y la repetida no agrega nada (igual que Electron).
        let first = json!({"id": "x", "mainClass": "Main", "libraries": [with_natives.clone(), {"name": "org.lwjgl:lwjgl:3.2.2", "downloads": art("otra/ruta.jar")}, with_natives]});
        let first = merged(vec![first], &linux()).unwrap();
        assert_eq!(rels(&first), vec!["org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2.jar", "org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2-natives-linux.jar"]);
        assert!(first.libraries.iter().all(|library| !library.optional), "lo que Electron también lista es obligatorio");
    }

    /// 1.12 a 1.12.2 (y Forge sobre ellas): `com.mojang:text2speech` figura sola y otra vez con nativos. Electron
    /// se queda con la primera; `quickVerify` no mira el jar de nativos.
    #[test]
    fn rescued_natives_are_not_required_by_quick_verify() {
        let tmp = TempDir::new("versions-opcional");
        let paths = Paths::new(tmp.path());
        let version = json!({
            "id": "1.12.2",
            "mainClass": "net.minecraft.client.main.Main",
            "libraries": [
                {"name": "com.mojang:text2speech:1.10.3", "downloads": art("com/mojang/text2speech/1.10.3/text2speech-1.10.3.jar")},
                {"name": "com.mojang:text2speech:1.10.3", "natives": {"linux": "natives-linux"}, "extract": {"exclude": ["META-INF/"]},
                 "downloads": {"artifact": {"path": "com/mojang/text2speech/1.10.3/text2speech-1.10.3.jar", "url": "https://libraries.minecraft.net/t2s.jar", "sha1": "a1", "size": 11},
                               "classifiers": {"natives-linux": {"path": "com/mojang/text2speech/1.10.3/text2speech-1.10.3-natives-linux.jar", "url": "https://libraries.minecraft.net/t2s-linux.jar", "sha1": "e5", "size": 7}}}}
            ]
        });
        let resolved = merge_chain(&paths, &VersionChain { documents: vec![version], hash: String::new() }, &linux()).unwrap();
        assert_eq!(resolved.libraries.len(), 2);
        put(&client_jar(&paths, &resolved), 3);
        put(&paths.library("com/mojang/text2speech/1.10.3/text2speech-1.10.3.jar"), 11);
        assert_eq!(quick_verify(&paths, &resolved).unwrap(), Vec::<PathBuf>::new(), "igual que Electron: {{ok: true, missing: []}}");
    }

    #[test]
    fn arm64_mac_natives_follow_platform_js() {
        let flag = |libraries: Value, host: &Host| merged(vec![json!({"id": "x", "mainClass": "Main", "libraries": libraries})], host).unwrap().has_arm64_mac_natives;
        let mac = host("osx", "arm64");
        assert!(!flag(json!([]), &mac));
        assert!(!flag(json!([{"name": "org.lwjgl:lwjgl:3.2.1", "downloads": art("a.jar")}]), &mac));
        // 1. La coordenada termina en el clasificador (1.19 en adelante).
        assert!(flag(json!([{"name": "org.lwjgl:lwjgl:3.3.1:natives-macos-arm64", "downloads": art("b.jar"), "rules": only_on("osx")}]), &mac));
        assert!(!flag(json!([{"name": "org.lwjgl:lwjgl:3.3.1:natives-macos-arm64", "downloads": art("b.jar"), "rules": only_on("osx")}]), &linux()), "las reglas la dejan afuera en otro sistema");
        assert!(!flag(json!([{"name": "raro:sin-natives-macos-arm64:1", "downloads": art("c.jar")}]), &mac));
        // 2. `natives.osx` apunta a ese clasificador.
        assert!(flag(json!([{"name": "org.lwjgl:lwjgl:3.2.1", "natives": {"osx": "natives-macos-arm64"}}]), &mac));
        // 3. `downloads.classifiers` lo trae aunque `natives.osx` apunte a otro (JSON parcheados).
        let patched = json!([{"name": "org.lwjgl:lwjgl:3.2.1", "natives": {"osx": "natives-macos"},
            "downloads": {"classifiers": {"natives-macos": {"path": "m.jar", "url": "https://x/m.jar"}, "natives-macos-arm64": {"path": "arm.jar", "url": "https://x/arm.jar"}}}}]);
        assert!(flag(patched, &mac));
        assert!(!flag(json!([{"name": "org.lwjgl:lwjgl:3.2.1", "natives": {"osx": "natives-macos"}, "downloads": {"classifiers": {"natives-macos-arm64": null}}}]), &mac));
        // Una entrada repetida que Electron descarta no cuenta.
        let repeated = json!([{"name": "org.lwjgl:lwjgl:3.2.1", "downloads": art("a.jar")}, {"name": "org.lwjgl:lwjgl:3.2.1", "downloads": art("a.jar"), "natives": {"osx": "natives-macos-arm64"}}]);
        assert!(!flag(repeated, &mac));
    }

    #[test]
    fn second_dedupe_is_by_lowercased_path() {
        let version = json!({
            "id": "x", "mainClass": "Main",
            "libraries": [
                {"name": "com.example:Mixed:1.0", "downloads": art("com/example/Mixed/1.0/Mixed-1.0.jar")},
                {"name": "com.example:mixed:1.0:extra", "downloads": art("com/example/mixed/1.0/mixed-1.0.jar")},
                {"name": "otra.clave:distinta:2", "downloads": art("COM/EXAMPLE/MIXED/1.0/MIXED-1.0.JAR")}
            ]
        });
        assert_eq!(rels(&merged(vec![version], &linux()).unwrap()), vec!["com/example/Mixed/1.0/Mixed-1.0.jar"]);
    }

    #[test]
    fn defaults_and_overrides_between_documents() {
        let bare = merged(vec![json!({"id": "minimo", "mainClass": "Main"})], &linux()).unwrap();
        assert_eq!(bare.java, JavaRequirement { component: "jre-legacy".into(), major: 8 });
        assert_eq!((bare.version_type.as_ref(), bare.asset_index.as_ref(), bare.assets.as_ref()), (None, None, None));
        assert!(bare.logging.is_none() && bare.client_download.is_none() && bare.default_user_jvm.is_none());
        assert!(bare.libraries.is_empty() && bare.jvm_arguments.is_empty() && bare.game_arguments.is_empty());
        assert_eq!(assets_game_dir(&Paths::new("/datos"), &bare, Path::new("/juego")), PathBuf::from("/datos/assets"));

        let java = |java_version: Value| merged(vec![json!({"id": "j", "mainClass": "Main", "javaVersion": java_version})], &linux()).unwrap().java;
        assert_eq!(java(json!({"component": "java-runtime-gamma"})), JavaRequirement { component: "java-runtime-gamma".into(), major: 17 });
        assert_eq!(java(json!({"component": "java-runtime-epsilon", "majorVersion": 0})).major, 25);
        assert_eq!(java(json!({"component": "desconocido"})), JavaRequirement { component: "desconocido".into(), major: 8 });
        assert_eq!(java(json!({"majorVersion": "21"})), JavaRequirement { component: "jre-legacy".into(), major: 21 });
        assert_eq!(java(json!({"component": "java-runtime-alpha", "majorVersion": 17})).major, 17, "manda `majorVersion`");

        // Un hijo con `logging: {}`, `downloads` sin `client` y sin `type` no pisa nada de eso.
        let child = json!({
            "id": "hijo", "inheritsFrom": "1.21",
            "logging": {}, "downloads": {"server": {"url": "https://data.example/server.jar"}},
            "assets": "propios", "javaVersion": {"component": "java-runtime-epsilon", "majorVersion": 25},
            "arguments": {"default-user-jvm": []}
        });
        let resolved = merged(vec![child, vanilla()], &linux()).unwrap();
        assert_eq!(resolved.version_type.as_deref(), Some("release"), "sin `type` propio vale el de la raíz");
        assert_eq!(resolved.main_class, "net.minecraft.client.main.Main");
        assert!(resolved.logging.is_some());
        assert_eq!(resolved.client_download.as_ref().map(|client| client.url.as_str()), Some("https://data.example/client.jar"));
        assert_eq!(resolved.assets.as_deref(), Some("propios"));
        assert_eq!(resolved.asset_index.as_ref().map(|index| index.id.as_str()), Some("17"));
        assert_eq!(resolved.java, JavaRequirement { component: "java-runtime-epsilon".into(), major: 25 });
        assert_eq!(resolved.default_user_jvm, Some(Vec::new()), "una lista vacía del hijo pisa a la heredada");

        // Lo que sí pisa: `logging` con contenido, `downloads.client`, `assetIndex`, `type`.
        let child = json!({
            "id": "hijo", "inheritsFrom": "1.21", "type": "snapshot",
            "logging": {"client": {"argument": "-Dlog=${path}", "file": {"id": "otro.xml", "url": "https://data.example/otro.xml"}}},
            "downloads": {"client": {"url": "https://data.example/otro.jar"}},
            "assetIndex": {"id": "pre-1.6", "url": "https://meta.example/pre-1.6.json"}
        });
        let resolved = merged(vec![child, vanilla()], &linux()).unwrap();
        assert_eq!(resolved.version_type.as_deref(), Some("snapshot"));
        assert_eq!(resolved.logging.as_ref().map(|logging| (logging.id.as_str(), logging.size)), Some(("otro.xml", None)));
        assert_eq!(resolved.client_download, Some(ClientDownload { url: "https://data.example/otro.jar".into(), sha1: None, size: None }));
        assert_eq!(resolved.assets.as_deref(), Some("pre-1.6"));
        assert_eq!(assets_game_dir(&Paths::new("/datos"), &resolved, Path::new("/juego")), PathBuf::from("/juego/resources"));

        // Un `logging` que no se puede usar (sin argumento, o con un id que no es un nombre de archivo) se descarta.
        let no_argument = json!({"id": "x", "mainClass": "Main", "logging": {"client": {"file": {"id": "a.xml", "url": "https://data.example/a.xml"}}}});
        assert!(merged(vec![no_argument], &linux()).unwrap().logging.is_none());
        let escaping = json!({"id": "x", "mainClass": "Main", "logging": {"client": {"argument": "-Dlog=${path}", "file": {"id": "../../a.xml"}}}});
        assert!(merged(vec![escaping], &linux()).unwrap().logging.is_none());
    }

    #[test]
    fn libraries_are_filtered_before_anything_else() {
        let version = json!({
            "id": "x", "mainClass": "Main",
            "libraries": [
                null,
                "texto",
                {"sin": "nombre"},
                {"name": ""},
                {"name": "solo:servidor:1", "clientreq": false},
                // Una librería que las reglas dejan afuera no reserva la clave ni se valida.
                {"name": "g:a:1", "downloads": art("g/a/1/a-1.jar"), "rules": only_on("windows")},
                {"name": "nombre-incompleto", "rules": only_on("osx")},
                {"name": "g:a:2", "downloads": art("g/a/2/a-2.jar"), "clientreq": true},
                {"name": "g:a:3", "downloads": art("g/a/3/a-3.jar")},
                // Con `artifact.path` no hace falta que el nombre sea una coordenada completa.
                {"name": "generado", "downloads": {"artifact": {"path": "generado/cliente.jar", "url": ""}}}
            ]
        });
        assert_eq!(rels(&merged(vec![version.clone()], &linux()).unwrap()), vec!["g/a/2/a-2.jar", "generado/cliente.jar"]);
        assert_eq!(rels(&merged(vec![version], &host("windows", "x64")).unwrap()), vec!["g/a/1/a-1.jar", "generado/cliente.jar"]);
        let not_a_list = json!({"id": "x", "mainClass": "Main", "libraries": {"name": "g:a:1"}});
        assert!(merged(vec![not_a_list], &linux()).unwrap().libraries.is_empty());
    }

    #[test]
    fn unusable_documents_are_rejected() {
        let code = |documents: Vec<Value>| merged(documents, &linux()).unwrap_err().code;
        assert_eq!(code(vec![]), ErrorCode::InvalidData);
        assert_eq!(code(vec![json!({"id": "sin-clase"})]), ErrorCode::InvalidData);
        assert_eq!(code(vec![json!({"id": "sin-clase", "mainClass": ""})]), ErrorCode::InvalidData);
        assert_eq!(code(vec![json!({"mainClass": "Main"})]), ErrorCode::InvalidData);
        assert_eq!(code(vec![json!(["no", "es", "un", "objeto"])]), ErrorCode::InvalidData);
        // Los ids del hijo y de la raíz nombran carpetas: no pueden salirse de ellas.
        assert_eq!(code(vec![json!({"id": "../../fuera", "mainClass": "Main"})]), ErrorCode::InvalidData);
        assert_eq!(code(vec![json!({"id": "hijo", "mainClass": "Main"}), json!({"id": "a/b"})]), ErrorCode::InvalidData);
        assert_eq!(code(vec![json!({"id": "x", "mainClass": "Main", "assetIndex": {"url": "https://meta.example/x.json"}})]), ErrorCode::InvalidData);
        assert_eq!(code(vec![json!({"id": "x", "mainClass": "Main", "assetIndex": {"id": "../x"}})]), ErrorCode::InvalidData);

        let with_library = |lib: Value| merged(vec![json!({"id": "x", "mainClass": "Main", "libraries": [lib]})], &linux());
        let incomplete = with_library(json!({"name": "grupo:artefacto"})).unwrap_err();
        assert_eq!(incomplete.code, ErrorCode::InvalidData);
        assert_eq!(incomplete.detail.as_deref(), Some("grupo:artefacto"));
        assert_eq!(with_library(json!({"name": 7})).unwrap_err().code, ErrorCode::InvalidData);
        assert_eq!(with_library(json!({"name": "g:a:1", "natives": {"linux": "natives-linux"}, "downloads": {"classifiers": {"natives-linux": {"path": "../../fuera.jar"}}}})).unwrap_err().code, ErrorCode::InvalidData);
        for path in ["../fuera.jar", "a/../../fuera.jar", "a\\..\\..\\fuera.jar", "C:/fuera.jar"] {
            let err = with_library(json!({"name": "g:a:1", "downloads": {"artifact": {"path": path}}})).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidData, "{path}");
            assert_eq!(err.detail.as_deref(), Some("g:a:1"));
        }
        assert_eq!(with_library(json!({"name": "g:..:1"})).unwrap_err().code, ErrorCode::InvalidData);
        // Una ruta absoluta queda dentro de `libraries/` (como con `path.join`).
        assert_eq!(with_library(json!({"name": "g:a:1", "downloads": {"artifact": {"path": "/etc/a.jar"}}})).unwrap().libraries[0].path, PathBuf::from("/datos/libraries/etc/a.jar"));
    }

    #[test]
    fn quick_verify_lists_what_is_missing() {
        let tmp = TempDir::new("versions-verify");
        let paths = Paths::new(tmp.path());
        save(&paths, "1.21", &vanilla().to_string());
        save(&paths, "fabric-loader-0.16.0-1.21", &fabric().to_string());
        let resolved = resolve_local(&paths, "fabric-loader-0.16.0-1.21", &linux()).unwrap();
        let root_jar = paths.version_jar("1.21");
        let child_jar = paths.version_jar("fabric-loader-0.16.0-1.21");
        let index = paths.asset_index("17");
        let log_config = paths.log_config("client-1.21.2.xml");
        assert_eq!(client_jar(&paths, &resolved), root_jar);
        assert_eq!(classpath_jar(&paths, &resolved), root_jar, "sin la copia del loader se usa el jar de la raíz");

        // Con la carpeta vacía falta todo, en el orden en que se revisa.
        let mut everything = vec![root_jar.clone(), child_jar.clone()];
        everything.extend(resolved.libraries.iter().map(|library| library.path.clone()));
        everything.extend([index.clone(), log_config.clone()]);
        assert_eq!(everything.len(), 9);
        assert_eq!(quick_verify(&paths, &resolved).unwrap(), everything);

        put(&root_jar, 50);
        put(&child_jar, 50);
        for library in &resolved.libraries {
            // La de Fabric sin tamaño conocido solo necesita no estar vacía.
            put(&library.path, library.size.unwrap_or(3) as usize);
        }
        put(&index, 400);
        put(&log_config, 7);
        assert_eq!(quick_verify(&paths, &resolved).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(classpath_jar(&paths, &resolved), child_jar);

        // Tamaño distinto, archivo vacío sin tamaño conocido, carpeta en lugar de archivo y archivo borrado.
        put(&child_jar, 49);
        let asm = library(&resolved, "org.ow2.asm:asm:9.7.1").path.clone();
        put(&asm, 127);
        let loader = library(&resolved, "net.fabricmc:fabric-loader:0.16.0").path.clone();
        put(&loader, 0);
        let brigadier = library(&resolved, "com.mojang:brigadier:1.3.10").path.clone();
        fs::remove_file(&brigadier).unwrap();
        fs::create_dir(&brigadier).unwrap();
        fs::remove_file(&log_config).unwrap();
        put(&index, 401);
        assert_eq!(quick_verify(&paths, &resolved).unwrap(), vec![child_jar, asm, loader, brigadier, index, log_config]);

        // Una versión sin herencia no pide la copia del jar, y un tamaño 0 en el JSON cuenta como desconocido.
        let mut alone = merged(vec![json!({"id": "sola", "mainClass": "Main", "downloads": {"client": {"url": "https://data.example/sola.jar", "size": 0}}})], &linux()).unwrap();
        let alone_jar = paths.version_jar("sola");
        assert_eq!(quick_verify(&paths, &alone).unwrap(), vec![alone_jar.clone()]);
        put(&alone_jar, 5);
        assert!(quick_verify(&paths, &alone).unwrap().is_empty());
        put(&alone_jar, 0);
        assert_eq!(quick_verify(&paths, &alone).unwrap(), vec![alone_jar.clone()]);
        // Sin `downloads.client` el jar solo tiene que existir y no estar vacío.
        alone.client_download = None;
        put(&alone_jar, 1);
        assert!(quick_verify(&paths, &alone).unwrap().is_empty());
    }
}
