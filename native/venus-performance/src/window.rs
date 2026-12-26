//! Une la ventana de Slint con el controlador: conecta los botones y aplica los avisos que llegan de los hilos.

use std::sync::Arc;
use std::time::Duration;

use slint::{CloseRequestResponse, Color, ComponentHandle, Model, ModelRc, VecModel, Weak};
use venus_core::model::AfterLaunch;

use crate::controller::{Controller, Update};
use crate::signals;
use crate::tray;
use crate::view::{self, Snapshot, Tone};
use crate::{App, InstanceItem, Phase, StatusKind};

/// Lo que se espera, con la ventana ya visible, antes de dar por dibujado su primer cuadro. El render por
/// software no avisa cuándo dibuja, así que se le da este margen al bucle de eventos.
const FIRST_FRAME_DELAY: Duration = Duration::from_millis(200);
/// Cada cuánto se mira si llegó una señal (cerrar o volver a mostrarse).
const SIGNAL_POLL: Duration = Duration::from_millis(500);

/// Conecta los botones de la ventana con el controlador y los avisos del controlador con la ventana.
pub fn connect(app: &App, controller: &Arc<Controller>) {
    app.set_version(venus_core::VERSION.into());

    let weak = app.as_weak();
    controller.connect(move |update| {
        // Si el bucle de eventos ya terminó no queda ventana que actualizar.
        let _ = weak.upgrade_in_event_loop(move |app| apply(&app, update));
    });

    let target = Arc::clone(controller);
    app.on_play(move |id| target.play(&id));
    let target = Arc::clone(controller);
    app.on_stop(move || target.stop());
    let target = Arc::clone(controller);
    app.on_switch_quality(move || target.switch_to_quality());
    let target = Arc::clone(controller);
    let weak = app.as_weak();
    app.on_retry(move || {
        if let Some(app) = weak.upgrade() {
            app.set_phase(Phase::Starting);
        }
        target.boot_in_background();
    });
    app.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    let target = Arc::clone(controller);
    app.window().on_close_requested(move || {
        // Arranque en la bandeja: cerrar la ventana no termina el programa (se sale desde el menú del ícono).
        if tray::resident() {
            return CloseRequestResponse::HideWindow;
        }
        if target.close_requested() {
            let _ = slint::quit_event_loop();
        }
        // Con una partida en curso el programa sigue sin ventana hasta registrarla.
        CloseRequestResponse::HideWindow
    });

    confirm_when_visible(app.as_weak(), Arc::clone(controller));
}

/// Atiende las señales anotadas por `signals`: el pedido de cierre (fin de sesión, `kill`) hace lo mismo que cerrar
/// la ventana, y el de mostrarse la trae de vuelta. El temporizador vive mientras viva el valor devuelto.
pub fn watch_signals(app: &App, controller: &Arc<Controller>) -> slint::Timer {
    let weak = app.as_weak();
    let controller = Arc::clone(controller);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, SIGNAL_POLL, move || {
        if signals::take_raise() {
            controller.raise_requested();
        }
        if signals::take_quit() {
            if controller.close_requested() {
                let _ = slint::quit_event_loop();
            } else if let Some(app) = weak.upgrade() {
                // Hay una partida: el programa sigue, sin ventana, hasta registrarla.
                let _ = app.window().hide();
            }
        }
    });
    timer
}

/// Vuelve a poner la ventana a la vista esté como esté: oculta, minimizada o (en Wayland) minimizada sin que el
/// programa pueda deshacerlo: ahí "desminimizar" no existe y `show()` sobre una ventana que ya figura visible no
/// hace nada. Ocultarla destruye su superficie y mostrarla crea una nueva, que el compositor presenta; en X11
/// equivale a desmapear y mapear. Sin `force`, una ventana que ya está a la vista (para Slint) se deja como está,
/// para no hacerla parpadear. `false` si no se pudo mostrar.
fn bring_back(app: &App, force: bool) -> bool {
    let window = app.window();
    if !force && window.is_visible() && !window.is_minimized() {
        return true;
    }
    let _ = window.hide();
    window.set_minimized(false);
    window.show().is_ok()
}

fn confirm_when_visible(weak: Weak<App>, controller: Arc<Controller>) {
    slint::Timer::single_shot(FIRST_FRAME_DELAY, move || match weak.upgrade() {
        Some(app) if app.window().is_visible() => controller.first_frame(),
        // En la bandeja no hay ventana que esperar: el traspaso ya se confirmó al arrancar.
        Some(_) if tray::resident() => {}
        Some(_) => confirm_when_visible(weak, controller),
        None => {}
    });
}

/// Aplica un aviso del controlador. Solo en el hilo de la interfaz.
pub fn apply(app: &App, update: Update) {
    match update {
        Update::Ready { snapshot, problem } => {
            tray::show_snapshot(&snapshot);
            tray::set_busy(false);
            show_snapshot(app, snapshot);
            app.set_phase(Phase::Idle);
            match problem {
                Some(text) => set_status(app, Tone::Error, &text),
                None => set_status(app, Tone::Info, ""),
            }
        }
        Update::Blocked => {
            app.set_phase(Phase::Blocked);
            show_if_in_tray(app);
        }
        Update::Duplicate(text) => {
            app.set_duplicate_text(text.into());
            app.set_phase(Phase::Duplicate);
            show_if_in_tray(app);
        }
        Update::Show => {
            // Sin ventana no hay forma de seguir usando el programa: mejor terminar que quedar invisible.
            if !bring_back(app, true) {
                let _ = slint::quit_event_loop();
            }
        }
        Update::Preparing { id } => {
            tray::set_busy(true);
            app.set_playing_id(id.into());
            app.set_notice("".into());
            app.set_progress(-1.0);
            set_status(app, Tone::Info, "Preparando…");
            app.set_phase(Phase::Preparing);
        }
        Update::Stage(text) => {
            app.set_progress(-1.0);
            set_status(app, Tone::Info, text);
        }
        Update::Progress { fraction, text } => {
            app.set_progress(fraction);
            set_status(app, Tone::Info, &text);
        }
        Update::Notice(text) => app.set_notice(text.into()),
        Update::Running { window } => {
            app.set_phase(Phase::Running);
            set_status(app, Tone::Ok, "El juego está abierto.");
            match window {
                AfterLaunch::Keep => {}
                AfterLaunch::Minimize => {
                    // En Wayland el programa no se entera de que el usuario restauró la ventana y Slint seguiría
                    // creyéndola minimizada: sin ponerla antes en "no minimizada", el pedido de abajo no saldría.
                    app.window().set_minimized(false);
                    app.window().set_minimized(true);
                }
                // Oculta, la ventana suelta sus búferes: es lo que menos memoria deja ocupada mientras se juega.
                AfterLaunch::Hide => {
                    let _ = app.window().hide();
                }
            }
        }
        Update::Finished { tone, text, snapshot, restore } => {
            tray::show_snapshot(&snapshot);
            tray::set_busy(false);
            show_snapshot(app, snapshot);
            app.set_playing_id("".into());
            app.set_phase(Phase::Idle);
            set_status(app, tone, &text);
            // En la bandeja, una partida que terminó bien no trae la ventana: se lanzó sin ella. Un error sí.
            let restore = if tray::resident() { tone == Tone::Error } else { restore };
            // Sin ventana no hay forma de seguir usando el programa: mejor terminar que quedar invisible.
            if restore && !bring_back(app, false) && !tray::resident() {
                let _ = slint::quit_event_loop();
            }
        }
        Update::Status { tone, text } => set_status(app, tone, &text),
        Update::Quit => {
            let _ = slint::quit_event_loop();
        }
    }
}

/// En la bandeja no hay ventana a la vista: lo que necesita una respuesta de la persona la trae.
fn show_if_in_tray(app: &App) {
    if tray::resident() {
        let _ = bring_back(app, false);
    }
}

fn set_status(app: &App, tone: Tone, text: &str) {
    app.set_status_kind(match tone {
        Tone::Info => StatusKind::Info,
        Tone::Ok => StatusKind::Ok,
        Tone::Error => StatusKind::Error,
    });
    app.set_status(text.into());
}

/// Pone los datos releídos. La instancia elegida se conserva por id (el orden de la lista cambia al jugar).
fn show_snapshot(app: &App, snapshot: Snapshot) {
    let current = app.get_instances().row_data(app.get_selected() as usize).map(|item| item.id.to_string());
    let wanted = current.or(snapshot.suggested);
    let selected = wanted.and_then(|id| snapshot.instances.iter().position(|row| row.id == id)).unwrap_or(0);

    let items: Vec<InstanceItem> = snapshot
        .instances
        .into_iter()
        .map(|row| {
            let (r, g, b) = view::loader_rgb(&row.loader);
            InstanceItem {
                id: row.id.into(),
                name: row.name.into(),
                version: row.version.into(),
                played: row.played.into(),
                loader_color: Color::from_rgb_u8(r, g, b),
                ready: row.blocked.is_none(),
                note: row.blocked.unwrap_or_default().into(),
            }
        })
        .collect();
    app.set_instances(ModelRc::new(VecModel::from(items)));
    app.set_selected(selected as i32);

    app.set_account_initial(view::initial(&snapshot.account.name).into());
    app.set_account_name(snapshot.account.name.into());
    app.set_account_kind(snapshot.account.kind.into());
    app.set_account_ok(snapshot.account.problem.is_none());
    app.set_account_hint(snapshot.account.problem.unwrap_or_default().into());

    app.set_quality_available(snapshot.quality_problem.is_none());
    app.set_quality_hint(snapshot.quality_problem.unwrap_or_default().into());
}
