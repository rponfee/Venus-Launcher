//! Ícono en la bandeja del sistema: jugar una instancia sin abrir la ventana, volver a mostrarla, pasar al modo
//! Calidad o salir. Es opcional: si el escritorio no tiene bandeja (o no se pudo crear), el programa sigue igual.
//!
//! Con `--tray` el programa arranca sin ventana y cerrarla no lo termina: queda en la bandeja hasta elegir Salir.
//! Mientras está ahí, el modo Rendimiento sigue abierto y el modo Calidad no puede usar la carpeta de datos.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use slint::{ModelRc, VecModel};

use crate::controller::Controller;
use crate::view::Snapshot;
use crate::{Tray, TrayItem};

/// Argumento para arrancar en la bandeja.
pub const FLAG: &str = "--tray";
/// Instancias que se ofrecen en el menú: más que esto deja de ser un acceso rápido.
const MAX_ITEMS: usize = 6;

thread_local! {
    // La bandeja vive en el hilo de la interfaz, igual que la ventana.
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Se pidió quedar en la bandeja (`--tray`) y la bandeja existe.
static RESIDENT: AtomicBool = AtomicBool::new(false);

pub fn resident() -> bool {
    RESIDENT.load(Ordering::SeqCst)
}

/// Las instancias que se pueden jugar acá, en el orden de la ventana, con el texto del menú.
pub fn items(snapshot: &Snapshot) -> Vec<(String, String)> {
    snapshot.instances.iter().filter(|row| row.blocked.is_none()).take(MAX_ITEMS).map(|row| (row.id.clone(), format!("Jugar {}", row.name))).collect()
}

/// Crea el ícono y conecta su menú. `stay`: quedar en la bandeja al cerrar la ventana. Devuelve si se creó.
pub fn create(controller: &Arc<Controller>, stay: bool) -> bool {
    let tray = match Tray::new() {
        Ok(tray) => tray,
        Err(err) => {
            eprintln!("venus-performance: sin ícono en la bandeja: {err}");
            return false;
        }
    };
    let target = Arc::clone(controller);
    tray.on_play(move |id| target.play(&id));
    let target = Arc::clone(controller);
    tray.on_show_window(move || target.raise_requested());
    let target = Arc::clone(controller);
    tray.on_switch_quality(move || target.switch_to_quality());
    let target = Arc::clone(controller);
    tray.on_quit(move || {
        // Con una partida en curso el programa sigue hasta registrarla; sin partida termina ya.
        if target.close_requested() {
            let _ = slint::quit_event_loop();
        }
    });
    if let Err(err) = tray.show() {
        eprintln!("venus-performance: sin ícono en la bandeja: {err}");
        return false;
    }
    RESIDENT.store(stay, Ordering::SeqCst);
    TRAY.with(|slot| *slot.borrow_mut() = Some(tray));
    true
}

/// Pone en el menú las instancias releídas. Solo en el hilo de la interfaz.
pub fn show_snapshot(snapshot: &Snapshot) {
    TRAY.with(|slot| {
        if let Some(tray) = slot.borrow().as_ref() {
            let list: Vec<TrayItem> = items(snapshot).into_iter().map(|(id, title)| TrayItem { id: id.into(), title: title.into() }).collect();
            tray.set_instances(ModelRc::new(VecModel::from(list)));
            tray.set_quality_available(snapshot.quality_problem.is_none());
        }
    });
}

/// Con una partida en curso no se ofrece jugar otra ni cambiar de modo.
pub fn set_busy(busy: bool) {
    TRAY.with(|slot| {
        if let Some(tray) = slot.borrow().as_ref() {
            tray.set_busy(busy);
        }
    });
}

/// Suelta el ícono antes de terminar el programa.
pub fn remove() {
    RESIDENT.store(false, Ordering::SeqCst);
    TRAY.with(|slot| slot.borrow_mut().take());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{AccountLine, InstanceRow};

    fn row(id: &str, name: &str, blocked: Option<&str>) -> InstanceRow {
        InstanceRow { id: id.into(), name: name.into(), version: String::new(), played: String::new(), loader: String::new(), blocked: blocked.map(str::to_string) }
    }

    fn snapshot(instances: Vec<InstanceRow>) -> Snapshot {
        Snapshot { instances, account: AccountLine { name: String::new(), kind: String::new(), problem: None }, quality_problem: None, suggested: None }
    }

    #[test]
    fn only_playable_instances_are_offered_in_window_order() {
        let snap = snapshot(vec![row("a", "Fabric 26.2", None), row("b", "Sin instalar", Some("falta instalar")), row("c", "Vanilla", None)]);
        assert_eq!(items(&snap), vec![("a".to_string(), "Jugar Fabric 26.2".to_string()), ("c".to_string(), "Jugar Vanilla".to_string())]);
    }

    #[test]
    fn the_menu_stays_short() {
        let many = (0..20).map(|n| row(&format!("i{n}"), &format!("Instancia {n}"), None)).collect();
        let offered = items(&snapshot(many));
        assert_eq!(offered.len(), MAX_ITEMS);
        assert_eq!(offered[0].0, "i0");
    }

    #[test]
    fn without_a_tray_nothing_is_resident_and_updates_are_ignored() {
        assert!(!resident());
        show_snapshot(&snapshot(vec![row("a", "A", None)]));
        set_busy(true);
        remove();
    }
}
