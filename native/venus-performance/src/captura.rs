//! Solo para pruebas (característica `captura`): guarda una imagen de la ventana y cierra el programa.
//!
//! - `VENUS_PERF_CAPTURA=<archivo.ppm>`: dónde guardar la imagen. Sin la variable no hace nada.
//! - `VENUS_PERF_CAPTURA_VISTA`: qué se ve en la imagen, sin tocar el núcleo: `preparando`, `jugando`, `acerca` o
//!   `bloqueo`. Sin la variable, la ventana tal como abre.

use std::io::Write;
use std::time::Duration;

use slint::{ComponentHandle, Model};
use venus_core::model::AfterLaunch;

use crate::controller::Update;
use crate::{window, App};

/// Tiempo para que la ventana se dibuje antes de guardarla.
const SETTLE: Duration = Duration::from_millis(900);

pub fn schedule(app: &App) {
    let Ok(target) = std::env::var("VENUS_PERF_CAPTURA") else {
        return;
    };
    if let Ok(scene) = std::env::var("VENUS_PERF_CAPTURA_VISTA") {
        stage(app, &scene);
    }
    let weak = app.as_weak();
    slint::Timer::single_shot(SETTLE, move || {
        if let Some(app) = weak.upgrade() {
            if let Err(err) = save(&app, &target) {
                eprintln!("captura: {err}");
            }
        }
        let _ = slint::quit_event_loop();
    });
}

/// Deja la ventana como se vería en ese momento, con los mismos avisos que manda el controlador.
fn stage(app: &App, scene: &str) {
    let first = app.get_instances().row_data(0).map(|item| item.id.to_string()).unwrap_or_default();
    match scene {
        "preparando" => {
            window::apply(app, Update::Preparing { id: first });
            window::apply(app, Update::Progress { fraction: 0.62, text: "Recursos: 3180 de 5137 archivos".into() });
            window::apply(app, Update::Notice("Queda poca memoria libre para esta instancia. Si el juego va lento, cerrá otros programas.".into()));
        }
        "jugando" => {
            window::apply(app, Update::Preparing { id: first });
            window::apply(app, Update::Running { window: AfterLaunch::Keep });
        }
        "acerca" => app.set_about_open(true),
        "bloqueo" => window::apply(app, Update::Blocked),
        other => eprintln!("captura: vista desconocida: {other}"),
    }
}

fn save(app: &App, target: &str) -> Result<(), Box<dyn std::error::Error>> {
    let buffer = app.window().take_snapshot()?;
    let mut out = format!("P6\n{} {}\n255\n", buffer.width(), buffer.height()).into_bytes();
    for pixel in buffer.as_slice() {
        out.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
    }
    std::fs::File::create(target)?.write_all(&out)?;
    Ok(())
}
