//! Fachada del núcleo: lo único que usan los front-ends (la ventana y la CLI `venus`).
//! Une los módulos en el mismo orden que `instances:launch` (src/main/ipc.js:322-327) y `game.start`
//! (src/main/core/game.js:146-281), sin los chequeos previos de los módulos de Electron.
//!
//! Un `Engine` se comparte entre hilos (`Arc<Engine>`): [`Engine::play`] bloquea hasta que el juego termina, así
//! que la ventana lo llama desde un hilo de trabajo y usa [`Engine::stop`] desde otro.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::model::{
    display_path, now_ms, AccountKind, AccountState, AccountsView, CancelFlag, DoctorCheck, DoctorStatus, Error, ErrorCode, Event, Events, ExitInfo, FileCheck, GameSession,
    HandoverArgs, Host, Instance, LaunchPlan, LaunchRequest, LaunchSettings, LauncherMode, Playability, Priority, QualityStatus, ResolvedVersion, Result, Secret, SessionRecord,
    Stage, VerifyMode, CAP_AUTH_HELPER,
};
use crate::modes::ModeLock;
use crate::paths::{Paths, DATA_DIRS};
use crate::process::GameProcess;
use crate::{accounts, files, instances, java, jvm, launch, modes, prepare, process, rules, sessions, settings, versions};

/// Token de relleno para `--dry-run` con una cuenta de Microsoft: no se llama al ayudante y en la salida aparece
/// tachado, mostrando dónde iría el token real.
const DRY_RUN_TOKEN: &str = "token-de-ejemplo-para-dry-run";

/// Estado de una instancia dentro de esta copia del launcher.
enum Slot {
    /// Preparando archivos, Java y cuenta.
    Preparing,
    Running(Arc<GameProcess>),
}

/// Línea de comandos lista más lo que hace falta al lanzarla.
struct Prepared {
    plan: LaunchPlan,
    priority: Priority,
}

/// Punto de entrada del núcleo. Ver el módulo.
pub struct Engine {
    paths: Paths,
    host: Host,
    handover: HandoverArgs,
    lock: Mutex<Option<ModeLock>>,
    /// Última sesión de Microsoft obtenida del ayudante; solo en memoria.
    session: Mutex<Option<GameSession>>,
    slots: Mutex<HashMap<String, Slot>>,
    /// El programa se está cerrando ([`Engine::shut_down`]): corta la espera de `--wait-pid` y ya no se entra al modo.
    closing: CancelFlag,
    /// El front-end atiende el pedido de volver a mostrarse ([`Engine::enable_raise`]).
    raise: AtomicBool,
}

// La ventana comparte el `Engine` entre el hilo de la interfaz y los de trabajo.
const _: fn() = || {
    fn assert_shared<T: Send + Sync>() {}
    assert_shared::<Engine>();
};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Libera el lugar de una instancia en `slots` cuando la partida termina o falla.
struct SlotGuard<'a> {
    engine: &'a Engine,
    id: String,
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        locked(&self.engine.slots).remove(&self.id);
    }
}

impl Engine {
    /// Abre el núcleo sobre la raíz de datos que corresponda (`--data-dir` o los pasos de `paths::resolve_data_root`).
    /// No toca el disco: listar y mirar no necesitan el candado ni crean carpetas.
    pub fn open(handover: HandoverArgs) -> Engine {
        let paths = Paths::discover(handover.data_dir.as_deref());
        Engine::with_paths(paths, handover)
    }

    /// Como [`Engine::open`] pero con la raíz ya resuelta (pruebas).
    pub fn with_paths(paths: Paths, handover: HandoverArgs) -> Engine {
        Engine {
            paths,
            host: rules::current_host(),
            handover,
            lock: Mutex::new(None),
            session: Mutex::new(None),
            slots: Mutex::new(HashMap::new()),
            closing: CancelFlag::new(),
            raise: AtomicBool::new(false),
        }
    }

    /// La ventana lo llama antes de entrar al modo: declara en `launchmode.json` la capacidad `raise`, es decir,
    /// que este proceso atiende el pedido de volver a mostrarse (protocolo §3.7). La CLI no lo llama.
    pub fn enable_raise(&self) {
        self.raise.store(true, Ordering::SeqCst);
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Idioma pedido por quien abrió el programa (`--lang`), si vino.
    pub fn requested_language(&self) -> Option<&str> {
        self.handover.lang.as_deref()
    }

    // ----- Lectura ------------------------------------------------------------------------------------------

    /// Instancias en el orden de la interfaz (favoritas primero, después la jugada más reciente).
    pub fn instances(&self) -> Vec<Instance> {
        instances::list_for_ui(&self.paths)
    }

    pub fn instance(&self, id: &str) -> Result<Instance> {
        instances::load(&self.paths, id)
    }

    /// Si la instancia se puede lanzar acá o hay que abrirla en el modo Calidad.
    pub fn playability(&self, instance: &Instance) -> Playability {
        instances::playability(&self.paths, instance)
    }

    /// Cuentas y cuál está activa, sin secretos.
    pub fn accounts(&self) -> Result<AccountsView> {
        accounts::load(&self.paths)
    }

    /// Ajustes con sus valores por defecto ya aplicados.
    pub fn settings(&self) -> Result<LaunchSettings> {
        settings::load(&self.paths, jvm::system_info()?.total_mb())
    }

    /// Si el modo Calidad está abierto sobre esta carpeta de datos.
    pub fn quality_status(&self) -> Result<QualityStatus> {
        modes::quality_status(&self.paths)
    }

    // ----- Exclusión entre modos ----------------------------------------------------------------------------

    /// Entra al modo Rendimiento con permiso de escritura (protocolo §3): espera al Electron que hizo el traspaso
    /// (`--wait-pid`), comprueba que el modo Calidad no esté abierto, crea las carpetas que falten, toma el candado,
    /// se anota en `launchmode.json` y vuelve a comprobar que el modo Calidad no haya abierto mientras tanto (él
    /// hace lo mismo del otro lado: si los dos arrancan casi juntos, al menos uno ve al otro y se retira). Se puede
    /// llamar varias veces: después de la primera no hace nada.
    ///
    /// La ventana lo llama al arrancar; [`Engine::play`] lo llama solo si hace falta.
    /// Errores: `QualityRunning` (el otro modo sigue abierto), `LockBusy` (otra copia del modo Rendimiento) y
    /// `Cancelled` (el programa se está cerrando: no se escribe nada).
    pub fn enter_performance(&self) -> Result<()> {
        if locked(&self.lock).is_some() {
            return Ok(());
        }
        if let Some(pid) = self.handover.wait_pid {
            // Sin el cerrojo tomado: cerrar el programa durante esta espera (hasta 60 s) no tiene que esperarla.
            // El resultado no importa acá: si sigue vivo, el chequeo de abajo lo informa.
            modes::wait_for_exit(pid, modes::WAIT_PID_TIMEOUT, &self.closing)?;
        }
        let mut lock = locked(&self.lock);
        if lock.is_some() {
            return Ok(());
        }
        self.closing.check()?;
        self.check_quality_closed()?;
        self.paths.ensure_dirs()?;
        let guard = modes::acquire_lock(&self.paths)?;
        let exe = std::env::current_exe().map_err(|e| Error::io("ubicar el ejecutable propio", &e))?;
        modes::announce_performance(&self.paths, &exe, crate::VERSION, self.raise.load(Ordering::SeqCst))?;
        // Publicar primero y volver a mirar: mirar una sola vez antes de anotarse deja pasar a los dos.
        if let Err(err) = self.check_quality_closed() {
            let _ = modes::retire_performance(&self.paths);
            drop(guard);
            return Err(err);
        }
        *lock = Some(guard);
        Ok(())
    }

    /// `Err(QualityRunning)` si el modo Calidad está abierto sobre esta carpeta (protocolo §3.4).
    fn check_quality_closed(&self) -> Result<()> {
        match modes::quality_status(&self.paths)? {
            QualityStatus::NotRunning => Ok(()),
            QualityStatus::Running { pid } => Err(Error::new(ErrorCode::QualityRunning, "El modo Calidad está abierto. Cerralo para usar el modo Rendimiento.").with_detail(pid.to_string())),
        }
    }

    /// Confirma que la ventana ya se dibujó: da por bueno el traspaso desde el modo Calidad (protocolo §4.3).
    /// Sin haber entrado con [`Engine::enter_performance`] no escribe nada: una ventana que solo muestra "Cerrá el
    /// modo Calidad" no es dueña de `launchmode.json`.
    pub fn mark_ready(&self) -> Result<()> {
        if locked(&self.lock).is_none() {
            return Ok(());
        }
        modes::mark_ready(&self.paths)
    }

    /// Sale del modo Rendimiento: borra su PID de `launchmode.json` y suelta el candado. No hace nada si nunca se
    /// entró. Los front-ends lo llaman al cerrar.
    pub fn leave_performance(&self) {
        let mut lock = locked(&self.lock);
        if lock.is_some() {
            // Si no se puede escribir, el PID queda viejo: el otro modo lo descarta al ver que el proceso no vive.
            let _ = modes::retire_performance(&self.paths);
            *lock = None;
        }
    }

    /// El programa se está cerrando: corta la espera de `--wait-pid` de [`Engine::enter_performance`] (que desde
    /// ese momento devuelve `Cancelled` sin escribir nada) y sale del modo. Los front-ends lo llaman al terminar.
    pub fn shut_down(&self) {
        self.closing.cancel();
        self.leave_performance();
    }

    /// Traspaso al modo Calidad (protocolo §3.5): lo arranca y deja todo listo para que quien llama termine el
    /// programa enseguida. Se niega con `GameRunning` si hay una partida abierta o preparándose.
    pub fn switch_to_quality(&self) -> Result<()> {
        if !locked(&self.slots).is_empty() {
            return Err(Error::new(ErrorCode::GameRunning, "Hay una partida abierta. Cerrá el juego antes de cambiar de modo."));
        }
        let target = modes::find_quality(&self.paths, &self.handover)?;
        let entered = locked(&self.lock).is_some();
        // Lo que había antes, para dejarlo igual si el traspaso falla (como controller.js:95-101 del otro lado):
        // quien abrió este modo a mano no tiene que quedar con `performance` anotado sin haberlo elegido.
        let before = if entered { modes::read_launch_mode(&self.paths)?.map(|file| file.preferred) } else { None };
        if entered {
            modes::set_preferred(&self.paths, LauncherMode::Quality)?;
        }
        if let Err(err) = modes::start_quality(&self.paths, &target, &[]) {
            if let Some(before) = before {
                let _ = modes::set_preferred(&self.paths, before);
            }
            return Err(err);
        }
        self.leave_performance();
        Ok(())
    }

    /// La ventana no se pudo crear (protocolo §3.3 paso 8): abre el modo Calidad con el aviso `--perf-failed` y
    /// sale de este modo. Quien llama termina el programa enseguida con código 3. No toca `preferred`: lo deja en
    /// Calidad el propio Electron al arrancar con `--quality`.
    ///
    /// Antes espera al Electron que hizo el traspaso (`--wait-pid`): mientras se cierra todavía tiene el candado de
    /// instancia única, y la copia nueva lo perdería y saldría sin mostrar el aviso.
    pub fn fall_back_to_quality(&self) -> Result<()> {
        let target = modes::find_quality(&self.paths, &self.handover)?;
        if let Some(pid) = self.handover.wait_pid {
            modes::wait_for_exit(pid, modes::WAIT_PID_TIMEOUT, &self.closing)?;
        }
        modes::start_quality(&self.paths, &target, &["--perf-failed"])?;
        self.leave_performance();
        Ok(())
    }

    // ----- Jugar --------------------------------------------------------------------------------------------

    /// Arma la línea de comandos de una instancia sin ejecutar ni escribir nada: no baja archivos, no extrae
    /// nativos, no pide el candado y no llama al ayudante de cuentas (con una cuenta de Microsoft usa un token de
    /// ejemplo). Para mostrarla se usa `LaunchPlan::redacted_args`.
    pub fn dry_run(&self, id: &str) -> Result<LaunchPlan> {
        self.prepare(id, None, &Events::none(), &CancelFlag::new()).map(|prepared| prepared.plan)
    }

    /// Lanza una instancia y bloquea hasta que el juego termina. Pasos: exclusión entre modos, instancia, cadena de
    /// versiones, archivos que falten, Java, memoria, cuenta, nativos, línea de comandos, proceso; al terminar
    /// registra la partida como lo hace Electron.
    ///
    /// - `events` recibe etapas, progreso de descargas, avisos, `Started`, el log y `Exited`.
    /// - `cancel` corta la preparación hasta el instante antes de ejecutar Java, incluida la espera del ayudante
    ///   de cuentas (no el juego ya abierto: para eso está [`Engine::stop`]).
    /// - La cuenta se resuelve primero, como en `instances:launch` (ipc.js:323): un fallo ahí (sin cuenta, sesión
    ///   vencida, ayudante) no es un arranque fallido. Un fallo posterior, antes de abrir el juego, sí suma uno
    ///   en las estadísticas (statsplus.js:274-277).
    /// - Si el modo Calidad abrió mientras este estaba abierto → `QualityRunning`, sin escribir nada.
    /// - Si Java no llega a ejecutarse se registra una partida con código -1, igual que launch.js:295-301.
    pub fn play(&self, id: &str, events: &Events, cancel: &CancelFlag) -> Result<ExitInfo> {
        let _slot = self.reserve(id)?;
        self.enter_performance()?;
        // Electron mira una sola vez, al arrancar, si este modo está abierto: acá se vuelve a mirar antes de cada
        // partida, porque con los dos abiertos sus estadísticas en memoria pisarían la que se registre.
        self.check_quality_closed()?;

        events.emit(Event::Stage(Stage::Account));
        let session = self.session(false, cancel)?;
        cancel.check()?;

        let prepared = match self.prepare(id, Some(session), events, cancel) {
            Ok(prepared) => prepared,
            Err(err) => {
                if err.code != ErrorCode::Cancelled {
                    self.record_or_warn(sessions::count_failed_launch(&self.paths), events);
                }
                return Err(err);
            }
        };

        events.emit(Event::Stage(Stage::Starting));
        // Última oportunidad de cancelar: pasado este punto el juego se abre y hay que pedirle que cierre.
        cancel.check()?;
        let launched_at = now_ms();
        let game = match process::spawn(&prepared.plan, prepared.priority, events) {
            Ok(game) => Arc::new(game),
            Err(err) => {
                let exit = ExitInfo::new(Some(-1), false, launched_at, now_ms());
                self.record_or_warn(sessions::record_session(&self.paths, &SessionRecord::from_exit(id, &exit)), events);
                return Err(err);
            }
        };
        // La línea de comandos lleva el token: se suelta (y se pone a cero) apenas Java arrancó.
        drop(prepared);
        locked(&self.slots).insert(id.to_string(), Slot::Running(Arc::clone(&game)));
        events.emit(Event::Started { pid: game.pid(), started_at: game.started_at() });

        let exit = game.wait()?;
        self.record_or_warn(sessions::record_session(&self.paths, &SessionRecord::from_exit(id, &exit)), events);
        events.emit(Event::Exited(exit));
        Ok(exit)
    }

    /// Pide cerrar el juego de una instancia. `force = false` es el cierre amable. Devuelve `false` si no está
    /// corriendo (o todavía se está preparando: eso se corta con el `CancelFlag` de [`Engine::play`]).
    pub fn stop(&self, id: &str, force: bool) -> bool {
        let game = match locked(&self.slots).get(id) {
            Some(Slot::Running(game)) => Arc::clone(game),
            _ => return false,
        };
        game.stop(force)
    }

    /// Ids de las instancias que este programa está preparando o tiene abiertas.
    pub fn running(&self) -> Vec<String> {
        let mut ids: Vec<String> = locked(&self.slots).keys().cloned().collect();
        ids.sort();
        ids
    }

    fn reserve(&self, id: &str) -> Result<SlotGuard<'_>> {
        let mut slots = locked(&self.slots);
        if slots.contains_key(id) {
            return Err(Error::new(ErrorCode::AlreadyRunning, "Esta instancia ya está en ejecución.").with_detail(id));
        }
        slots.insert(id.to_string(), Slot::Preparing);
        Ok(SlotGuard { engine: self, id: id.to_string() })
    }

    fn record_or_warn(&self, result: Result<()>, events: &Events) {
        if let Err(err) = result {
            events.emit(Event::Warning(format!("No se pudo registrar la partida en las estadísticas: {}", err.message)));
        }
    }

    /// Arma la línea de comandos. Con `session` (partida de verdad) antes repone archivos, extrae nativos y prepara
    /// la carpeta del juego; sin ella (`--dry-run`) no escribe nada, usa una sesión de ejemplo y da por hecho lo que
    /// esos pasos dejarían en disco.
    fn prepare(&self, id: &str, session: Option<GameSession>, events: &Events, cancel: &CancelFlag) -> Result<Prepared> {
        let dry_run = session.is_none();
        events.emit(Event::Stage(Stage::Resolving));
        let (instance, resolved) = self.resolve(id)?;
        let system = jvm::system_info()?;
        let settings = settings::load(&self.paths, system.total_mb())?;
        cancel.check()?;

        if !dry_run {
            prepare::ensure_version(&self.paths, &resolved, &settings.downloads, VerifyMode::Size, events, cancel)?;
        }

        events.emit(Event::Stage(Stage::Java));
        let java = java::pick(&self.paths, &instance, &resolved, &self.host)?;
        let memory = jvm::decide_memory(&instance, &settings, &system)?;
        if memory.low_free {
            events.emit(Event::Warning("Queda poca memoria libre para esta instancia. Si el juego va lento, cerrá otros programas.".into()));
        }

        let session = match session {
            Some(session) => session,
            None => self.session(true, cancel)?,
        };
        cancel.check()?;

        if !dry_run {
            events.emit(Event::Stage(Stage::Natives));
            prepare::extract_natives(&self.paths, &resolved)?;
            prepare::prepare_game_dir(&self.paths, &resolved, &instance.dir)?;
        }

        // Mismas precedencias que game.js:198-213.
        let window = if instance.window.custom { instance.window.as_settings() } else { settings.window };
        let user_jvm_args = [settings.jvm_args.as_str(), instance.java.args.as_str()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
        let jvm_preset = instance.java.preset.as_deref().filter(|preset| !preset.is_empty()).unwrap_or(&settings.jvm_preset);
        let launcher_version = self.launcher_version();
        let plan = launch::build_plan(&LaunchRequest {
            paths: &self.paths,
            host: &self.host,
            system,
            instance: &instance,
            resolved: &resolved,
            session: &session,
            java: &java,
            memory: memory.memory,
            jvm_preset,
            user_jvm_args: &user_jvm_args,
            window,
            launcher_version: &launcher_version,
            assume_prepared: dry_run,
        })?;
        Ok(Prepared { plan, priority: settings.priority })
    }

    /// La instancia y su cadena de versiones ya unida. `NeedsQuality` si hay que instalarla o repararla en el modo
    /// Calidad.
    fn resolve(&self, id: &str) -> Result<(Instance, ResolvedVersion)> {
        let instance = instances::load(&self.paths, id)?;
        if let Playability::NeedsQuality(reason) = instances::playability(&self.paths, &instance) {
            return Err(Error::new(ErrorCode::NeedsQuality, reason.message()).with_detail(id));
        }
        let version_id = instance.version_id.clone().unwrap_or_default();
        let resolved = versions::resolve_local(&self.paths, &version_id, &self.host)?;
        Ok((instance, resolved))
    }

    /// `${launcher_version}`: la versión del launcher de Electron que anotó `launchmode.json` (así el argumento
    /// coincide con el del modo Calidad, que pasa `app.getVersion()`); si el archivo falta o no la trae, la del
    /// launcher con el que se compiló este binario ([`crate::LAUNCHER_VERSION`]). Sin ninguna de las dos queda
    /// vacía y `launch` pone el `1.0.0` de launch.js:179.
    fn launcher_version(&self) -> String {
        let noted = modes::read_launch_mode(&self.paths).ok().flatten().and_then(|file| file.quality.version);
        noted.or_else(|| crate::LAUNCHER_VERSION.map(str::to_string)).unwrap_or_default()
    }

    /// Sesión de la cuenta activa. Las cuentas sin conexión se arman solas; las de Microsoft salen del ayudante del
    /// modo Calidad, de a una llamada por vez, y se reutilizan mientras les queden más de 10 minutos. `cancel`
    /// corta la espera del ayudante.
    fn session(&self, dry_run: bool, cancel: &CancelFlag) -> Result<GameSession> {
        let view = accounts::load(&self.paths)?;
        let account = view.active_account().ok_or_else(|| Error::new(ErrorCode::NoAccount, "No hay ninguna cuenta. Agregá una en el modo Calidad."))?;
        if account.kind == AccountKind::Offline {
            return accounts::offline_session(&view, account);
        }
        if dry_run {
            return Ok(GameSession {
                kind: AccountKind::Msa,
                account_id: account.id.clone(),
                name: account.name.clone(),
                uuid: account.uuid.clone(),
                access_token: Secret::new(DRY_RUN_TOKEN),
                client_id: view.client_id.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| "0".into()),
                xuid: account.xuid.clone().filter(|x| !x.is_empty()).unwrap_or_else(|| "0".into()),
                expires_at: account.expires_at,
            });
        }
        if let AccountState::NeedsQuality(_) = account.state {
            return Err(Error::new(ErrorCode::SessionExpired, "La cuenta de Microsoft necesita iniciar sesión de nuevo. Abrí el modo Calidad."));
        }

        let mut cached = locked(&self.session);
        if let Some(session) = cached.as_ref().filter(|s| s.account_id == account.id && s.is_fresh(now_ms())) {
            return Ok(session.clone());
        }
        if !modes::helper_available(&self.paths)? {
            return Err(Error::new(
                ErrorCode::HelperUnavailable,
                "Para jugar con una cuenta de Microsoft hace falta abrir una vez un modo Calidad que ya traiga el modo Rendimiento.",
            ));
        }
        let quality = modes::find_quality(&self.paths, &self.handover)?;
        let session = accounts::helper_session(&self.paths, &quality, &account.id, cancel)?;
        *cached = Some(session.clone());
        Ok(session)
    }

    // ----- Diagnóstico --------------------------------------------------------------------------------------

    /// Cuántos archivos necesita una instancia y cuántos faltan, con el mismo chequeo barato que se hace al jugar
    /// (existencia y tamaño). Solo lee. Falla con los mismos errores que [`Engine::play`] si falta algo que no se
    /// puede bajar (`LibraryMissing`, `ClientJarMissing`) o la instancia no se puede lanzar acá.
    pub fn check_files(&self, id: &str) -> Result<FileCheck> {
        let (_, resolved) = self.resolve(id)?;
        self.check_resolved(&resolved)
    }

    fn check_resolved(&self, resolved: &ResolvedVersion) -> Result<FileCheck> {
        let mut items = prepare::version_items(&self.paths, resolved)?;
        let assets_listed = match prepare::asset_items(&self.paths, resolved) {
            Ok(objects) => {
                items.extend(objects);
                true
            }
            // Sin el índice en disco no se sabe qué objetos hacen falta: el índice ya cuenta como faltante.
            Err(err) if err.code == ErrorCode::NotFound => false,
            Err(err) => return Err(err),
        };
        let missing = files::missing(&items, VerifyMode::Size)?.len();
        let optional_missing = files::missing(&prepare::optional_items(resolved), VerifyMode::Size)?.len();
        Ok(FileCheck { total: items.len(), missing, assets_listed, optional_missing })
    }

    /// Revisión de solo lectura para `venus doctor`: carpeta de datos, equipo, ajustes, cuentas, Java, el estado del
    /// protocolo entre modos y, por instancia, el Java que usaría y los archivos que faltan. Con `only` se revisa
    /// esa sola instancia; sin él, todas. No muestra nombres de cuentas ni ningún secreto.
    pub fn doctor(&self, only: Option<&str>) -> Vec<DoctorCheck> {
        let root = self.paths.root();
        let missing: Vec<&str> = DATA_DIRS.iter().copied().filter(|dir| !root.join(dir).is_dir()).collect();
        let all = self.instances();
        let ready = all.iter().filter(|i| self.playability(i) == Playability::Ready).count();
        let system = jvm::system_info();

        let mut checks = vec![
            DoctorCheck::new("Carpeta de datos", if root.is_dir() { DoctorStatus::Ok } else { DoctorStatus::Failed }, display_path(root)),
            if missing.is_empty() {
                DoctorCheck::new("Subcarpetas", DoctorStatus::Ok, format!("las {} están", DATA_DIRS.len()))
            } else {
                // Las crea el modo Rendimiento al entrar con permiso de escritura.
                DoctorCheck::new("Subcarpetas", DoctorStatus::Warning, format!("faltan: {}", missing.join(", ")))
            },
            DoctorCheck::new("Equipo", DoctorStatus::Ok, format!("{} {} (versión {})", self.host.os_name, self.host.arch, self.host.os_version)),
            DoctorCheck::new(
                "Instancias",
                if all.is_empty() { DoctorStatus::Warning } else { DoctorStatus::Ok },
                format!("{} en total, {} listas para jugar acá", all.len(), ready),
            ),
        ];
        checks.push(DoctorCheck::from_result(
            "Memoria y procesadores",
            system.clone().map(|s| format!("{:.0} MB en total, {} libres, {} hilos", s.total_mb(), s.free_mb().map_or("?".to_string(), |f| format!("{f:.0} MB")), s.cpus)),
        ));
        checks.push(DoctorCheck::from_result(
            "Ajustes",
            system.and_then(|s| settings::load(&self.paths, s.total_mb())).map(|s| format!("memoria {}-{} MB ({:?}), preset de JVM «{}»", s.memory.min, s.memory.max, s.memory_mode, s.jvm_preset)),
        ));
        checks.push(DoctorCheck::from_status(
            "Cuentas",
            self.accounts().map(|view| match view.active_account() {
                Some(active) => {
                    let kind = match active.kind {
                        AccountKind::Msa => "de Microsoft",
                        AccountKind::Offline => "sin conexión",
                    };
                    match active.state {
                        AccountState::Ready => (DoctorStatus::Ok, format!("{} en total; la activa es {kind} y está lista", view.accounts.len())),
                        AccountState::NeedsQuality(_) => {
                            (DoctorStatus::Failed, format!("{} en total; la activa es {kind} y necesita iniciar sesión en el modo Calidad", view.accounts.len()))
                        }
                    }
                }
                None => (DoctorStatus::Failed, "no hay cuentas: agregá una en el modo Calidad".to_string()),
            }),
        ));
        checks.push(DoctorCheck::from_status(
            "Java instalado",
            java::installed_runtimes(&self.paths).map(|list| {
                if list.is_empty() {
                    (DoctorStatus::Warning, "ningún runtime en runtime/".to_string())
                } else {
                    (DoctorStatus::Ok, list.iter().map(|j| format!("{} (Java {})", j.component.as_deref().unwrap_or("?"), j.major.map_or("?".to_string(), |m| m.to_string()))).collect::<Vec<_>>().join(", "))
                }
            }),
        ));
        checks.push(DoctorCheck::from_status(
            "Modo Calidad",
            self.quality_status().map(|status| match status {
                QualityStatus::NotRunning => (DoctorStatus::Ok, "cerrado".to_string()),
                QualityStatus::Running { pid } => (DoctorStatus::Warning, format!("abierto (pid {pid}): mientras tanto el modo Rendimiento no puede jugar ni escribir")),
            }),
        ));
        checks.push(DoctorCheck::from_status(
            "launchmode.json",
            modes::read_launch_mode(&self.paths).map(|file| match file {
                Some(file) => (
                    if file.protocol > crate::model::PROTOCOL_VERSION { DoctorStatus::Warning } else { DoctorStatus::Ok },
                    format!(
                        "protocolo {}, modo preferido {}, modo Calidad {}, ayudante de cuentas {}{}",
                        file.protocol,
                        file.preferred.as_str(),
                        file.quality.version.as_deref().unwrap_or("sin versión anotada"),
                        if file.quality.has_capability(CAP_AUTH_HELPER) { "disponible" } else { "no disponible" },
                        if file.handover_pending { ", traspaso sin confirmar" } else { "" },
                    ),
                ),
                None => (DoctorStatus::Warning, "no existe: el modo Calidad instalado todavía no conoce el modo Rendimiento".to_string()),
            }),
        ));
        checks.push(match modes::find_quality(&self.paths, &self.handover) {
            Ok(target) => DoctorCheck::new("Ejecutable del modo Calidad", DoctorStatus::Ok, display_path(&target.exec)),
            // Sin él se puede jugar con cuentas sin conexión; faltan el cambio de modo y las cuentas de Microsoft.
            Err(err) if err.code == ErrorCode::QualityNotFound => DoctorCheck::new("Ejecutable del modo Calidad", DoctorStatus::Warning, "no se encontró: no se puede cambiar de modo ni jugar con cuentas de Microsoft"),
            Err(err) => DoctorCheck::from_result("Ejecutable del modo Calidad", Err(err)),
        });

        match only {
            Some(id) => checks.push(self.doctor_instance(id)),
            None => checks.extend(all.iter().map(|instance| self.doctor_instance(&instance.id))),
        }
        checks
    }

    /// Línea de `doctor` de una instancia: el Java con el que se lanzaría y los archivos que faltan.
    fn doctor_instance(&self, id: &str) -> DoctorCheck {
        let name = format!("Instancia {id}");
        let report = self.resolve(id).and_then(|(instance, resolved)| {
            let java = java::pick(&self.paths, &instance, &resolved, &self.host)?;
            let files = self.check_resolved(&resolved)?;
            let java_text = format!("Java {}", java.major.map_or("de versión desconocida".to_string(), |major| major.to_string()));
            let assets_note = if files.assets_listed { "" } else { " (sin contar los recursos: falta su índice)" };
            let optional_note = match files.optional_missing {
                0 => String::new(),
                count => format!("; además faltan {count} archivos nativos opcionales, que no impiden jugar"),
            };
            Ok(match files.missing {
                0 => (DoctorStatus::Ok, format!("{java_text}; {} archivos, no falta ninguno{assets_note}{optional_note}", files.total)),
                missing => (DoctorStatus::Warning, format!("{java_text}; faltan {missing} de {} archivos{assets_note}: se bajan al jugar{optional_note}", files.total)),
            })
        });
        match report {
            // No es una falla del equipo: esa instancia se instala o repara desde el otro modo.
            Err(err) if err.code == ErrorCode::NeedsQuality => DoctorCheck::new(&name, DoctorStatus::Warning, err.message),
            other => DoctorCheck::from_status(&name, other),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.leave_performance();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use serde_json::json;

    fn engine_on(tmp: &TempDir) -> Engine {
        Engine::with_paths(Paths::new(tmp.path()), HandoverArgs::default())
    }

    #[test]
    fn reads_instances_without_touching_the_folder() {
        let tmp = TempDir::new("engine-lectura");
        let engine = engine_on(&tmp);
        assert!(engine.instances().is_empty());
        assert!(std::fs::read_dir(tmp.path()).unwrap().next().is_none(), "abrir y listar no crea nada");

        let meta = engine.paths().instance_meta("vanilla-1.21");
        crate::jsonio::write(&meta, &json!({"name": "Vanilla", "loader": "vanilla", "mcVersion": "1.21", "versionId": "1.21", "installed": true})).unwrap();
        let list = engine.instances();
        assert_eq!(list.len(), 1);
        assert_eq!(engine.instance("vanilla-1.21").unwrap().name, "Vanilla");
        assert_ne!(engine.playability(&list[0]), Playability::Ready, "falta el JSON de la versión");
        assert_eq!(engine.instance("otra").unwrap_err().code, ErrorCode::InstanceNotFound);
    }

    #[test]
    fn one_slot_per_instance() {
        let tmp = TempDir::new("engine-slots");
        let engine = engine_on(&tmp);
        let first = engine.reserve("a").unwrap();
        assert_eq!(engine.reserve("a").err().map(|e| e.code), Some(ErrorCode::AlreadyRunning));
        assert_eq!(engine.running(), vec!["a"]);
        assert!(!engine.stop("a", true), "todavía no hay proceso que cerrar");
        assert_eq!(engine.switch_to_quality().unwrap_err().code, ErrorCode::GameRunning);
        let _second = engine.reserve("b").unwrap();
        drop(first);
        assert_eq!(engine.running(), vec!["b"]);
        assert!(engine.reserve("a").is_ok());
    }

    #[test]
    fn doctor_never_fails() {
        let tmp = TempDir::new("engine-doctor");
        let engine = engine_on(&tmp);
        let checks = engine.doctor(None);
        assert!(checks.iter().any(|c| c.name == "Carpeta de datos" && c.status == DoctorStatus::Ok));
        assert!(checks.iter().any(|c| c.name == "Subcarpetas" && c.status == DoctorStatus::Warning));
        assert!(checks.iter().any(|c| c.name == "Cuentas" && c.status == DoctorStatus::Failed), "sin cuentas no se puede jugar");
        let one = engine.doctor(Some("no-existe"));
        assert!(one.iter().any(|c| c.name == "Instancia no-existe" && c.status == DoctorStatus::Failed));
    }

    #[test]
    fn mark_ready_writes_only_after_entering() {
        let tmp = TempDir::new("engine-listo");
        let engine = engine_on(&tmp);
        engine.mark_ready().unwrap();
        assert!(!engine.paths().data(modes::LAUNCHMODE_FILE).exists(), "sin el candado no se anota nada");

        engine.enter_performance().unwrap();
        engine.mark_ready().unwrap();
        let noted: serde_json::Value = crate::jsonio::read(&engine.paths().data(modes::LAUNCHMODE_FILE)).unwrap();
        assert_eq!(noted["performance"]["pid"], std::process::id());
        assert!(noted["performance"]["readyAt"].is_number());
    }

    /// Con un guion de `sh` en el lugar de Electron: recibe el aviso de que la ventana no abrió y nada se escribe.
    #[cfg(unix)]
    #[test]
    fn a_window_that_cannot_open_falls_back_to_quality() {
        let tmp = TempDir::new("engine-sin-ventana");
        let script = tmp.path().join("falso-electron.sh");
        let report = tmp.path().join("informe.txt");
        std::fs::write(&script, "out=\"$1\"; shift\nprintf '%s\\n' \"$@\" > \"$out.tmp\"\nmv \"$out.tmp\" \"$out\"\n").unwrap();
        let root = tmp.path().join("datos");
        let handover = HandoverArgs { quality_exec: Some("/bin/sh".into()), quality_args: vec![script.to_string_lossy().into_owned(), report.to_string_lossy().into_owned()], ..HandoverArgs::default() };
        let engine = Engine::with_paths(Paths::new(&root), handover);
        engine.fall_back_to_quality().unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !report.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let text = std::fs::read_to_string(&report).expect("el proceso lanzado no dejó su informe");
        assert_eq!(text.lines().collect::<Vec<_>>(), ["--quality", &*format!("--wait-pid={}", std::process::id()), "--perf-failed"]);
        assert!(!root.exists(), "sin haber entrado al modo no se crea ni se escribe nada");

        let nowhere = Engine::with_paths(Paths::new(&root), HandoverArgs::default());
        assert_eq!(nowhere.fall_back_to_quality().unwrap_err().code, ErrorCode::QualityNotFound);

        // Con `--wait-pid`: primero espera a que el Electron que hizo el traspaso termine de cerrarse (todavía tiene
        // el candado de instancia única y la copia nueva saldría sin mostrar el aviso).
        let mut closing = std::process::Command::new("/bin/sh").args(["-c", "sleep 0.6"]).spawn().unwrap();
        let closing_pid = closing.id();
        let reaper = std::thread::spawn(move || closing.wait());
        std::fs::remove_file(&report).unwrap();
        let handover = HandoverArgs {
            quality_exec: Some("/bin/sh".into()),
            quality_args: vec![script.to_string_lossy().into_owned(), report.to_string_lossy().into_owned()],
            wait_pid: Some(closing_pid),
            ..HandoverArgs::default()
        };
        let started = std::time::Instant::now();
        Engine::with_paths(Paths::new(&root), handover).fall_back_to_quality().unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(400), "no esperó al proceso de --wait-pid: {:?}", started.elapsed());
        assert!(!crate::osproc::pid_alive(closing_pid), "arrancó el modo Calidad con el otro todavía abierto");
        reaper.join().unwrap().unwrap();
    }

    /// Partidas completas contra un Java de mentira (un script): preparación, proceso, registro y exclusión entre
    /// modos, sin Minecraft de por medio.
    #[cfg(unix)]
    mod play {
        use super::*;
        use crate::jsonio;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;
        use std::sync::Mutex;

        const ID: &str = "prueba";

        /// Carpeta de datos mínima: una versión sin librerías ni assets, su jar, una instancia que usa `script`
        /// como Java y una cuenta sin conexión.
        fn fixture(tmp: &TempDir, script: &str) -> Engine {
            let engine = engine_on(tmp);
            let paths = engine.paths();
            let java = tmp.path().join("java-falso");
            std::fs::write(&java, format!("#!/bin/sh\nif [ \"$1\" = \"-version\" ]; then echo 'openjdk version \"21.0.2\"' >&2; exit 0; fi\n{script}\n")).unwrap();
            std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();

            jsonio::write(&paths.version_json("v1"), &json!({"id": "v1", "type": "release", "mainClass": "juego.Main", "minecraftArguments": "--username ${auth_player_name}", "libraries": []})).unwrap();
            std::fs::write(paths.version_jar("v1"), b"jar").unwrap();
            jsonio::write(
                &paths.instance_meta(ID),
                &json!({"name": "Prueba", "loader": "vanilla", "mcVersion": "1.0", "versionId": "v1", "installed": true, "playtime": 1000, "launches": 4,
                    "memory": {"override": true, "min": 512, "max": 1024}, "java": {"path": java.to_string_lossy(), "args": "", "preset": "none"}}),
            )
            .unwrap();
            jsonio::write(&paths.data("accounts.json"), &json!({"selected": "offline-1", "accounts": [{"id": "offline-1", "type": "offline", "name": "Jugador", "uuid": "00000000000000000000000000000001"}]})).unwrap();
            engine
        }

        fn read(engine: &Engine, name: &str) -> serde_json::Value {
            jsonio::read(&engine.paths().data(name)).unwrap()
        }

        fn collect() -> (Events, Arc<Mutex<Vec<Event>>>) {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&seen);
            (Events::new(move |event| sink.lock().unwrap().push(event)), seen)
        }

        #[test]
        fn a_game_that_exits_with_an_error_is_recorded_like_electron_does() {
            let tmp = TempDir::new("engine-partida");
            let engine = fixture(&tmp, "case \" $* \" in *\" -Xmx1024M \"*) echo \"hola desde $PWD\";; esac\nexit 3");
            let (events, seen) = collect();

            let exit = engine.play(ID, &events, &CancelFlag::new()).unwrap();
            assert_eq!((exit.code, exit.killed, exit.crashed), (Some(3), false, true));
            assert!(engine.running().is_empty(), "al terminar se libera el lugar de la instancia");

            let seen = seen.lock().unwrap();
            let game_dir = engine.paths().instance(ID);
            let expected_line = format!("hola desde {}", game_dir.display());
            assert!(seen.iter().any(|e| matches!(e, Event::Log(line) if line.text.contains(&expected_line))), "recibe la memoria pedida y corre en la carpeta de la instancia: {seen:?}");
            assert!(seen.iter().any(|e| matches!(e, Event::Started { .. })));
            assert!(matches!(seen.last(), Some(Event::Exited(last)) if *last == exit), "Exited es el último evento");

            // Registro: instancia y estadísticas, como game.js:241-256.
            let instance = engine.instance(ID).unwrap();
            assert_eq!(instance.launches, 5);
            assert_eq!(instance.last_played, exit.ended_at);
            assert_eq!(instance.playtime, 1000 + (exit.ended_at - exit.started_at));
            let stats = read(&engine, sessions::STATS_FILE);
            let session = &stats["sessions"][0];
            assert_eq!(session["instanceId"], ID);
            assert_eq!(session["crashed"], true);
            assert_eq!(session["code"], 3);
            assert!(session.get("killed").is_none());

            // Exclusión entre modos: el candado quedó tomado y anotado; al salir se retira el PID.
            assert_eq!(read(&engine, "launchmode.json")["performance"]["pid"], std::process::id());
            for sub in ["java", "jna", "lwjgl", "netty"] {
                assert!(engine.paths().natives("v1").join(sub).is_dir());
            }
            engine.leave_performance();
            assert!(read(&engine, "launchmode.json")["performance"]["pid"].is_null());
        }

        #[test]
        fn stop_closes_the_game_and_the_session_counts_as_closed_by_the_launcher() {
            let tmp = TempDir::new("engine-detener");
            let engine = fixture(&tmp, "exec sleep 30");
            let (started_tx, started_rx) = mpsc::channel();
            let started_tx = Mutex::new(started_tx);
            let events = Events::new(move |event| {
                if matches!(event, Event::Started { .. }) {
                    let _ = started_tx.lock().unwrap().send(());
                }
            });

            let engine = &engine;
            let exit = std::thread::scope(|scope| {
                scope.spawn(move || {
                    started_rx.recv().unwrap();
                    assert_eq!(engine.running(), vec![ID]);
                    assert_eq!(engine.switch_to_quality().unwrap_err().code, ErrorCode::GameRunning);
                    assert_eq!(engine.play(ID, &Events::none(), &CancelFlag::new()).unwrap_err().code, ErrorCode::AlreadyRunning);
                    assert!(engine.stop(ID, false));
                });
                engine.play(ID, &events, &CancelFlag::new()).unwrap()
            });
            assert!(exit.killed && !exit.crashed, "cerrado por el launcher no es un crash: {exit:?}");
            assert!(!engine.stop(ID, true), "ya no hay nada que cerrar");

            let stats = read(engine, sessions::STATS_FILE);
            assert_eq!(stats["sessions"].as_array().unwrap().len(), 1);
            assert_eq!(stats["sessions"][0]["killed"], true);
            assert_eq!(stats["sessions"][0]["crashed"], false);
        }

        #[test]
        fn failures_before_and_at_spawn_are_counted_like_electron_does() {
            let tmp = TempDir::new("engine-fallas");
            let engine = fixture(&tmp, "exit 0");

            // Cancelado: no cuenta como arranque fallido.
            let cancelled = CancelFlag::new();
            cancelled.cancel();
            assert_eq!(engine.play(ID, &Events::none(), &cancelled).unwrap_err().code, ErrorCode::Cancelled);
            assert!(!engine.paths().data(sessions::STATS_FILE).exists());

            // Sin cuentas: Electron pide la cuenta antes de `game.start` (ipc.js:323), así que no es un arranque
            // fallido y las estadísticas no cambian.
            let accounts_file = engine.paths().data("accounts.json");
            let accounts_backup = std::fs::read(&accounts_file).unwrap();
            jsonio::write(&accounts_file, &json!({"accounts": []})).unwrap();
            for _ in 0..3 {
                assert_eq!(engine.play(ID, &Events::none(), &CancelFlag::new()).unwrap_err().code, ErrorCode::NoAccount);
            }
            assert!(!engine.paths().data(sessions::STATS_FILE).exists(), "un fallo de la cuenta no suma arranques fallidos");
            std::fs::write(&accounts_file, accounts_backup).unwrap();

            // Con la cuenta resuelta, un fallo de la preparación (falta el .jar y no hay de dónde bajarlo) sí suma.
            let jar = engine.paths().version_jar("v1");
            std::fs::remove_file(&jar).unwrap();
            assert_eq!(engine.play(ID, &Events::none(), &CancelFlag::new()).unwrap_err().code, ErrorCode::ClientJarMissing);
            assert_eq!(read(&engine, sessions::STATS_FILE)["counters"]["failedLaunches"], 1);
            assert_eq!(engine.instance(ID).unwrap().launches, 4, "la instancia no se toca");
            std::fs::write(&jar, b"jar").unwrap();

            // Java que no se puede ejecutar: partida con código -1, como launch.js:295-301.
            let java = tmp.path().join("java-falso");
            std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(engine.play(ID, &Events::none(), &CancelFlag::new()).unwrap_err().code, ErrorCode::Spawn);
            let stats = read(&engine, sessions::STATS_FILE);
            assert_eq!(stats["sessions"][0]["code"], -1);
            assert_eq!(stats["sessions"][0]["crashed"], true);
            assert_eq!(stats["counters"]["failedLaunches"], 1, "un fallo al ejecutar Java no suma otro arranque fallido");
            assert_eq!(engine.instance(ID).unwrap().launches, 5);
            assert!(engine.running().is_empty());
        }

        /// Un proceso vivo que se llama como Electron (`/proc/<pid>/comm` = `venus-launcher`): una copia de `sleep`.
        struct FakeElectron(std::process::Child);

        impl FakeElectron {
            fn start(tmp: &TempDir) -> FakeElectron {
                let exe = tmp.path().join("venus-launcher");
                std::fs::copy("/bin/sleep", &exe).unwrap();
                // Otra prueba puede estar lanzando un proceso justo ahora y heredar un instante el archivo recién
                // escrito: mientras lo tenga abierto, ejecutarlo da "Text file busy".
                for _ in 0..200 {
                    match std::process::Command::new(&exe).arg("60").spawn() {
                        Ok(child) => return FakeElectron(child),
                        Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(err) => panic!("no se pudo lanzar el Electron de mentira: {err}"),
                    }
                }
                panic!("el Electron de mentira siguió ocupado");
            }

            fn announce(&self, engine: &Engine) {
                jsonio::patch(&engine.paths().data(modes::LAUNCHMODE_FILE), |root| {
                    if !root.is_object() {
                        *root = json!({});
                    }
                    root["quality"] = json!({"pid": self.0.id(), "version": "9.9.9"});
                    Ok(true)
                })
                .unwrap();
            }
        }

        impl Drop for FakeElectron {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        /// Electron mira si este modo está abierto una sola vez, al arrancar. Si igual quedó abierto, acá no se
        /// juega: sus estadísticas en memoria pisarían la partida.
        #[test]
        fn play_looks_again_for_quality_mode_and_writes_nothing() {
            let tmp = TempDir::new("engine-exclusion");
            let engine = fixture(&tmp, "exit 0");
            engine.enter_performance().unwrap();
            let electron = FakeElectron::start(&tmp);
            electron.announce(&engine);
            assert!(matches!(engine.quality_status().unwrap(), QualityStatus::Running { .. }));

            let err = engine.play(ID, &Events::none(), &CancelFlag::new()).unwrap_err();
            assert_eq!(err.code, ErrorCode::QualityRunning);
            assert_eq!(engine.instance(ID).unwrap().launches, 4, "no se lanzó nada");
            assert!(!engine.paths().data(sessions::STATS_FILE).exists(), "ni se tocaron las estadísticas");
            assert!(engine.running().is_empty());

            drop(electron);
            assert_eq!(engine.play(ID, &Events::none(), &CancelFlag::new()).unwrap().code, Some(0), "cerrado el modo Calidad se puede jugar");
        }

        /// Con el modo Calidad abierto no se entra: no queda el candado tomado ni un PID propio anotado.
        #[test]
        fn entering_with_quality_mode_open_leaves_no_trace() {
            let tmp = TempDir::new("engine-entrada-bloqueada");
            let engine = fixture(&tmp, "exit 0");
            let electron = FakeElectron::start(&tmp);
            electron.announce(&engine);

            assert_eq!(engine.enter_performance().unwrap_err().code, ErrorCode::QualityRunning);
            assert!(read(&engine, "launchmode.json").get("performance").is_none(), "sin anotarse");
            assert_eq!(modes::lock_owner(engine.paths()), None, "sin el candado");
            assert_eq!(engine.play(ID, &Events::none(), &CancelFlag::new()).unwrap_err().code, ErrorCode::QualityRunning);

            drop(electron);
            engine.enter_performance().unwrap();
            assert_eq!(modes::lock_owner(engine.paths()), Some(std::process::id()));
        }

        /// Cancelar cuando ya dice "Abriendo el juego…" todavía llega a tiempo: Java no se ejecuta y no queda
        /// nada registrado.
        #[test]
        fn cancelling_right_before_the_game_starts_still_cancels() {
            let tmp = TempDir::new("engine-cancelar-tarde");
            let marker = tmp.path().join("java-se-ejecuto");
            let engine = fixture(&tmp, &format!("touch '{}'\nexit 0", marker.display()));
            let cancel = CancelFlag::new();
            let trigger = cancel.clone();
            let events = Events::new(move |event| {
                if matches!(event, Event::Stage(Stage::Starting)) {
                    trigger.cancel();
                }
            });

            assert_eq!(engine.play(ID, &events, &cancel).unwrap_err().code, ErrorCode::Cancelled);
            assert!(!marker.exists(), "el juego no llegó a abrirse");
            assert!(!engine.paths().data(sessions::STATS_FILE).exists(), "ni partida ni arranque fallido");
            assert_eq!(engine.instance(ID).unwrap().launches, 4);
            assert!(engine.running().is_empty());
        }

        /// Cerrar el programa mientras espera al modo Calidad que hizo el traspaso (`--wait-pid`, hasta 60 s) no
        /// espera ese plazo, y lo que quedaba por hacer (carpetas, candado, launchmode.json) no se hace.
        #[test]
        fn shutting_down_does_not_wait_for_the_handover() {
            let tmp = TempDir::new("engine-cierre");
            let root = tmp.path().join("datos");
            // El proceso de estas pruebas hace de Electron que nunca termina de cerrarse.
            let handover = HandoverArgs { wait_pid: Some(std::process::id()), ..HandoverArgs::default() };
            let engine = Engine::with_paths(Paths::new(&root), handover);
            let started = std::time::Instant::now();
            let entered = std::thread::scope(|scope| {
                let waiting = scope.spawn(|| engine.enter_performance());
                std::thread::sleep(std::time::Duration::from_millis(300));
                engine.shut_down();
                waiting.join().unwrap()
            });
            assert_eq!(entered.unwrap_err().code, ErrorCode::Cancelled);
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
            assert!(!root.exists(), "un programa que ya se cerró no crea carpetas ni se anota");
            assert_eq!(engine.enter_performance().unwrap_err().code, ErrorCode::Cancelled, "ya no se vuelve a entrar");
        }

        /// Si el modo Calidad no arranca, `preferred` queda como estaba: quien abrió este modo a mano no termina
        /// con `performance` anotado sin haberlo elegido.
        #[test]
        fn a_failed_switch_leaves_the_preferred_mode_as_it_was() {
            let tmp = TempDir::new("engine-traspaso-fallido");
            let broken = tmp.path().join("calidad-roto");
            std::fs::write(&broken, "no es un ejecutable").unwrap();
            let handover = HandoverArgs { quality_exec: Some(broken), ..HandoverArgs::default() };
            let engine = Engine::with_paths(Paths::new(tmp.path()), handover);
            engine.enter_performance().unwrap();
            let preferred = |engine: &Engine| read(engine, "launchmode.json").get("preferred").cloned();
            assert_eq!(preferred(&engine), None);

            assert_eq!(engine.switch_to_quality().unwrap_err().code, ErrorCode::Spawn);
            assert_eq!(preferred(&engine), Some(json!("quality")), "ausente equivale a quality: no pasa a performance");

            modes::set_preferred(engine.paths(), LauncherMode::Performance).unwrap();
            assert_eq!(engine.switch_to_quality().unwrap_err().code, ErrorCode::Spawn);
            assert_eq!(preferred(&engine), Some(json!("performance")), "quien había elegido Rendimiento lo conserva");
            assert_eq!(read(&engine, "launchmode.json")["performance"]["pid"], std::process::id(), "y este modo sigue abierto");
        }

        /// `${launcher_version}`: la que anotó Electron y, sin launchmode.json, la del launcher con el que se
        /// compiló este binario (nunca la versión de este crate).
        #[test]
        fn launcher_version_never_falls_back_to_the_crate_version() {
            let tmp = TempDir::new("engine-version");
            let engine = fixture(&tmp, "exit 0");
            let built_with = crate::LAUNCHER_VERSION.expect("build.rs lee la versión del package.json del launcher");
            assert_ne!(built_with, crate::VERSION);
            assert_eq!(engine.launcher_version(), built_with, "sin launchmode.json");
            let plan = engine.dry_run(ID).unwrap();
            assert!(plan.args.contains(&format!("-Dminecraft.launcher.version={built_with}")), "{:?}", plan.redacted_args());

            jsonio::write(&engine.paths().data(modes::LAUNCHMODE_FILE), &json!({"protocol": 1, "quality": {"exec": "/x", "pid": null}})).unwrap();
            assert_eq!(engine.launcher_version(), built_with, "con el archivo pero sin `quality.version`");
            jsonio::write(&engine.paths().data(modes::LAUNCHMODE_FILE), &json!({"protocol": 1, "quality": {"version": "7.0.0-beta"}})).unwrap();
            assert_eq!(engine.launcher_version(), "7.0.0-beta");
            std::fs::write(engine.paths().data(modes::LAUNCHMODE_FILE), "{ roto").unwrap();
            assert_eq!(engine.launcher_version(), built_with, "con el archivo ilegible");
        }

        #[test]
        fn check_files_counts_what_is_missing() {
            let tmp = TempDir::new("engine-archivos");
            let engine = fixture(&tmp, "exit 0");
            // El jar no tiene de dónde bajarse y está: no entra en la lista.
            assert_eq!(engine.check_files(ID).unwrap(), FileCheck { total: 0, missing: 0, assets_listed: true, optional_missing: 0 });
            let line = engine.doctor(Some(ID)).pop().unwrap();
            assert_eq!((line.name.as_str(), line.status), ("Instancia prueba", DoctorStatus::Ok));
            assert!(line.detail.starts_with("Java 21; 0 archivos"), "{}", line.detail);

            // Una librería con URL que no está en disco se cuenta como faltante; el índice de assets también.
            jsonio::write(
                &engine.paths().version_json("v1"),
                &json!({"id": "v1", "type": "release", "mainClass": "juego.Main", "minecraftArguments": "", "assetIndex": {"id": "5", "url": "http://127.0.0.1:9/5.json", "sha1": "", "size": 10},
                    "libraries": [{"name": "a:b:1", "downloads": {"artifact": {"path": "a/b/1/b-1.jar", "url": "http://127.0.0.1:9/b-1.jar", "sha1": "", "size": 5}}}]}),
            )
            .unwrap();
            assert_eq!(engine.check_files(ID).unwrap(), FileCheck { total: 2, missing: 2, assets_listed: false, optional_missing: 0 });
            assert_eq!(engine.doctor(Some(ID)).pop().unwrap().status, DoctorStatus::Warning);
            assert_eq!(engine.check_files("otra").unwrap_err().code, ErrorCode::InstanceNotFound);
        }
    }
}
