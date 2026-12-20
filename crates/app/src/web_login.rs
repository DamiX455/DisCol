//! Inicio de sesión con correo y contraseña en la página oficial de
//! Discord. La abre el auxiliar (`--source login`) en su propia ventana y
//! con WebView2, que así solo existe mientras dura el inicio de sesión.
//! DisCol no ve la contraseña: recibe la sesión que Discord le da a la página.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::token::Token;

pub enum WebEvent {
    Token(Token),
    /// La ventana se cerró sin entrar.
    Closed,
    Failed(&'static str),
}

/// Cierra la ventana de inicio de sesión al soltarlo.
pub struct WebHandle(#[allow(dead_code)] oneshot::Sender<()>);

const NO_BROWSER: &str = "No se pudo abrir la página de Discord: falta WebView2 de Microsoft \
                          o no responde. Entra con el código QR.";
const NO_HELPER: &str = "No se pudo abrir la ventana de inicio de sesión. Reinstala DisCol o \
                         entra con el código QR.";

pub fn spawn(on_event: impl FnOnce(WebEvent) + Send + 'static) -> io::Result<WebHandle> {
    let (cancel, closed) = oneshot::channel();
    std::thread::Builder::new()
        .name("inicio de sesión".into())
        .spawn(move || {
            let event = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| {
                    rt.block_on(async {
                        tokio::select! {
                            biased;
                            _ = closed => None,
                            event = session() => Some(event),
                        }
                    })
                });
            clean();
            if let Some(event) = event {
                on_event(event);
            }
        })?;
    Ok(WebHandle(cancel))
}

async fn session() -> WebEvent {
    // Soltar el Job cierra el auxiliar y todos los procesos de WebView2.
    match crate::share::open_helper(&["--source", "login"]).await {
        Ok((_job, mut pipe)) => read(&mut pipe).await,
        Err(_) => WebEvent::Failed(t!(NO_HELPER)),
    }
}

/// `1`, longitud (u16) y sesión; `2` sin WebView2; fin del pipe si se cerró.
async fn read(pipe: &mut (impl AsyncRead + Unpin)) -> WebEvent {
    match pipe.read_u8().await {
        Ok(1) => {}
        Ok(_) => return WebEvent::Failed(t!(NO_BROWSER)),
        Err(_) => return WebEvent::Closed,
    }
    let Ok(len @ 1..=512) = pipe.read_u16_le().await else {
        return WebEvent::Failed(t!(NO_HELPER));
    };
    let mut value = Zeroizing::new(vec![0; usize::from(len)]);
    if pipe.read_exact(&mut value).await.is_err() {
        return WebEvent::Failed(t!(NO_HELPER));
    }
    match std::str::from_utf8(&value) {
        Ok(s) if s.bytes().all(|b| b.is_ascii_graphic()) => WebEvent::Token(Token::new(s)),
        _ => WebEvent::Failed(t!(NO_HELPER)),
    }
}

/// Borra la carpeta de trabajo de WebView2, que tarda un poco en soltarla.
fn clean() {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = std::path::Path::new(&base).join(r"DiscordLigero\entrar");
    for _ in 0..20 {
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn event(mut wire: &[u8]) -> WebEvent {
        read(&mut wire).await
    }

    #[tokio::test]
    async fn web_login_reads_the_helper_answers() {
        let fake = "aaa.bbb.ccc";
        let mut wire = vec![1, fake.len() as u8, 0];
        wire.extend(fake.as_bytes());
        assert!(matches!(event(&wire).await, WebEvent::Token(t) if t.expose() == fake));
        assert!(matches!(event(&[]).await, WebEvent::Closed));
        assert!(matches!(event(&[2]).await, WebEvent::Failed(_)));
        // Cortado, vacío, demasiado largo o con saltos de línea: nunca es una sesión.
        for bad in [
            &wire[..8],
            &[1, 0, 0],
            &[1, 255, 255],
            &[1, 3, 0, b'a', b'\n', b'b'],
        ] {
            assert!(matches!(event(bad).await, WebEvent::Failed(_)), "{bad:?}");
        }
    }
}
