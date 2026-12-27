//! Señales que atiende la ventana. Los manejadores solo anotan el pedido en un atómico; un temporizador de la
//! interfaz (`window::watch_signals`) los consulta y decide qué hacer.
//!
//! - SIGTERM, SIGHUP y SIGINT (cierre de sesión, `kill`, Ctrl+C en la terminal que la abrió): cerrar como si se
//!   hubiera cerrado la ventana, para soltar el modo y dejar `performance.pid` en `null`.
//! - SIGUSR1 (`venus_core::osproc::RAISE_SIGNAL`, protocolo §3.7): otra copia de este programa, o el modo Calidad,
//!   piden que esta ventana vuelva a mostrarse (estaba oculta por una partida o se cerró con el juego abierto).
//!
//! Fuera de Unix no hay señales: los pedidos nunca llegan.

use std::sync::atomic::{AtomicBool, Ordering};

static QUIT: AtomicBool = AtomicBool::new(false);
static RAISE: AtomicBool = AtomicBool::new(false);

/// Verdadero una sola vez por cada tanda de pedidos de cierre.
pub fn take_quit() -> bool {
    QUIT.swap(false, Ordering::SeqCst)
}

/// Verdadero una sola vez por cada tanda de pedidos de volver a mostrarse.
pub fn take_raise() -> bool {
    RAISE.swap(false, Ordering::SeqCst)
}

/// Empieza a anotar las señales en lugar de dejar que terminen el programa.
#[cfg(unix)]
pub fn install() {
    extern "C" fn on_quit(_signal: libc::c_int) {
        // Escribir un atómico es lo único que hace el manejador: es seguro dentro de una señal.
        QUIT.store(true, Ordering::SeqCst);
    }
    extern "C" fn on_raise(_signal: libc::c_int) {
        RAISE.store(true, Ordering::SeqCst);
    }
    let quit = on_quit as extern "C" fn(libc::c_int) as libc::sighandler_t;
    let raise = on_raise as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        // SAFETY: `on_quit` tiene la firma que pide `signal` y solo toca un atómico.
        unsafe { libc::signal(signal, quit) };
    }
    // SAFETY: lo mismo para `on_raise`.
    unsafe { libc::signal(venus_core::osproc::RAISE_SIGNAL, raise) };
}

#[cfg(not(unix))]
pub fn install() {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn signals_are_noted_once_and_do_not_end_the_program() {
        install();
        assert!(!take_raise() && !take_quit());
        // SAFETY: señales a este mismo proceso, que ya tiene sus manejadores instalados.
        unsafe {
            libc::raise(venus_core::osproc::RAISE_SIGNAL);
            libc::raise(libc::SIGTERM);
            libc::raise(libc::SIGHUP);
        }
        assert!(take_raise(), "SIGUSR1 es el pedido de mostrarse");
        assert!(!take_raise(), "se entrega una sola vez");
        assert!(take_quit(), "SIGTERM y SIGHUP piden cerrar");
        assert!(!take_quit());
    }
}
