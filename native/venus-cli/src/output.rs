//! Salida de la CLI que nunca corta el programa.
//!
//! `println!` y `eprintln!` entran en pánico si la escritura falla (la terminal se cerró, `venus play x | head`),
//! y el perfil de release aborta con un pánico: con una partida en curso quedaría sin registrar, el juego seguiría
//! abierto sin nadie que lo siga y el proceso moriría con la sesión de la cuenta en memoria. Acá un error de
//! escritura apaga esa salida y nada más.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

static STDOUT_CLOSED: AtomicBool = AtomicBool::new(false);
static STDERR_CLOSED: AtomicBool = AtomicBool::new(false);

/// Escribe una línea (de una sola vez) si esa salida todavía acepta escrituras; al primer error deja de intentarlo.
fn line(target: &mut dyn Write, closed: &AtomicBool, text: &str) {
    if closed.load(Ordering::Relaxed) {
        return;
    }
    let mut data = String::with_capacity(text.len() + 1);
    data.push_str(text);
    data.push('\n');
    if target.write_all(data.as_bytes()).and_then(|()| target.flush()).is_err() {
        closed.store(true, Ordering::Relaxed);
    }
}

/// Una línea a la salida estándar (resultados y log del juego).
pub fn out(text: impl AsRef<str>) {
    line(&mut std::io::stdout().lock(), &STDOUT_CLOSED, text.as_ref());
}

/// Una línea a la salida de errores (avisos y etapas).
pub fn err(text: impl AsRef<str>) {
    line(&mut std::io::stderr().lock(), &STDERR_CLOSED, text.as_ref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    /// Salida que acepta `good` escrituras y después falla, como una tubería que se cerró del otro lado.
    struct Flaky {
        good: usize,
        attempts: usize,
        written: Vec<u8>,
    }

    impl Write for Flaky {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.attempts += 1;
            if self.good == 0 {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            self.good -= 1;
            self.written.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_broken_output_is_abandoned_without_panicking() {
        let closed = AtomicBool::new(false);
        let mut target = Flaky { good: 1, attempts: 0, written: Vec::new() };
        line(&mut target, &closed, "primera");
        assert_eq!(target.written, b"primera\n");
        assert!(!closed.load(Ordering::Relaxed));

        line(&mut target, &closed, "segunda");
        assert!(closed.load(Ordering::Relaxed), "al primer error se da por cerrada");
        let attempts = target.attempts;
        line(&mut target, &closed, "tercera");
        assert_eq!(target.attempts, attempts, "y no se vuelve a intentar");
        assert_eq!(target.written, b"primera\n");
    }
}
