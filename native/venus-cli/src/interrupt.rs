//! Pedidos de cierre que llegan por señal (Ctrl+C, `kill`, cierre de la terminal) mientras `venus play` tiene una
//! partida. El manejador solo cuenta; quien decide qué hacer es `play_watching`.
//!
//! El juego corre en su propio grupo de procesos, así que el Ctrl+C de la terminal no le llega: sin esto la CLI
//! terminaría sola, el juego quedaría abierto sin nadie que lea su salida y la partida no se registraría.

use std::sync::atomic::{AtomicU32, Ordering};

static REQUESTS: AtomicU32 = AtomicU32::new(0);

/// Cuántas veces se pidió cerrar desde que se instaló el manejador.
pub fn count() -> u32 {
    REQUESTS.load(Ordering::SeqCst)
}

/// Empieza a contar SIGINT, SIGTERM y SIGHUP en lugar de dejar que terminen el programa.
#[cfg(unix)]
pub fn install() {
    extern "C" fn on_signal(_signal: libc::c_int) {
        // Sumar a un atómico es lo único que hace el manejador: es seguro dentro de una señal.
        REQUESTS.fetch_add(1, Ordering::SeqCst);
    }
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: `on_signal` tiene la firma que pide `signal` y solo toca un atómico.
        unsafe { libc::signal(signal, handler) };
    }
}

/// Fuera de Unix no hay manejador: Ctrl+C termina la CLI y el juego sigue abierto.
#[cfg(not(unix))]
pub fn install() {}
