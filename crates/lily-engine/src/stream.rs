//! Un archivo o una emisora de la red leídos por trozos: un hilo descarga y
//! llena un anillo pequeño, y el descodificador lo vacía. Nunca hay más de
//! [`RING`] bytes de la canción en memoria.
//!
//! Avanzar o retroceder pide el trozo con `Range`. Si la conexión se corta,
//! se vuelve a pedir desde donde iba.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lily_proto::{Code, Fault};
use symphonia::core::io::MediaSource;
use ureq::ResponseExt;
use ureq::http::Response;

use crate::net::{Kind, Net, Result};

/// 16 s a 256 kbit/s; unos 4 s de FLAC.
const RING: usize = 512 * 1024;
/// Lo ya leído que se guarda, para volver un poco atrás sin pedir nada.
const BEHIND: usize = 64 * 1024;
/// Hasta aquí sale más a cuenta esperar que abrir otra conexión.
const AHEAD: u64 = 128 * 1024;
const CHUNK: usize = 16 * 1024;
/// Lo que aguanta el descodificador sin que llegue nada.
const PATIENCE: Duration = Duration::from_secs(25);
/// Lo que se espera, en total, a quien pide un momento.
const MOMENT: Duration = Duration::from_secs(15);

/// Qué hay que descargar.
pub struct Remote {
    pub kind: Kind,
    /// Dirección estable: si la definitiva caduca, se vuelve a esta.
    pub url: String,
}

struct State {
    ring: Box<[u8]>,
    /// Posición en el archivo del primer byte guardado, y cuántos hay.
    start: u64,
    len: usize,
    /// Por dónde lee el descodificador.
    read: u64,
    /// Nueva posición de descarga pedida al saltar.
    jump: Option<u64>,
    total: Option<u64>,
    eof: bool,
    failed: Option<Fault>,
    stop: bool,
}

impl State {
    fn end(&self) -> u64 {
        self.start + self.len as u64
    }

    /// Hueco para escribir: lo leído hace tiempo se puede pisar.
    fn room(&mut self) -> usize {
        let keep = self.read.saturating_sub(BEHIND as u64);
        if keep > self.start {
            let drop = ((keep - self.start) as usize).min(self.len);
            self.start += drop as u64;
            self.len -= drop;
        }
        self.ring.len() - self.len
    }

    fn write(&mut self, data: &[u8]) {
        let size = self.ring.len();
        let at = (self.end() % size as u64) as usize;
        let first = data.len().min(size - at);
        self.ring[at..at + first].copy_from_slice(&data[..first]);
        self.ring[..data.len() - first].copy_from_slice(&data[first..]);
        self.len += data.len();
    }

    fn take(&mut self, out: &mut [u8]) -> usize {
        let size = self.ring.len();
        let n = out
            .len()
            .min((self.end().saturating_sub(self.read)) as usize);
        let at = (self.read % size as u64) as usize;
        let first = n.min(size - at);
        out[..first].copy_from_slice(&self.ring[at..at + first]);
        out[first..n].copy_from_slice(&self.ring[..n - first]);
        self.read += n as u64;
        n
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Lo que se supo al abrir.
pub struct Opened {
    pub source: HttpSource,
    /// Tipo que dice el servidor, sin parámetros.
    pub mime: String,
    pub live: bool,
}

pub struct HttpSource {
    shared: Arc<Shared>,
    ranges: bool,
    total: Option<u64>,
}

/// Corta la descarga desde otro hilo, sin esperar al descodificador.
#[derive(Clone)]
pub struct Stopper(Arc<Shared>);

impl Stopper {
    pub fn stop(&self) {
        self.0.lock().stop = true;
        self.0.wake.notify_all();
    }
}

impl HttpSource {
    pub fn stopper(&self) -> Stopper {
        Stopper(self.shared.clone())
    }
}

type Now = Box<dyn Fn(String) + Send>;

/// Abre `remote`. `now` recibe lo que la emisora dice que suena.
pub fn open(net: &Arc<Net>, remote: Remote, now: Now) -> Result<Opened> {
    let mut link = Link::new(net.clone(), remote, now);
    // A quien pide esperar se le espera, y cada vez más: Wikimedia lo hace a
    // la tercera petición seguida de quien no dice cómo contactarle.
    let (mut left, mut rest) = (MOMENT, Duration::from_secs(2));
    while let Err(fault) = link.connect(0) {
        let wait = rest.max(net.rest(&link.remote.url));
        if fault.code != Code::RateLimited || wait > left {
            return Err(fault);
        }
        std::thread::sleep(wait);
        (left, rest) = (left - wait, rest * 2);
    }
    let (mime, total, ranges, live) = (link.mime.clone(), link.total, link.ranges, link.live);
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            ring: vec![0; RING].into(),
            start: 0,
            len: 0,
            read: 0,
            jump: None,
            total,
            eof: false,
            failed: None,
            stop: false,
        }),
        wake: Condvar::new(),
    });
    let task = shared.clone();
    std::thread::Builder::new()
        .name("lily-red".into())
        .stack_size(256 * 1024)
        .spawn(move || link.run(&task))
        .map_err(|_| Fault::new(Code::Internal, "No se pudo empezar la descarga."))?;
    Ok(Opened {
        source: HttpSource {
            shared,
            ranges,
            total,
        },
        mime,
        live,
    })
}

/// La conexión, vista desde el hilo que descarga.
struct Link {
    net: Arc<Net>,
    remote: Remote,
    /// Dirección final tras las redirecciones: ahorra repetirlas al saltar.
    settled: Option<String>,
    body: Option<Box<dyn Read + Send>>,
    mime: String,
    total: Option<u64>,
    ranges: bool,
    live: bool,
    icy: Option<Icy>,
    now: Now,
}

impl Link {
    fn new(net: Arc<Net>, remote: Remote, now: Now) -> Self {
        Self {
            net,
            remote,
            settled: None,
            body: None,
            mime: String::new(),
            total: None,
            ranges: false,
            live: false,
            icy: None,
            now,
        }
    }

    fn connect(&mut self, at: u64) -> Result<()> {
        self.body = None;
        let first = self.settled.is_none();
        let settled = self.settled.clone();
        let mut response = match settled {
            // Las direcciones firmadas caducan: si falla, la original.
            Some(url) => match self.request(&url, at) {
                Ok(response) => response,
                Err(_) => {
                    self.settled = None;
                    self.request(&self.remote.url.clone(), at)?
                }
            },
            None => self.request(&self.remote.url.clone(), at)?,
        };
        let mut mime = mime(&response);
        if self.remote.kind == Kind::Radio && is_list(&mime, &response.get_uri().to_string()) {
            let mut text = Vec::new();
            let _ = response
                .into_body()
                .into_reader()
                .take(16 * 1024)
                .read_to_end(&mut text);
            let url = first_address(&String::from_utf8_lossy(&text)).ok_or_else(unsupported)?;
            self.remote.url = url.clone();
            response = self.request(&url, at)?;
            mime = self::mime(&response);
            if is_list(&mime, &url) {
                return Err(unsupported());
            }
        }
        if mime.starts_with("text/") || mime.starts_with("image/") || mime.contains("mpegurl") {
            return Err(unsupported());
        }
        let header = |name: &str| Some(response.headers().get(name)?.to_str().ok()?.to_owned());
        let partial = response.status().as_u16() == 206;
        let total = if partial {
            header("content-range").and_then(|v| v.rsplit('/').next()?.parse().ok())
        } else {
            header("content-length").and_then(|v| v.parse().ok())
        };
        let icy = header("icy-metaint")
            .and_then(|v| v.parse().ok())
            .and_then(Icy::new);
        if first && self.mime.is_empty() {
            self.mime = mime;
            self.total = total;
            self.ranges = partial && total.is_some();
            self.live = self.remote.kind == Kind::Radio && total.is_none();
        } else if !self.live && (total != self.total || partial != self.ranges) {
            // Otro archivo distinto en la misma dirección.
            return Err(Fault::new(
                Code::Network,
                "El archivo cambió mientras sonaba.",
            ));
        }
        self.icy = icy;
        self.settled = Some(response.get_uri().to_string());
        let mut body: Box<dyn Read + Send> = Box::new(
            response
                .into_body()
                .into_with_config()
                .limit(u64::MAX)
                .reader(),
        );
        // Sin `Range` se llega a la posición leyendo, si está cerca.
        if at > 0 && !partial && !self.live {
            if at > 4 * 1024 * 1024 {
                return Err(unsupported());
            }
            io::copy(&mut (&mut body).take(at), &mut io::sink())
                .map_err(|_| Fault::new(Code::Network, "Se cortó la conexión."))?;
        }
        self.body = Some(body);
        Ok(())
    }

    fn request(&self, url: &str, at: u64) -> Result<Response<ureq::Body>> {
        let range = format!("bytes={at}-");
        let mut headers = vec![("accept-encoding", "identity")];
        if self.remote.kind == Kind::Radio {
            headers.push(("icy-metadata", "1"));
        } else {
            headers.push(("range", range.as_str()));
        }
        self.net.open(self.remote.kind, url, &headers, None)
    }

    fn run(mut self, shared: &Shared) {
        let mut chunk = vec![0; CHUNK];
        let mut tries = 0;
        loop {
            // Espera a que haya sitio, o a que pidan otro sitio.
            let at = {
                let mut state = shared.lock();
                loop {
                    if state.stop {
                        return;
                    }
                    if let Some(at) = state.jump.take() {
                        self.body = None;
                        (state.start, state.len) = (at, 0);
                        // Al final justo no hay nada que pedir.
                        (state.eof, state.failed) = (state.total == Some(at), None);
                        tries = 0;
                        shared.wake.notify_all();
                        continue;
                    }
                    if !state.eof && state.failed.is_none() && state.room() >= CHUNK {
                        break;
                    }
                    state = shared
                        .wake
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                state.end()
            };
            let result = if self.body.is_none() {
                self.connect(at).map(|()| None)
            } else {
                self.fill(&mut chunk).map(Some)
            };
            let mut state = shared.lock();
            if state.stop {
                return;
            }
            // Pidieron otra posición mientras tanto: esto ya no sirve.
            if state.jump.is_some() {
                continue;
            }
            match result {
                Ok(None) => {}
                Ok(Some(0)) => {
                    self.body = None;
                    let end = state.end();
                    // Un directo no termina, y un archivo termina entero.
                    let cut = self.live || state.total.is_some_and(|t| end < t);
                    if !cut {
                        state.eof = true;
                    } else if tries >= 5 {
                        state.failed = Some(Fault::new(Code::Network, "Se cortó la conexión."));
                    } else {
                        tries += 1;
                        drop(state);
                        pause(shared, tries, Duration::ZERO);
                    }
                }
                Ok(Some(n)) => {
                    tries = 0;
                    state.write(&chunk[..n]);
                }
                Err(fault) => {
                    self.body = None;
                    let fatal = !matches!(
                        fault.code,
                        Code::Network | Code::Timeout | Code::RateLimited
                    );
                    if fatal || tries >= 5 {
                        state.failed = Some(fault);
                    } else {
                        tries += 1;
                        drop(state);
                        pause(shared, tries, self.net.rest(&self.remote.url));
                    }
                }
            }
            shared.wake.notify_all();
        }
    }

    /// Lee un trozo y aparta los textos de la emisora. 0 es el final.
    fn fill(&mut self, chunk: &mut [u8]) -> Result<usize> {
        let Some(body) = self.body.as_mut() else {
            return Ok(0);
        };
        loop {
            let n = match body.read(chunk) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(Fault::new(Code::Network, "Se cortó la conexión.")),
            };
            let Some(icy) = self.icy.as_mut().filter(|_| n > 0) else {
                return Ok(n);
            };
            let kept = icy.strip(&mut chunk[..n], &self.now);
            if kept > 0 {
                return Ok(kept);
            }
        }
    }
}

/// Espera creciente antes de reconectar, que se corta al parar o saltar. Como
/// poco, `rest`: lo que pidió el servidor.
fn pause(shared: &Shared, tries: u32, rest: Duration) {
    let wait = Duration::from_millis(300 << tries.min(5)).max(rest.min(MOMENT));
    let state = shared.lock();
    let _ = shared
        .wake
        .wait_timeout_while(state, wait, |s| !s.stop && s.jump.is_none());
}

fn unsupported() -> Fault {
    Fault::new(Code::Unsupported, "Ese formato no se puede reproducir.")
}

fn mime(response: &Response<ureq::Body>) -> String {
    let value = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok());
    let mime = value
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default();
    mime.trim().to_ascii_lowercase()
}

/// Una emisora puede dar un archivito con su dirección dentro (M3U o PLS).
fn is_list(mime: &str, url: &str) -> bool {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    matches!(
        mime,
        "audio/x-mpegurl"
            | "audio/mpegurl"
            | "application/x-mpegurl"
            | "application/mpegurl"
            | "audio/x-scpls"
            | "application/pls+xml"
            | "audio/scpls"
    ) || (!mime.starts_with("audio/") && [".m3u", ".pls"].iter().any(|end| path.ends_with(end)))
}

fn first_address(text: &str) -> Option<String> {
    // Un M3U8 de trozos (HLS) no es una lista de emisoras.
    if text.contains("#EXT-X-") {
        return None;
    }
    text.lines()
        .map(|line| {
            let line = line.trim();
            // PLS: «File1=http://…».
            match line.split_once('=') {
                Some((key, value)) if key.to_ascii_lowercase().starts_with("file") => value,
                _ => line,
            }
        })
        .find(|line| crate::net::host(line).is_some() && line.len() < 1000)
        .map(str::to_owned)
}

/// Los textos que las emisoras mezclan con el sonido cada `every` bytes.
struct Icy {
    every: usize,
    /// Sonido que falta hasta el siguiente texto.
    left: usize,
    /// Texto que falta por leer, y lo leído.
    text: Option<usize>,
    data: Vec<u8>,
    last: String,
}

impl Icy {
    fn new(every: usize) -> Option<Self> {
        (256..=1 << 20).contains(&every).then_some(Self {
            every,
            left: every,
            text: None,
            data: Vec::new(),
            last: String::new(),
        })
    }

    /// Deja solo el sonido al principio de `chunk` y dice cuánto es.
    fn strip(&mut self, chunk: &mut [u8], now: &Now) -> usize {
        let (mut kept, mut i) = (0, 0);
        while i < chunk.len() {
            if let Some(want) = self.text {
                let n = want.min(chunk.len() - i);
                self.data.extend_from_slice(&chunk[i..i + n]);
                i += n;
                self.text = Some(want - n);
                if want == n {
                    self.text = None;
                    self.left = self.every;
                    if let Some(title) = title(&self.data)
                        && title != self.last
                    {
                        self.last.clone_from(&title);
                        now(title);
                    }
                    self.data.clear();
                }
            } else if self.left == 0 {
                // Un byte con el tamaño del texto, en bloques de 16.
                match usize::from(chunk[i]) * 16 {
                    0 => self.left = self.every,
                    size => self.text = Some(size),
                }
                i += 1;
            } else {
                let n = self.left.min(chunk.len() - i);
                chunk.copy_within(i..i + n, kept);
                (kept, i, self.left) = (kept + n, i + n, self.left - n);
            }
        }
        kept
    }
}

fn title(data: &[u8]) -> Option<String> {
    let text = match std::str::from_utf8(data) {
        Ok(text) => text.to_owned(),
        // Las emisoras viejas mandan Latin-1.
        Err(_) => data.iter().map(|b| char::from(*b)).collect(),
    };
    let rest = text.split_once("StreamTitle='")?.1;
    let end = rest.find("';").or_else(|| rest.rfind('\''))?;
    Some(lily_proto::plain(&rest[..end], 200))
}

impl Read for HttpSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut state = self.shared.lock();
        loop {
            if state.stop {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if state.jump.is_none() {
                let n = state.take(out);
                if n > 0 {
                    drop(state);
                    self.shared.wake.notify_all();
                    return Ok(n);
                }
                if state.eof {
                    return Ok(0);
                }
                if let Some(fault) = &state.failed {
                    return Err(io::Error::other(fault.message.clone()));
                }
            }
            let (next, timeout) = self
                .shared
                .wake
                .wait_timeout(state, PATIENCE)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
            if timeout.timed_out() && state.read >= state.end() && !state.eof {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
    }
}

impl Seek for HttpSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let mut state = self.shared.lock();
        let base = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => state.read.checked_add_signed(by),
            SeekFrom::End(by) => self.total.and_then(|t| t.checked_add_signed(by)),
        };
        let at = base.ok_or(io::ErrorKind::InvalidInput)?;
        if state.jump.is_none() && at >= state.start && at <= state.end() + AHEAD {
            state.read = at;
        } else if self.ranges {
            state.read = at;
            state.jump = Some(self.total.map_or(at, |t| at.min(t)));
        } else {
            return Err(io::ErrorKind::Unsupported.into());
        }
        drop(state);
        self.shared.wake.notify_all();
        Ok(at)
    }
}

impl MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        self.ranges
    }

    fn byte_len(&self) -> Option<u64> {
        self.total
    }
}

impl Drop for HttpSource {
    fn drop(&mut self) {
        self.stopper().stop();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Server {
        url: String,
        /// Peticiones recibidas.
        asked: Arc<AtomicUsize>,
    }

    /// Un servidor de un solo archivo. Con `cut`, corta cada respuesta tras
    /// esos bytes; con `ranges`, atiende `Range`.
    fn serve(data: Vec<u8>, mime: &'static str, ranges: bool, cut: usize) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cancion", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let (data, count) = (Arc::new(data), asked.clone());
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let (mut socket, data, count) = (socket.unwrap(), data.clone(), count.clone());
                std::thread::spawn(move || {
                    let mut from = None;
                    let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
                    while let Some(Ok(line)) = lines.next() {
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                            from = v.trim_end_matches('-').parse::<usize>().ok();
                        }
                        if line.is_empty() {
                            break;
                        }
                    }
                    count.fetch_add(1, Ordering::Relaxed);
                    let from = from.filter(|_| ranges);
                    let at = from.unwrap_or(0);
                    let mut head = match from {
                        Some(_) => format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {at}-{}/{}\r\n",
                            data.len() - 1,
                            data.len()
                        ),
                        None => "HTTP/1.1 200 OK\r\n".into(),
                    };
                    head += &format!(
                        "Content-Type: {mime}\r\nContent-Length: {}\r\n\r\n",
                        data.len() - at
                    );
                    let _ = socket.write_all(head.as_bytes());
                    let _ = socket.write_all(&data[at..data.len().min(at.saturating_add(cut))]);
                });
            }
        });
        Server { url, asked }
    }

    fn data(len: usize) -> Vec<u8> {
        let mut x = 7u32;
        (0..len)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect()
    }

    fn start(server: &Server) -> Result<Opened> {
        let remote = Remote {
            kind: Kind::Secure,
            url: server.url.clone(),
        };
        open(&Arc::new(Net::local()), remote, Box::new(|_| {}))
    }

    #[test]
    fn a_long_file_goes_through_a_small_ring() {
        let data = data(3 * RING + 12_345);
        let server = serve(data.clone(), "audio/mpeg; x=1", true, usize::MAX);
        let mut opened = start(&server).unwrap();
        assert_eq!((opened.mime.as_str(), opened.live), ("audio/mpeg", false));
        assert_eq!(opened.source.byte_len(), Some(data.len() as u64));
        let mut read = Vec::new();
        opened.source.read_to_end(&mut read).unwrap();
        assert!(read == data);
        assert_eq!(server.asked.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn jumps_ask_only_for_what_is_needed() {
        let data = data(4 * RING);
        let server = serve(data.clone(), "audio/flac", true, usize::MAX);
        let mut source = start(&server).unwrap().source;
        let mut buf = [0; 1000];
        for at in [
            0,
            3 * RING,
            10,
            4 * RING - 1000,
            2 * RING,
            2 * RING - 40_000,
            2 * RING + 5_000,
        ] {
            assert_eq!(source.seek(SeekFrom::Start(at as u64)).unwrap(), at as u64);
            source.read_exact(&mut buf).unwrap();
            assert!(buf == data[at..at + 1000], "{at}");
        }
        // Los tres de cerca no pidieron nada, salvo volver atrás del todo.
        assert!(server.asked.load(Ordering::Relaxed) <= 6);
        assert_eq!(source.seek(SeekFrom::End(0)).unwrap(), data.len() as u64);
        assert_eq!(source.read(&mut buf).unwrap(), 0);
        source.seek(SeekFrom::Start(5)).unwrap();
        source.read_exact(&mut buf).unwrap();
        assert!(buf == data[5..1005]);
    }

    #[test]
    fn a_dropped_connection_goes_on_where_it_was() {
        let data = data(900_000);
        let server = serve(data.clone(), "audio/mpeg", true, 400_000);
        let mut read = Vec::new();
        start(&server)
            .unwrap()
            .source
            .read_to_end(&mut read)
            .unwrap();
        assert!(read == data);
        assert_eq!(server.asked.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn a_web_page_is_not_a_song_and_a_stop_is_immediate() {
        let server = serve(b"<html>".to_vec(), "text/html", true, usize::MAX);
        assert_eq!(start(&server).err().unwrap().code, Code::Unsupported);
        // Un servidor que promete más de lo que manda.
        let server = serve(data(100_000), "audio/mpeg", false, 10);
        let mut source = start(&server).unwrap().source;
        assert!(!source.is_seekable());
        let stopper = source.stopper();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            stopper.stop();
        });
        let time = std::time::Instant::now();
        assert!(source.read_to_end(&mut Vec::new()).is_err());
        assert!(time.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn who_asks_for_a_moment_is_asked_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cancion", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let says = [
                "429 Too Many Requests\r\nRetry-After: 1",
                "200 OK\r\nContent-Type: audio/mpeg",
            ];
            for (socket, says) in listener.incoming().zip(says) {
                let mut socket = socket.unwrap();
                let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
                while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
                let end = "Content-Length: 0\r\nConnection: close";
                let _ = write!(socket, "HTTP/1.1 {says}\r\n{end}\r\n\r\n");
            }
        });
        let remote = Remote {
            kind: Kind::Secure,
            url,
        };
        let opened = open(&Arc::new(Net::local()), remote, Box::new(|_| {}));
        assert_eq!(opened.unwrap().mime, "audio/mpeg");
    }

    #[test]
    fn station_titles_leave_the_sound_intact() {
        let sound = data(5_000);
        let mut mixed = Vec::new();
        for (i, part) in sound.chunks(256).enumerate() {
            mixed.extend_from_slice(part);
            let text: &[u8] = match i {
                1 => b"StreamTitle='Ana - R\xedo';StreamUrl='';",
                4 => "StreamTitle='It's Eva – Ñu';".as_bytes(),
                _ => b"",
            };
            if part.len() == 256 {
                mixed.push(text.len().div_ceil(16) as u8);
                mixed.extend_from_slice(text);
                mixed.resize(
                    mixed.len() + text.len().next_multiple_of(16) - text.len(),
                    0,
                );
            }
        }
        for size in [1, 7, 256, 4_096] {
            let titles = Arc::new(Mutex::new(Vec::new()));
            let seen = titles.clone();
            let now: Now = Box::new(move |t| seen.lock().unwrap().push(t));
            let mut icy = Icy::new(256).unwrap();
            let mut out = Vec::new();
            for chunk in mixed.chunks(size) {
                let mut chunk = chunk.to_vec();
                let kept = icy.strip(&mut chunk, &now);
                out.extend_from_slice(&chunk[..kept]);
            }
            assert!(out == sound, "{size}");
            assert_eq!(*titles.lock().unwrap(), ["Ana - Río", "It's Eva – Ñu"]);
        }
        assert!(Icy::new(0).is_none() && Icy::new(1 << 30).is_none());
    }

    #[test]
    fn station_files_lead_to_the_stream() {
        assert_eq!(
            first_address("#EXTM3U\n#EXTINF:-1,Uno\nhttp://a.b:8000/x\n").as_deref(),
            Some("http://a.b:8000/x")
        );
        assert_eq!(
            first_address("[playlist]\nFile1=https://a.b/y\nTitle1=Uno").as_deref(),
            Some("https://a.b/y")
        );
        assert_eq!(
            first_address("#EXTM3U\n#EXT-X-VERSION:3\nhttps://a.b/1.ts"),
            None
        );
        assert_eq!(first_address("file:///c:/x\nC:\\x"), None);
        assert!(is_list("audio/x-scpls", "http://a/b"));
        assert!(is_list("", "http://a/b.m3u?x=1"));
        assert!(!is_list("audio/mpeg", "http://a/b.m3u"));
        assert!(!is_list("audio/aac", "http://a/b"));
    }
}
