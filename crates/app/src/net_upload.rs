//! Archivos grandes: del disco a la red por trozos, sin cargarlos en
//! memoria. Dos destinos:
//!
//! - El almacén de Discord, como la app oficial: se pide un hueco por
//!   archivo, y Discord dice ahí si cabe en el límite de la cuenta o del
//!   servidor. Saltárselo no es posible.
//! - Litterbox, solo si el usuario lo acepta para esos archivos: un enlace
//!   público que se borra a las 72 horas.
//!
//! Ninguna de las dos subidas lleva el token.

use std::io::Read;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use bytes::Bytes;
use dl_core::media::{self, Slot};

use super::*;
use crate::files::{self, Picked};

/// Un cambio de nombre posterior a la vista previa debe respetar el spoiler.
pub(super) fn spoilers<T>(files: &[(String, T)]) -> Vec<bool> {
    files
        .iter()
        .map(|(name, _)| name.starts_with("SPOILER_"))
        .collect()
}

pub(super) fn restore_spoilers<T>(files: &mut [(String, T)], hidden: &[bool]) {
    for ((name, _), &hide) in files.iter_mut().zip(hidden) {
        if hide && !name.starts_with("SPOILER_") {
            name.insert_str(0, "SPOILER_");
        }
    }
}

/// Subida que el usuario canceló (su `seq`); 0: ninguna.
static CANCELLED: AtomicU64 = AtomicU64::new(0);

pub fn cancel(seq: u64) {
    CANCELLED.store(seq, Ordering::Relaxed);
}

const CHUNK: usize = 256 * 1024;
const STOPPED: &str = "Subida cancelada.";
const STORE_FAILED: &str = "No se pudo subir el archivo. Inténtalo otra vez.";
const HOST_FAILED: &str = "Litterbox no aceptó el archivo. Inténtalo más tarde.";
const HOST_REFUSES: &str =
    "Litterbox no acepta .exe, .scr, .cpl, .jar ni .doc: comprímelo en un .zip.";
const HOST: &str = "https://litterbox.catbox.moe/resources/internals/api.php";
/// Donde quedan los archivos: solo se publica un enlace de aquí.
const HOST_FILES: &str = "https://litter.catbox.moe/";

/// Avance de una tanda entera, en tanto por ciento.
pub struct Progress<'a> {
    emit: Emit<'a>,
    seq: u64,
    sent: Arc<AtomicU64>,
    total: u64,
}

impl<'a> Progress<'a> {
    pub fn new(emit: Emit<'a>, seq: u64, files: &[Picked]) -> Self {
        Progress {
            emit,
            seq,
            sent: Arc::default(),
            total: files.iter().map(|f| f.size).sum::<u64>().max(1),
        }
    }

    fn stopped(&self) -> bool {
        CANCELLED.load(Ordering::Relaxed) == self.seq
    }

    /// Espera a `request` y cuenta el avance; `None` si se cancela.
    async fn watch<T>(&self, request: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(request);
        let mut last = None;
        loop {
            if self.stopped() {
                return None;
            }
            let sent = self.sent.load(Ordering::Relaxed).min(self.total);
            let now = (sent * 100 / self.total) as u8;
            if last != Some(now) {
                last = Some(now);
                (self.emit)(UiUpdate::UploadProgress(now));
            }
            tokio::select! {
                done = &mut request => return Some(done),
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    }
}

/// Cuerpo de una petición leído en otro hilo: `head`, el archivo y `tail`.
struct FileBody {
    chunks: mpsc::Receiver<std::io::Result<Bytes>>,
    left: u64,
}

impl FileBody {
    fn open(file: &Picked, head: Vec<u8>, tail: Vec<u8>, sent: &Arc<AtomicU64>) -> Self {
        let (tx, chunks) = mpsc::channel(2);
        let left = head.len() as u64 + file.size + tail.len() as u64;
        let (path, size, sent) = (file.path.clone(), file.size, Arc::clone(sent));
        tokio::task::spawn_blocking(move || {
            let read = || -> std::io::Result<()> {
                let gone = |_| std::io::Error::from(std::io::ErrorKind::BrokenPipe);
                if !head.is_empty() {
                    tx.blocking_send(Ok(head.into())).map_err(gone)?;
                }
                let mut file = std::fs::File::open(path)?;
                let mut rest = size;
                while rest > 0 {
                    let mut chunk = vec![0; CHUNK.min(usize::try_from(rest).unwrap_or(CHUNK))];
                    // Un archivo que encogió corta la subida: nunca se rellena.
                    file.read_exact(&mut chunk)?;
                    rest -= chunk.len() as u64;
                    let n = chunk.len() as u64;
                    tx.blocking_send(Ok(chunk.into())).map_err(gone)?;
                    sent.fetch_add(n, Ordering::Relaxed);
                }
                if !tail.is_empty() {
                    tx.blocking_send(Ok(tail.into())).map_err(gone)?;
                }
                Ok(())
            };
            if let Err(e) = read() {
                let _ = tx.blocking_send(Err(e));
            }
        });
        FileBody { chunks, left }
    }
}

impl http_body::Body for FileBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::io::Result<http_body::Frame<Bytes>>>> {
        self.chunks.poll_recv(cx).map(|chunk| {
            chunk.map(|chunk| {
                let chunk = chunk?;
                self.left = self.left.saturating_sub(chunk.len() as u64);
                Ok(http_body::Frame::data(chunk))
            })
        })
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    /// Exacto: los almacenes exigen `Content-Length`.
    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.left)
    }
}

/// Cliente aparte, sin las cabeceras de la sesión.
fn client(rest: &Rest) -> Result<reqwest::Client, NetError> {
    crate::tls::client()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(rest.base.starts_with("https://"))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| NetError::Network)
}

/// `url` tal cual; con un servidor falso (pruebas), la misma ruta en él.
fn address(rest: &Rest, url: &str) -> String {
    if rest.base.starts_with("https://") {
        return url.to_owned();
    }
    let path = url.splitn(4, '/').nth(3).unwrap_or_default();
    format!("{}/{path}", rest.base)
}

async fn describe(chosen: &[Picked]) -> Result<Vec<Picked>, NetError> {
    let chosen = chosen.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut now = files::describe(chosen.iter().map(|f| f.path.clone()).collect())?;
        for (f, c) in now.iter_mut().zip(&chosen) {
            f.name.clone_from(&c.name);
        }
        files::check(&now)?;
        Ok(now)
    })
    .await
    .map_err(|_| NetError::Files(t!(files::UNREADABLE)))?
    .map_err(NetError::Files)
}

/// Por el almacén de Discord. [`NetError::TooBig`] si no cabe.
pub async fn to_discord(
    rest: &mut Rest,
    channel: u64,
    content: &str,
    chosen: &[Picked],
    reply_to: Option<u64>,
    nonce: u64,
    progress: &Progress<'_>,
) -> Result<Vec<u8>, NetError> {
    let now = describe(chosen).await?;
    let mut names: Vec<(String, ())> = now.iter().map(|f| (f.name.clone(), ())).collect();
    let hidden = spoilers(&names);
    crate::plugins::filenames(&mut names);
    restore_spoilers(&mut names, &hidden);
    let list: Vec<(String, u64)> = names
        .into_iter()
        .zip(&now)
        .map(|((name, ()), f)| (rest::upload_filename(&name), f.size))
        .collect();
    // Antes de subir nada: un mensaje que Discord no aceptaría.
    if content.chars().count() > rest::MAX_CONTENT_CHARS {
        return Err(NetError::Invalid(RestError::TooLong));
    }
    let slots = match rest.call(&media::file_slots(channel, &list)).await {
        Ok(body) => media::parse_slots(&body, list.len()).ok_or(NetError::BadResponse)?,
        // El tamaño es lo único que Discord puede rechazar aquí.
        Err(NetError::Status(400 | 413)) => return Err(NetError::TooBig),
        Err(e) => return Err(e),
    };
    let http = client(rest)?;
    for (file, Slot { url, .. }) in now.iter().zip(&slots) {
        if !media::upload_allowed(url) {
            return Err(NetError::BadResponse);
        }
        let body = FileBody::open(file, Vec::new(), Vec::new(), &progress.sent);
        crate::guard::contact(url, t!("Subidas"));
        let request = http
            .put(address(rest, url))
            .header(CONTENT_TYPE, "application/octet-stream")
            .timeout(upload_timeout(file.size))
            .body(reqwest::Body::wrap(body))
            .send();
        let answer = progress.watch(request).await;
        if !answer
            .ok_or(NetError::Files(t!(STOPPED)))?
            .is_ok_and(|r| r.status().is_success())
        {
            return Err(NetError::Files(t!(STORE_FAILED)));
        }
    }
    let sent: Vec<(&str, &str)> = list
        .iter()
        .zip(&slots)
        .map(|((name, _), slot)| (name.as_str(), slot.name.as_str()))
        .collect();
    let req = media::send_uploaded(channel, content, &sent, reply_to, nonce);
    rest.call(&crate::plugins::uploaded_reply(req, reply_to))
        .await
}

/// `true` si Litterbox rechaza ese tipo de archivo.
fn refused(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    let ext = ext.to_ascii_lowercase();
    matches!(ext.as_str(), "exe" | "scr" | "cpl" | "jar") || ext.starts_with("doc")
}

/// El enlace de la respuesta, si es uno suyo y nada más.
fn link(body: &str) -> Option<&str> {
    let body = body.trim();
    let name = body.strip_prefix(HOST_FILES)?;
    (1..=64).contains(&name.len()).then_some(())?;
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        .then_some(body)
}

/// Por Litterbox: sube cada archivo y manda los enlaces como texto.
pub async fn outside(
    rest: &mut Rest,
    channel: u64,
    content: &str,
    chosen: &[Picked],
    reply_to: Option<u64>,
    nonce: u64,
    progress: &Progress<'_>,
) -> Result<Vec<u8>, NetError> {
    let now = describe(chosen).await?;
    if now.iter().any(|f| {
        refused(&f.name)
            || f.path
                .file_name()
                .is_some_and(|n| refused(&n.to_string_lossy()))
    }) {
        return Err(NetError::Files(t!(HOST_REFUSES)));
    }
    // Se comprueba con sitio para los enlaces antes de subir nada.
    if content.chars().count() + now.len() * 100 > 2000 {
        return Err(NetError::Invalid(RestError::TooLong));
    }
    let http = client(rest)?;
    let mut text = content.to_owned();
    for file in &now {
        // Solo viaja la extensión: el nombre puede decir cosas del usuario.
        let ext: String = file
            .name
            .rsplit_once('.')
            .map(|(_, e)| e)
            .filter(|e| (1..=10).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()))
            .unwrap_or("bin")
            .to_ascii_lowercase();
        let mark = format!("----DisCol{:032x}", rand::random::<u128>());
        let head = format!(
            "--{mark}\r\nContent-Disposition: form-data; name=\"reqtype\"\r\n\r\nfileupload\r\n\
             --{mark}\r\nContent-Disposition: form-data; name=\"time\"\r\n\r\n72h\r\n\
             --{mark}\r\nContent-Disposition: form-data; name=\"fileToUpload\"; \
             filename=\"archivo.{ext}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        );
        let tail = format!("\r\n--{mark}--\r\n");
        let body = FileBody::open(file, head.into(), tail.into(), &progress.sent);
        crate::guard::contact(HOST, t!("Archivos temporales"));
        let request = http
            .post(address(rest, HOST))
            .header(
                CONTENT_TYPE,
                format!("multipart/form-data; boundary={mark}"),
            )
            .timeout(upload_timeout(file.size))
            .body(reqwest::Body::wrap(body))
            .send();
        let answer = async {
            let mut answer = request.await.ok().filter(|a| a.status().is_success())?;
            let mut text = Vec::new();
            while let Some(part) = answer.chunk().await.ok()? {
                text.extend_from_slice(&part);
                // Una línea con el enlace: más que eso no es una respuesta.
                if text.len() > 1024 {
                    return None;
                }
            }
            String::from_utf8(text).ok()
        };
        let answer = progress
            .watch(answer)
            .await
            .ok_or(NetError::Files(t!(STOPPED)))?;
        let url = answer
            .as_deref()
            .and_then(link)
            .ok_or(NetError::Files(t!(HOST_FAILED)))?;
        if !text.is_empty() {
            text.push('\n');
        }
        if file.name.starts_with("SPOILER_") {
            text.push_str("||");
            text.push_str(url);
            text.push_str("||");
        } else {
            text.push_str(url);
        }
    }
    let req = rest::send_message(channel, &text, reply_to, nonce)?;
    rest.call(&crate::plugins::reply(req, reply_to)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoilers_survive_renaming_once() {
        let mut files = [("SPOILER_a.png".to_owned(), ()), ("b.png".to_owned(), ())];
        let hidden = spoilers(&files);
        files[0].0 = "1.png".into();
        restore_spoilers(&mut files, &hidden);
        restore_spoilers(&mut files, &hidden);
        assert_eq!(files[0].0, "SPOILER_1.png");
        assert_eq!(files[1].0, "b.png");
    }

    #[test]
    fn outside_links_are_only_its_own() {
        assert_eq!(
            link("https://litter.catbox.moe/ab12cd.mp4\n"),
            Some("https://litter.catbox.moe/ab12cd.mp4")
        );
        for bad in [
            "",
            "https://litter.catbox.moe/",
            "https://litter.catbox.moe.evil.test/a.mp4",
            "https://litter.catbox.moe/a.mp4 @everyone",
            "https://litter.catbox.moe/a/../b",
            "No request type given",
        ] {
            assert_eq!(link(bad), None, "{bad}");
        }
    }

    #[test]
    fn outside_refuses_the_types_it_would_reject() {
        for name in ["a.exe", "A.EXE", "b.jar", "c.docx"] {
            assert!(refused(name), "{name}");
        }
        for name in ["a.zip", "video.mp4", "exe", "sin"] {
            assert!(!refused(name), "{name}");
        }
    }
}
