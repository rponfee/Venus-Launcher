// Venus Launcher X - modo Performance: la ventana. El trabajo lo hace la fachada `venus_core::Engine`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(feature = "captura")]
mod captura;
mod controller;
mod signals;
mod tray;
mod view;
mod window;

use std::process::ExitCode;
use std::sync::Arc;

use slint::ComponentHandle;
use venus_core::{Engine, HandoverArgs};

use controller::{Controller, Update};

slint::include_modules!();

/// Código de salida con argumentos de traspaso mal formados (el mismo que usa `venus`).
const EXIT_USAGE: u8 = 2;

fn main() -> ExitCode {
    // Durante una partida este proceso tiene la sesión de la cuenta en memoria: que un fallo no la vuelque a disco.
    venus_core::osproc::harden_process();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Protocolo §5.4: responde sin abrir la ventana, sin leer la carpeta de datos y sin tomar el candado.
    if args.iter().any(|arg| arg == venus_core::SELFCHECK_FLAG) {
        println!("{}", venus_core::selfcheck_line());
        return ExitCode::SUCCESS;
    }
    // Lo que no es un argumento de traspaso se ignora: un modo Calidad más nuevo puede mandar otros.
    let handover = match HandoverArgs::parse(&args) {
        Ok((handover, _unknown)) => handover,
        Err(err) => {
            eprintln!("venus-performance: {}", err.message);
            return ExitCode::from(EXIT_USAGE);
        }
    };

    // Antes de tomar el candado: desde ese momento un cierre de sesión tiene que soltarlo, y otra copia puede
    // pedirle a esta que se muestre.
    signals::install();
    let controller = Controller::new(Engine::open(handover.clone()), handover);
    let code = run(&controller, args.iter().any(|arg| arg == tray::FLAG));
    tray::remove();
    controller.shutdown();
    ExitCode::from(code)
}

/// Abre la ventana y atiende hasta que se pida terminar. Devuelve el código de salida.
fn run(controller: &Arc<Controller>, stay_in_tray: bool) -> u8 {
    let app = match App::new() {
        Ok(app) => app,
        Err(err) => return controller.window_failed(&err),
    };
    window::connect(&app, controller);
    let _signals = window::watch_signals(&app, controller);
    // Opcional: sin bandeja en el escritorio, el programa sigue igual (y `--tray` abre la ventana como siempre).
    tray::create(controller, stay_in_tray);

    if controller.waits_for_quality() {
        // El modo Calidad que hizo el traspaso puede tardar en cerrar: se espera con la ventana a la vista.
        controller.boot_in_background();
    } else {
        match controller.boot() {
            Update::Quit => return controller.exit_code(),
            update => {
                let entered = matches!(update, Update::Ready { problem: None, .. });
                window::apply(&app, update);
                if entered {
                    controller.autoplay();
                }
            }
        }
    }

    #[cfg(feature = "captura")]
    captura::schedule(&app);

    // Arranque en la bandeja: sin ventana. El traspaso se da por bueno con el ícono a la vista.
    let shown = if tray::resident() {
        controller.first_frame();
        Ok(())
    } else {
        app.show()
    };
    // `run_event_loop_until_quit`: ocultar la ventana mientras se juega no termina el programa.
    match shown.and_then(|()| slint::run_event_loop_until_quit()) {
        Ok(()) => controller.exit_code(),
        Err(err) => controller.window_failed(&err),
    }
}
