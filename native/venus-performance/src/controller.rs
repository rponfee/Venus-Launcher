//! Lo que la ventana le pide al núcleo: entrar al modo, jugar, detener, cerrar y pasar al modo Calidad.
//! No usa tipos de Slint: el trabajo largo corre en hilos propios y avisa a la ventana con [`Update`].

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;

use venus_core::model::AfterLaunch;
use venus_core::{CancelFlag, Engine, ErrorCode, Event, Events, ExitInfo, HandoverArgs, Result};

use crate::view::{self, Snapshot, Tone};

/// Código de salida cuando ya hay otra copia del modo Rendimiento (el mismo que usa `venus`).
pub const EXIT_BUSY: u8 = 4;
/// Código de salida cuando la ventana no se pudo abrir (protocolo §3.3, paso 8).
pub const EXIT_NO_WINDOW: u8 = 3;

/// Aviso para la ventana. Se arma en cualquier hilo y se aplica en el de la interfaz.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// Se entró al modo y se leyeron los datos. `problem`: no se pudo tomar el modo (se reintenta al jugar).
    Ready { snapshot: Snapshot, problem: Option<String> },
    /// El modo Calidad sigue abierto: solo queda reintentar.
    Blocked,
    /// Ya hay otra copia del modo Rendimiento y no se la pudo traer al frente: se explica y solo queda cerrar.
    Duplicate(String),
    /// Volver a mostrar la ventana (lo pidió otra copia de este programa o el modo Calidad).
    Show,
    /// Empezó la preparación de una instancia.
    Preparing { id: String },
    Stage(&'static str),
    /// `fraction` negativo = todavía no se sabe cuánto falta.
    Progress { fraction: f32, text: String },
    Notice(String),
    /// El juego ya está abierto; `window` dice qué hacer con la ventana (`settings.afterLaunch`).
    Running { window: AfterLaunch },
    /// Terminó el intento de jugar. `restore`: volver a mostrar la ventana.
    Finished { tone: Tone, text: String, snapshot: Snapshot, restore: bool },
    Status { tone: Tone, text: String },
    /// Terminar el programa.
    Quit,
}

type Sink = Box<dyn Fn(Update) + Send + Sync>;

/// La partida en curso de esta ventana (una por vez).
struct Game {
    id: String,
    cancel: CancelFlag,
    /// Java ya arrancó: cancelar no alcanza, hay que pedirle al juego que cierre.
    started: bool,
    stop_requests: u32,
}

#[derive(Default)]
struct State {
    game: Option<Game>,
    /// La ventana se cerró con una partida en curso: el programa termina cuando termine la partida.
    closing: bool,
    /// La ventana se ocultó al abrir el juego y hay que volver a mostrarla.
    hidden_for_game: bool,
    /// Se tomó el candado del modo.
    entered: bool,
    /// La ventana ya dibujó su primer cuadro.
    drawn: bool,
    /// El traspaso ya se confirmó en `launchmode.json`.
    confirmed: bool,
    /// Ya se abrió la instancia pedida con `--play` (se hace una sola vez).
    autoplayed: bool,
    /// La partida en curso es la de `--play --return-quality`: al terminar se vuelve solo al modo Calidad.
    auto_return: bool,
    exit_code: u8,
}

pub struct Controller {
    engine: Engine,
    handover: HandoverArgs,
    sink: OnceLock<Sink>,
    state: Mutex<State>,
}

impl Controller {
    pub fn new(engine: Engine, handover: HandoverArgs) -> Arc<Controller> {
        // En Unix la ventana atiende el pedido de volver a mostrarse (`signals`): lo declara al entrar al modo.
        if cfg!(unix) {
            engine.enable_raise();
        }
        Arc::new(Controller { engine, handover, sink: OnceLock::new(), state: Mutex::new(State::default()) })
    }

    /// Conecta la ventana. Sin ventana conectada los avisos se descartan.
    pub fn connect(&self, sink: impl Fn(Update) + Send + Sync + 'static) {
        let _ = self.sink.set(Box::new(sink));
    }

    fn emit(&self, update: Update) {
        if let Some(sink) = self.sink.get() {
            sink(update);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot::load(&self.engine, &self.handover)
    }

    pub fn exit_code(&self) -> u8 {
        self.state().exit_code
    }

    /// Verdadero si hay que esperar al modo Calidad que hizo el traspaso (`--wait-pid`): eso puede tardar, así que
    /// la entrada se hace con la ventana ya a la vista.
    pub fn waits_for_quality(&self) -> bool {
        self.handover.wait_pid.is_some()
    }

    // ----- Entrada y salida del modo ------------------------------------------------------------------------

    /// Entra al modo Rendimiento (protocolo §3.3) y lee los datos. Bloquea mientras espera a `--wait-pid`.
    pub fn boot(&self) -> Update {
        match self.engine.enter_performance() {
            Ok(()) => {
                self.state().entered = true;
                self.confirm_ready();
                Update::Ready { snapshot: self.snapshot(), problem: None }
            }
            Err(err) if err.code == ErrorCode::QualityRunning => Update::Blocked,
            // Ya hay otra copia: esta no escribe nada (protocolo §3.2). Si es una ventana (oculta por una partida,
            // o cerrada con el juego abierto) se le pide que se muestre y esta sale; si no, se explica en pantalla
            // en vez de salir muda (desde un acceso directo nadie ve la salida de errores).
            Err(err) if err.code == ErrorCode::LockBusy => {
                if venus_core::modes::request_raise(self.engine.paths()) {
                    return Update::Quit;
                }
                self.state().exit_code = EXIT_BUSY;
                Update::Duplicate(err.message)
            }
            Err(err) => Update::Ready { snapshot: self.snapshot(), problem: Some(view::error_text(&err)) },
        }
    }

    /// Como [`Controller::boot`] pero en un hilo; el resultado llega a la ventana como aviso.
    pub fn boot_in_background(self: &Arc<Self>) {
        let me = Arc::clone(self);
        let spawned = thread::Builder::new().name("venus-entrada".into()).spawn(move || {
            let update = me.boot();
            let entered = matches!(update, Update::Ready { problem: None, .. });
            me.emit(update);
            if entered {
                me.autoplay();
            }
        });
        if spawned.is_err() {
            let update = self.boot();
            let entered = matches!(update, Update::Ready { problem: None, .. });
            self.emit(update);
            if entered {
                self.autoplay();
            }
        }
    }

    /// "Jugar liberando memoria" (protocolo §3.8): si el modo Calidad pidió una instancia con `--play`, se abre apenas
    /// se entra al modo. Con `--return-quality`, al terminar la partida se vuelve solo al modo Calidad.
    pub fn autoplay(self: &Arc<Self>) {
        let Some(id) = self.handover.play.clone() else {
            return;
        };
        {
            let mut state = self.state();
            if state.autoplayed || !state.entered {
                return;
            }
            state.autoplayed = true;
            state.auto_return = self.handover.return_quality;
        }
        self.play(&id);
    }

    /// La ventana ya se ve: con el candado tomado, da por bueno el traspaso (protocolo §4.3).
    pub fn first_frame(&self) {
        self.state().drawn = true;
        self.confirm_ready();
    }

    fn confirm_ready(&self) {
        let due = {
            let mut state = self.state();
            let due = state.entered && state.drawn && !state.confirmed;
            state.confirmed |= due;
            due
        };
        if due {
            if let Err(err) = self.engine.mark_ready() {
                self.emit(Update::Notice(format!("No se pudo confirmar el cambio de modo: {}", err.message)));
            }
        }
    }

    /// La ventana no se pudo abrir o se cayó. Si nunca llegó a verse, abre el modo Calidad con su aviso (protocolo
    /// §3.3, paso 8). Devuelve el código de salida.
    pub fn window_failed(&self, reason: &dyn std::fmt::Display) -> u8 {
        eprintln!("venus-performance: no se pudo abrir la ventana: {reason}");
        if self.state().drawn {
            return 1;
        }
        if let Err(err) = self.engine.fall_back_to_quality() {
            eprintln!("venus-performance: {}", err.message);
        }
        EXIT_NO_WINDOW
    }

    /// Suelta el modo antes de terminar el programa. Si la entrada todavía esperaba al modo Calidad que hizo el
    /// traspaso, corta esa espera: un programa que ya se cerró no se anota después.
    pub fn shutdown(&self) {
        self.engine.shut_down();
    }

    /// Otra copia de este programa, o el modo Calidad, pidieron que la ventana vuelva a verse (protocolo §3.7):
    /// deja de estar "cerrada" u oculta por la partida y se muestra.
    pub fn raise_requested(&self) {
        {
            let mut state = self.state();
            state.closing = false;
            state.hidden_for_game = false;
        }
        self.emit(Update::Show);
    }

    /// Traspaso al modo Calidad (protocolo §3.5): si arrancó, este programa termina enseguida.
    pub fn switch_to_quality(&self) {
        match self.engine.switch_to_quality() {
            Ok(()) => self.emit(Update::Quit),
            Err(err) => self.emit(Update::Status { tone: Tone::Error, text: view::error_text(&err) }),
        }
    }

    // ----- Jugar --------------------------------------------------------------------------------------------

    /// Prepara y lanza una instancia en un hilo de trabajo. No hace nada si ya hay una partida.
    pub fn play(self: &Arc<Self>, id: &str) {
        let cancel = CancelFlag::new();
        {
            let mut state = self.state();
            if state.game.is_some() || state.closing {
                return;
            }
            state.game = Some(Game { id: id.to_string(), cancel: cancel.clone(), started: false, stop_requests: 0 });
        }
        self.emit(Update::Preparing { id: id.to_string() });

        let me = Arc::clone(self);
        let id = id.to_string();
        let spawned = thread::Builder::new().name("venus-partida".into()).spawn(move || {
            let listener = Arc::clone(&me);
            let events = Events::new(move |event| listener.on_event(event));
            let result = me.engine.play(&id, &events, &cancel);
            me.finish(&result);
        });
        if let Err(err) = spawned {
            self.state().game = None;
            self.emit(Update::Finished { tone: Tone::Error, text: format!("No se pudo empezar la preparación: {err}"), snapshot: self.snapshot(), restore: false });
        }
    }

    /// El log del juego no se muestra: la ventana solo sigue la preparación y el arranque.
    fn on_event(&self, event: Event) {
        match event {
            Event::Stage(stage) => self.emit(Update::Stage(view::stage_text(stage))),
            Event::Progress(progress) => self.emit(Update::Progress { fraction: view::progress_fraction(&progress), text: view::progress_text(&progress) }),
            Event::Warning(text) => self.emit(Update::Notice(text)),
            Event::Started { .. } => self.game_started(),
            Event::Log(_) | Event::Exited(_) => {}
        }
    }

    fn game_started(&self) {
        // Se relee en cada partida, como main.js:290-303. Si los ajustes no se pueden leer, la ventana no se toca.
        let wanted = self.engine.settings().map_or(AfterLaunch::Keep, |settings| settings.after_launch);
        let (window, cancelled) = {
            let mut state = self.state();
            // Jugar liberando memoria: la ventana se oculta siempre, que es para lo que se pidió este modo.
            let wanted = if state.auto_return { AfterLaunch::Hide } else { wanted };
            // Se pidió cancelar (o se cerró la ventana) cuando ya no se podía cortar la preparación: el pedido no
            // se pierde, se le pide al juego recién abierto que cierre.
            let cancelled = state.game.as_mut().map(|game| {
                game.started = true;
                game.cancel.is_cancelled().then(|| game.id.clone())
            });
            // Jugar toma el candado si la entrada había fallado.
            state.entered = true;
            // Una ventana que el usuario ya cerró, o un juego que se va a cerrar, no la tocan.
            let cancelled = cancelled.flatten();
            let window = if state.closing || cancelled.is_some() { AfterLaunch::Keep } else { wanted };
            state.hidden_for_game = window == AfterLaunch::Hide;
            (window, cancelled)
        };
        self.confirm_ready();
        match cancelled {
            Some(id) => {
                self.engine.stop(&id, false);
                self.emit(Update::Status { tone: Tone::Info, text: "Cerrando el juego… (Detener otra vez lo fuerza)".to_string() });
            }
            None => self.emit(Update::Running { window }),
        }
    }

    fn finish(&self, result: &Result<ExitInfo>) {
        let (closing, hidden, auto_return) = {
            let mut state = self.state();
            state.game = None;
            (state.closing, std::mem::take(&mut state.hidden_for_game), std::mem::take(&mut state.auto_return))
        };
        if closing {
            self.emit(Update::Quit);
            return;
        }
        let (tone, text, crashed) = view::outcome_text(result);
        // Jugar liberando memoria: si el juego llegó a abrirse, al terminar se vuelve al modo Calidad. Si ni siquiera
        // arrancó, o no se puede volver, la ventana queda a la vista con el motivo.
        if auto_return && result.is_ok() {
            match self.engine.switch_to_quality() {
                Ok(()) => {
                    self.emit(Update::Quit);
                    return;
                }
                Err(err) => {
                    self.emit(Update::Finished { tone: Tone::Error, text: view::error_text(&err), snapshot: self.snapshot(), restore: true });
                    return;
                }
            }
        }
        let hidden = hidden || auto_return;
        // Igual que main.js:304-309: la ventana vuelve si se había ocultado o si el juego falló.
        self.emit(Update::Finished { tone, text, snapshot: self.snapshot(), restore: hidden || crashed });
    }

    /// Botón Cancelar / Detener: corta la preparación o le pide al juego que cierre; la segunda vez lo fuerza.
    pub fn stop(&self) {
        let (id, started, force) = {
            let mut state = self.state();
            let Some(game) = state.game.as_mut() else {
                return;
            };
            game.stop_requests += 1;
            game.cancel.cancel();
            (game.id.clone(), game.started, game.stop_requests > 1)
        };
        let text = if !started {
            "Cancelando…"
        } else if !self.engine.stop(&id, force) {
            return;
        } else if force {
            "Forzando el cierre del juego…"
        } else {
            "Cerrando el juego… (Detener otra vez lo fuerza)"
        };
        self.emit(Update::Status { tone: Tone::Info, text: text.to_string() });
    }

    /// Se pidió cerrar la ventana. `true`: el programa puede terminar ya. `false`: hay una partida; la ventana se
    /// oculta y el programa sigue hasta registrarla (protocolo §3.7). Una preparación en curso se cancela.
    pub fn close_requested(&self) -> bool {
        let mut state = self.state();
        let Some(game) = state.game.as_ref() else {
            return true;
        };
        if !game.started {
            game.cancel.cancel();
        }
        state.closing = true;
        false
    }
}

// El "juego" de las pruebas es un script de shell.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::{channel, Receiver};
    use std::time::Duration;
    use venus_core::Paths;

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Carpeta de datos inventada, con una instancia cuyo Java es un script. Se borra al soltarla.
    struct Fixture {
        root: PathBuf,
        controller: Arc<Controller>,
        updates: Receiver<Update>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.controller.shutdown();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn controller_on(root: &Path, handover: HandoverArgs) -> (Arc<Controller>, Receiver<Update>) {
        let controller = Controller::new(Engine::with_paths(Paths::new(root), handover.clone()), handover);
        let (sender, updates) = channel();
        let sender = Mutex::new(sender);
        controller.connect(move |update| {
            let _ = sender.lock().unwrap().send(update);
        });
        (controller, updates)
    }

    /// `game` es lo que hace el Java de mentira cuando lo lanzan; `settings` es el contenido de settings.json.
    fn fixture(game: &str, settings: Option<&str>) -> Fixture {
        let root = std::env::temp_dir().join(format!("venus-performance-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(&root);
        let java = root.join("java-falso");
        write(&java, &format!("#!/bin/sh\nif [ \"$1\" = \"-version\" ]; then exit 0; fi\n{game}\n"));
        fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
        write(&paths.version_json("v1"), r#"{"id": "v1", "mainClass": "juego.Main", "minecraftArguments": "", "libraries": []}"#);
        write(&paths.version_jar("v1"), "jar");
        let instance = format!(r#"{{"name": "Prueba", "loader": "vanilla", "mcVersion": "1.0", "versionId": "v1", "installed": true, "java": {{"path": "{}"}}}}"#, java.display());
        write(&paths.instance_meta("prueba"), &instance);
        write(&paths.data("accounts.json"), r#"{"accounts": [{"id": "offline-1", "type": "offline", "name": "Jugador", "uuid": "00000000000000000000000000000001"}]}"#);
        if let Some(settings) = settings {
            write(&paths.data("settings.json"), settings);
        }
        let (controller, updates) = controller_on(&root, HandoverArgs::default());
        Fixture { root, controller, updates }
    }

    impl Fixture {
        fn next(&self) -> Update {
            self.updates.recv_timeout(Duration::from_secs(30)).expect("la ventana tendría que recibir otro aviso")
        }

        /// Avisos hasta el primero que cumple `last`, inclusive.
        fn until(&self, last: impl Fn(&Update) -> bool) -> Vec<Update> {
            let mut seen = Vec::new();
            loop {
                let update = self.next();
                let done = last(&update);
                seen.push(update);
                if done {
                    return seen;
                }
            }
        }
    }

    fn is_end(update: &Update) -> bool {
        matches!(update, Update::Finished { .. } | Update::Quit)
    }

    #[test]
    fn boot_reads_the_data_and_a_second_copy_leaves() {
        let fx = fixture("exit 0", None);
        let Update::Ready { snapshot, problem } = fx.controller.boot() else {
            panic!("la primera copia entra");
        };
        assert_eq!(problem, None);
        assert_eq!(snapshot.instances.len(), 1);
        assert_eq!((snapshot.instances[0].id.as_str(), snapshot.instances[0].version.as_str(), snapshot.instances[0].played.as_str()), ("prueba", "Vanilla · 1.0", "Sin jugar"));
        assert_eq!(snapshot.instances[0].blocked, None);
        assert_eq!((snapshot.account.name.as_str(), snapshot.account.kind.as_str(), &snapshot.account.problem), ("Jugador", "Sin conexión", &None));
        assert!(snapshot.quality_problem.is_some(), "en la carpeta de prueba no hay modo Calidad");

        // La otra copia no es una ventana a la que se le pueda pedir que se muestre (es este mismo proceso): la
        // segunda no sale muda, explica por qué no puede abrir.
        let (second, _updates) = controller_on(&fx.root, HandoverArgs::default());
        let Update::Duplicate(text) = second.boot() else {
            panic!("la segunda copia tiene que explicar que el modo ya está abierto");
        };
        assert!(text.contains("ya está abierto"), "{text}");
        assert_eq!(second.exit_code(), EXIT_BUSY);
        assert!(second.close_requested(), "y se puede cerrar enseguida");
        let launch_mode = fs::read_to_string(Paths::new(&fx.root).data("launchmode.json")).unwrap();
        assert!(launch_mode.contains("\"raise\""), "la ventana declara que atiende el pedido de mostrarse: {launch_mode}");
    }

    /// El traspaso se confirma recién con el candado tomado y la ventana dibujada, en cualquier orden.
    #[test]
    fn the_handover_is_confirmed_after_entering_and_drawing() {
        let fx = fixture("exit 0", None);
        let launch_mode = Paths::new(&fx.root).data("launchmode.json");
        fx.controller.first_frame();
        assert!(!launch_mode.exists(), "sin entrar al modo no se escribe nada");
        assert!(matches!(fx.controller.boot(), Update::Ready { .. }));
        let text = fs::read_to_string(&launch_mode).unwrap();
        assert!(text.contains("\"readyAt\": ") && !text.contains("\"readyAt\": null"), "readyAt tiene que ser una fecha: {text}");

        let other = fixture("exit 0", None);
        let launch_mode = Paths::new(&other.root).data("launchmode.json");
        assert!(matches!(other.controller.boot(), Update::Ready { .. }));
        assert!(fs::read_to_string(&launch_mode).unwrap().contains("\"readyAt\": null"));
        other.controller.first_frame();
        assert!(!fs::read_to_string(&launch_mode).unwrap().contains("\"readyAt\": null"));
    }

    /// Sin settings.json vale `afterLaunch: minimize`: la ventana se minimiza y, si el juego cierra bien, no vuelve
    /// sola. La partida queda registrada y la lista se relee.
    #[test]
    fn a_game_is_prepared_started_and_recorded() {
        let fx = fixture("exit 0", None);
        fx.controller.play("prueba");
        let seen = fx.until(is_end);
        assert_eq!(seen[0], Update::Preparing { id: "prueba".into() });
        assert!(seen.contains(&Update::Stage("Comprobando archivos…")));
        assert!(seen.contains(&Update::Stage("Abriendo el juego…")));
        assert!(seen.contains(&Update::Running { window: AfterLaunch::Minimize }));
        let Some(Update::Finished { tone, text, snapshot, restore }) = seen.last() else {
            panic!("tiene que terminar con el resultado: {seen:?}");
        };
        assert_eq!((*tone, text.as_str(), *restore), (Tone::Ok, "Partida terminada: menos de un minuto.", false));
        assert_eq!(snapshot.instances[0].played, "0 min", "la partida quedó registrada");
        assert_eq!(snapshot.suggested.as_deref(), Some("prueba"));
        assert!(Paths::new(&fx.root).data("stats.json").exists());

        // Terminada la partida se puede volver a jugar.
        fx.controller.play("prueba");
        assert!(matches!(fx.until(is_end).last(), Some(Update::Finished { tone: Tone::Ok, .. })));
    }

    #[test]
    fn a_hidden_window_comes_back_when_the_game_exits() {
        let fx = fixture("exit 0", Some(r#"{"afterLaunch": "hide"}"#));
        fx.controller.play("prueba");
        let seen = fx.until(is_end);
        assert!(seen.contains(&Update::Running { window: AfterLaunch::Hide }));
        assert!(matches!(seen.last(), Some(Update::Finished { tone: Tone::Ok, restore: true, .. })));
    }

    #[test]
    fn a_crash_brings_the_window_back_and_says_the_code() {
        let fx = fixture("exit 7", Some(r#"{"afterLaunch": "keep"}"#));
        fx.controller.play("prueba");
        let seen = fx.until(is_end);
        assert!(seen.contains(&Update::Running { window: AfterLaunch::Keep }));
        let Some(Update::Finished { tone, text, restore, .. }) = seen.last() else {
            panic!("tiene que terminar con el resultado: {seen:?}");
        };
        assert_eq!((*tone, text.as_str(), *restore), (Tone::Error, "El juego se cerró con un error (código 7).", true));
    }

    #[test]
    fn an_instance_that_cannot_start_shows_the_error() {
        let fx = fixture("exit 0", None);
        fx.controller.play("no-existe");
        let seen = fx.until(is_end);
        assert!(!seen.iter().any(|update| matches!(update, Update::Running { .. })));
        let Some(Update::Finished { tone, text, restore, .. }) = seen.last() else {
            panic!("tiene que terminar con el resultado: {seen:?}");
        };
        assert_eq!((*tone, text.as_str(), *restore), (Tone::Error, "No existe la instancia «no-existe».", false));
    }

    /// Detener con el juego abierto: se le pide que cierre y la partida queda registrada como cerrada a pedido.
    #[test]
    fn stop_closes_the_game() {
        let fx = fixture("exec sleep 30", Some(r#"{"afterLaunch": "keep"}"#));
        fx.controller.play("prueba");
        fx.until(|update| matches!(update, Update::Running { .. }));
        fx.controller.stop();
        let seen = fx.until(is_end);
        assert!(seen.contains(&Update::Status { tone: Tone::Info, text: "Cerrando el juego… (Detener otra vez lo fuerza)".into() }));
        assert!(matches!(seen.last(), Some(Update::Finished { tone: Tone::Ok, restore: false, .. })));
        let stats = fs::read_to_string(Paths::new(&fx.root).data("stats.json")).unwrap();
        assert!(stats.contains("\"killed\": true"), "{stats}");
    }

    /// Cerrar la ventana con el juego abierto no termina el programa: sigue hasta registrar la partida y recién
    /// entonces sale, sin volver a mostrar la ventana.
    #[test]
    fn closing_the_window_waits_for_the_game() {
        let fx = fixture("exec sleep 30", Some(r#"{"afterLaunch": "hide"}"#));
        assert!(fx.controller.close_requested(), "sin partida se puede cerrar ya");
        fx.controller.play("prueba");
        fx.until(|update| matches!(update, Update::Running { .. }));
        assert!(!fx.controller.close_requested());
        fx.controller.play("prueba");
        fx.controller.stop();
        let seen = fx.until(is_end);
        assert_eq!(seen.last(), Some(&Update::Quit));
        assert!(!seen.iter().any(|update| matches!(update, Update::Preparing { .. })), "con la ventana cerrada no se lanza otra partida");
        assert!(Paths::new(&fx.root).data("stats.json").exists(), "la partida quedó registrada antes de salir");
    }

    /// Cancelar (o cerrar la ventana) cuando ya no se podía cortar la preparación: si Java llegó a arrancar, el
    /// pedido no se pierde. Al aviso de que el juego abrió se le responde pidiéndole que cierre, sin ocultar ni
    /// minimizar la ventana.
    #[test]
    fn a_cancel_that_arrives_too_late_closes_the_game() {
        let fx = fixture("exit 0", Some(r#"{"afterLaunch": "hide"}"#));
        let preparing = |cancelled: bool| {
            let cancel = CancelFlag::new();
            if cancelled {
                cancel.cancel();
            }
            fx.controller.state().game = Some(Game { id: "prueba".into(), cancel, started: false, stop_requests: u32::from(cancelled) });
        };

        preparing(true);
        fx.controller.on_event(Event::Started { pid: 1, started_at: 0 });
        assert_eq!(fx.next(), Update::Status { tone: Tone::Info, text: "Cerrando el juego… (Detener otra vez lo fuerza)".into() });
        {
            let state = fx.controller.state();
            assert!(state.game.as_ref().is_some_and(|game| game.started), "el botón ya actúa sobre el juego");
            assert!(!state.hidden_for_game, "la ventana no se oculta por un juego que se va a cerrar");
        }

        // Sin pedido de cancelar, lo de siempre.
        preparing(false);
        fx.controller.on_event(Event::Started { pid: 1, started_at: 0 });
        assert_eq!(fx.next(), Update::Running { window: AfterLaunch::Hide });
        assert!(fx.controller.state().hidden_for_game);
        fx.controller.state().game = None;
    }

    /// Cerrar la ventana con el juego abierto la oculta; el pedido de mostrarse la trae de vuelta y el programa
    /// ya no termina solo cuando el juego cierra.
    #[test]
    fn a_raise_request_brings_back_a_window_closed_during_a_game() {
        let fx = fixture("exec sleep 30", Some(r#"{"afterLaunch": "keep"}"#));
        fx.controller.play("prueba");
        fx.until(|update| matches!(update, Update::Running { .. }));
        assert!(!fx.controller.close_requested(), "con el juego abierto la ventana se oculta y el programa sigue");

        fx.controller.raise_requested();
        assert_eq!(fx.next(), Update::Show);
        fx.controller.stop();
        let seen = fx.until(is_end);
        assert!(matches!(seen.last(), Some(Update::Finished { .. })), "la ventana volvió: al terminar el juego el programa sigue abierto: {seen:?}");
        assert!(fx.controller.close_requested());
    }

    /// Con el control parental de Electron activado, la tarjeta sale bloqueada con el motivo y, si igual se
    /// intenta, el juego no se abre: cambiar de modo no sirve para saltearlo.
    #[test]
    fn parental_control_blocks_playing_from_this_mode() {
        let marker = std::env::temp_dir().join(format!("venus-performance-familia-{}", std::process::id()));
        let _ = fs::remove_file(&marker);
        let fx = fixture(&format!("touch '{}'\nexit 0", marker.display()), None);
        write(&Paths::new(&fx.root).data("family.json"), r#"{"version": 1, "enabled": true, "config": {}, "pin": {}, "attempts": {}, "usage": null}"#);

        let Update::Ready { snapshot, .. } = fx.controller.boot() else {
            panic!("la ventana abre igual");
        };
        let blocked = snapshot.instances[0].blocked.as_deref().expect("la instancia tiene que figurar bloqueada");
        assert!(blocked.contains("control parental"), "{blocked}");

        fx.controller.play("prueba");
        let seen = fx.until(is_end);
        assert!(!seen.iter().any(|update| matches!(update, Update::Running { .. })));
        let Some(Update::Finished { tone, text, .. }) = seen.last() else {
            panic!("tiene que terminar con el motivo: {seen:?}");
        };
        assert_eq!((*tone, text.as_str()), (Tone::Error, "El control parental está activado. Jugá desde el modo Calidad."));
        assert!(!marker.exists(), "el juego se abrió con el control parental activado");
    }

    #[test]
    fn switching_without_a_known_quality_mode_explains_why() {
        let fx = fixture("exit 0", None);
        fx.controller.switch_to_quality();
        assert_eq!(fx.next(), Update::Status { tone: Tone::Error, text: "No se encontró el modo Calidad. Abrilo a mano desde su acceso directo.".into() });
    }

    /// Jugar liberando memoria: el modo Calidad pide una instancia y que se vuelva solo al terminar.
    #[test]
    fn an_autoplay_handover_plays_once_and_returns_to_quality() {
        let fx = fixture("exit 0", Some(r#"{"afterLaunch": "keep"}"#));
        let quality = fx.root.join("calidad-falso");
        let noted = fx.root.join("argumentos.txt");
        write(&quality, &format!("#!/bin/sh\necho \"$@\" > '{0}.tmp' && mv '{0}.tmp' '{0}'\n", noted.display()));
        fs::set_permissions(&quality, fs::Permissions::from_mode(0o755)).unwrap();
        let handover = HandoverArgs { quality_exec: Some(quality), play: Some("prueba".into()), return_quality: true, ..HandoverArgs::default() };
        let (controller, updates) = controller_on(&fx.root, handover);
        controller.autoplay(); // antes de entrar al modo no hace nada
        assert!(matches!(controller.boot(), Update::Ready { problem: None, .. }));
        controller.autoplay();
        controller.autoplay(); // una sola vez
        let mut seen = Vec::new();
        loop {
            let update = updates.recv_timeout(Duration::from_secs(30)).expect("tenía que llegar otro aviso");
            let done = is_end(&update);
            seen.push(update);
            if done {
                break;
            }
        }
        assert_eq!(seen.iter().filter(|u| matches!(u, Update::Preparing { .. })).count(), 1, "{seen:?}");
        // La ventana se oculta aunque los ajustes digan dejarla: para eso se pidió este modo.
        assert!(seen.contains(&Update::Running { window: AfterLaunch::Hide }), "{seen:?}");
        assert_eq!(seen.last(), Some(&Update::Quit), "al terminar vuelve solo al modo Calidad");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !noted.exists() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(fs::read_to_string(&noted).unwrap().contains("--quality"));
        assert!(Paths::new(&fx.root).data("stats.json").exists(), "la partida quedó registrada");
    }

    /// Si la instancia pedida ni siquiera arranca, no se vuelve solo: la ventana queda con el motivo.
    #[test]
    fn an_autoplay_that_cannot_start_stays_and_explains() {
        let fx = fixture("exit 0", None);
        let handover = HandoverArgs { play: Some("no-existe".into()), return_quality: true, ..HandoverArgs::default() };
        let (controller, updates) = controller_on(&fx.root, handover);
        assert!(matches!(controller.boot(), Update::Ready { problem: None, .. }));
        controller.autoplay();
        let last = loop {
            let update = updates.recv_timeout(Duration::from_secs(30)).expect("tenía que llegar otro aviso");
            if is_end(&update) {
                break update;
            }
        };
        assert!(matches!(last, Update::Finished { tone: Tone::Error, restore: true, .. }), "{last:?}");
    }

    /// El traspaso de verdad, con un "modo Calidad" de mentira que anota sus argumentos.
    #[test]
    fn switching_starts_quality_mode_and_quits() {
        let fx = fixture("exit 0", None);
        let quality = fx.root.join("calidad-falso");
        let noted = fx.root.join("argumentos.txt");
        // Escribe a un temporal y lo renombra: la prueba nunca lee el archivo a medio escribir.
        write(&quality, &format!("#!/bin/sh\necho \"$@\" > '{0}.tmp' && mv '{0}.tmp' '{0}'\n", noted.display()));
        fs::set_permissions(&quality, fs::Permissions::from_mode(0o755)).unwrap();
        let (controller, updates) = controller_on(&fx.root, HandoverArgs { quality_exec: Some(quality), ..HandoverArgs::default() });
        assert!(matches!(controller.boot(), Update::Ready { snapshot, .. } if snapshot.quality_problem.is_none()));

        controller.switch_to_quality();
        assert_eq!(updates.recv_timeout(Duration::from_secs(30)).unwrap(), Update::Quit);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !noted.exists() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(fs::read_to_string(&noted).unwrap().trim(), format!("--quality --wait-pid={}", std::process::id()));
        let launch_mode = fs::read_to_string(Paths::new(&fx.root).data("launchmode.json")).unwrap();
        assert!(launch_mode.contains("\"preferred\": \"quality\""), "{launch_mode}");
    }
}
