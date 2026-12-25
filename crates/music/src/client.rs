//! El proceso `lily-engine.exe`: se abre, se le habla y se cierra.
//!
//! Dos hilos pequeños por proceso: uno escribe las órdenes y otro lee los
//! avisos, así la ventana nunca espera a un motor atascado. El proceso vive
//! en un Job que Windows cierra si DisCol muere, y además se cierra solo
//! cuando se corta su entrada.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc::{Receiver, SyncSender, sync_channel},
};
use std::time::{Duration, Instant};

use lily_proto::{Cmd, MAX_LINE, Message, Order};

/// Lo que llega del motor.
#[derive(Debug)]
pub enum Incoming {
    Message(Box<Message>),
    /// Se cerró: por orden de la app o porque se cayó.
    Closed,
}

/// Órdenes sin recoger que caben. Con el motor atascado no se guardan más:
/// ni en número ni, si llevan colas largas, en bytes.
const ROOM: usize = 256;
const ROOM_BYTES: usize = 4 * 1024 * 1024;

/// Por qué no salió una orden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsent {
    /// No cabe en una línea del protocolo.
    TooLong,
    /// El motor ya no está, o hace rato que no recoge nada.
    Stuck,
}

/// Un motor en marcha. Al soltarlo se corta su entrada y se le da un momento
/// para guardar; si no se va, lo cierra el Job.
pub struct Client {
    orders: Option<SyncSender<String>>,
    /// Bytes de las órdenes que aún no se han escrito.
    queued: Arc<AtomicUsize>,
    child: Option<Child>,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl Client {
    /// Abre el motor. `on` se llama desde el hilo que lee; el último aviso
    /// es siempre [`Incoming::Closed`].
    pub fn start(
        exe: &Path,
        args: &[&str],
        on: impl FnMut(Incoming) + Send + 'static,
    ) -> io::Result<Self> {
        let mut command = Command::new(exe);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        #[cfg(windows)]
        let job = {
            use std::os::windows::io::AsRawHandle;
            match job::contain(child.as_raw_handle()) {
                Ok(job) => Some(job),
                Err(e) => {
                    // Sin Job no hay garantía de que se cierre con la app.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
            }
        };
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            let _ = child.kill();
            return Err(io::Error::other("tuberías"));
        };
        let (orders, inbox) = sync_channel(ROOM);
        let queued = Arc::new(AtomicUsize::new(0));
        let left = queued.clone();
        let small = || std::thread::Builder::new().stack_size(256 * 1024);
        small()
            .name("lily-escribe".into())
            .spawn(move || write(stdin, &inbox, &left))?;
        small()
            .name("lily-lee".into())
            .spawn(move || read(stdout, on))?;
        Ok(Self {
            orders: Some(orders),
            queued,
            child: Some(child),
            #[cfg(windows)]
            job,
        })
    }

    /// Un motor sin proceso, para probar a quien lo usa: lo que se le pide
    /// sale por el otro lado.
    #[doc(hidden)]
    pub fn loose() -> (Self, Receiver<String>) {
        let (orders, inbox) = sync_channel(ROOM);
        let client = Self {
            orders: Some(orders),
            queued: Arc::default(),
            child: None,
            #[cfg(windows)]
            job: None,
        };
        (client, inbox)
    }

    /// Pone la orden en la cola de salida, sin esperar nunca.
    pub fn send(&self, id: u64, cmd: Cmd) -> Result<(), Unsent> {
        let line = serde_json::to_string(&Order { id, cmd }).map_err(|_| Unsent::TooLong)?;
        let len = line.len();
        if len > MAX_LINE {
            return Err(Unsent::TooLong);
        }
        let orders = self.orders.as_ref().ok_or(Unsent::Stuck)?;
        let before = self.queued.fetch_add(len, Ordering::Relaxed);
        if before + len > ROOM_BYTES || orders.try_send(line).is_err() {
            self.queued.fetch_sub(len, Ordering::Relaxed);
            return Err(Unsent::Stuck);
        }
        Ok(())
    }

    pub fn pid(&self) -> u32 {
        self.child.as_ref().map_or(0, Child::id)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Sin quien envíe, el hilo que escribe termina y suelta la entrada:
        // para el motor es la señal de cerrar.
        self.orders.take();
        let Some(mut child) = self.child.take() else {
            return;
        };
        #[cfg(windows)]
        let job = self.job.take();
        let wait = move || {
            let until = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < until {
                if !matches!(child.try_wait(), Ok(None)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            #[cfg(windows)]
            drop(job);
            let _ = child.kill();
            let _ = child.wait();
        };
        // Si no hay hilo, el cierre del Job acaba con él igualmente.
        let _ = std::thread::Builder::new()
            .name("lily-cierra".into())
            .stack_size(64 * 1024)
            .spawn(wait);
    }
}

fn write(mut to: impl Write, inbox: &Receiver<String>, queued: &AtomicUsize) {
    while let Ok(mut line) = inbox.recv() {
        let len = line.len();
        line.push('\n');
        if to
            .write_all(line.as_bytes())
            .and_then(|()| to.flush())
            .is_err()
        {
            return;
        }
        queued.fetch_sub(len, Ordering::Relaxed);
    }
}

fn read(from: ChildStdout, mut on: impl FnMut(Incoming)) {
    lines(BufReader::with_capacity(8 * 1024, from), |line| {
        // Una línea que no se entiende se ignora: puede ser de otra versión.
        if let Ok(message) = serde_json::from_slice::<Message>(line) {
            on(Incoming::Message(Box::new(message)));
        }
    });
    on(Incoming::Closed);
}

/// Separa las líneas sin dejar que una sin fin llene la memoria: la que pasa
/// de [`MAX_LINE`] se salta entera.
fn lines(mut from: impl BufRead, mut on: impl FnMut(&[u8])) {
    let mut line = Vec::new();
    let mut skipping = false;
    loop {
        line.clear();
        match from
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let ended = line.last() == Some(&b'\n');
        if ended {
            line.pop();
        }
        if !skipping && ended {
            on(&line);
        }
        skipping = !ended;
        // Una biblioteca grande no se queda reservada.
        if line.capacity() > 64 * 1024 {
            line = Vec::new();
        }
    }
}

#[cfg(windows)]
mod job {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    /// Mete el proceso en un Job propio que lo cierra al soltarse.
    pub fn contain(process: RawHandle) -> io::Result<OwnedHandle> {
        // SAFETY: Job privado, sin nombre y sin herencia del handle.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: el handle recién creado se entrega una sola vez.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: Job vivo y estructura del tipo y tamaño que pide la clase.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        // SAFETY: los dos handles siguen abiertos.
        if set == 0 || unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

/// Cuánto se espera la respuesta de una orden.
pub fn patience(cmd: &Cmd) -> Duration {
    Duration::from_secs(match cmd {
        // Van contando por dónde van: el plazo empieza otra vez en cada aviso.
        Cmd::Import { .. } | Cmd::ImportFile { .. } | Cmd::ScanFolder { .. } => 300,
        // Salen a la red o al disco, y esperan turno detrás de otras.
        Cmd::Search { .. }
        | Cmd::SearchLyric { .. }
        | Cmd::Lyrics { .. }
        | Cmd::Art { .. }
        | Cmd::Resolve { .. }
        | Cmd::ForgetFolder { .. }
        | Cmd::Export { .. }
        | Cmd::Stats { .. }
        | Cmd::Duplicates { .. }
        | Cmd::CatalogSearch(_)
        | Cmd::CatalogSong { .. }
        | Cmd::CatalogArtist { .. }
        | Cmd::CatalogAlbum { .. }
        | Cmd::CatalogFresh { .. }
        | Cmd::CatalogOpenLink { .. }
        | Cmd::CatalogArt { .. }
        | Cmd::CatalogList { .. }
        | Cmd::Wave { .. }
        | Cmd::LyricsGet { .. }
        | Cmd::LyricsSet { .. }
        | Cmd::Devices => 120,
        _ => 30,
    })
}

struct Asked<T> {
    sent: Instant,
    until: Instant,
    patience: Duration,
    then: T,
}

/// Las órdenes que esperan respuesta. Una respuesta puede perderse (una línea
/// demasiado larga se salta entera), así que ninguna espera para siempre.
pub struct Pending<T> {
    list: BTreeMap<u64, Asked<T>>,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self {
            list: BTreeMap::new(),
        }
    }
}

impl<T> Pending<T> {
    pub const MAX: usize = 256;

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.list.len() >= Self::MAX
    }

    pub fn add(&mut self, id: u64, patience: Duration, now: Instant, then: T) {
        let asked = Asked {
            sent: now,
            until: now + patience,
            patience,
            then,
        };
        self.list.insert(id, asked);
    }

    /// Llegó la respuesta.
    pub fn take(&mut self, id: u64) -> Option<T> {
        self.list.remove(&id).map(|asked| asked.then)
    }

    /// El motor cuenta que sigue con ella.
    pub fn renew(&mut self, id: u64, now: Instant) {
        if let Some(asked) = self.list.get_mut(&id) {
            asked.until = now + asked.patience;
        }
    }

    /// Saca las que ya no se esperan, con el momento en que se pidieron.
    pub fn late(&mut self, now: Instant) -> Vec<(Instant, T)> {
        let late: Vec<u64> = self
            .list
            .iter()
            .filter_map(|(id, asked)| (asked.until <= now).then_some(*id))
            .collect();
        late.iter()
            .filter_map(|id| self.list.remove(id))
            .map(|asked| (asked.sent, asked.then))
            .collect()
    }

    /// Las saca todas, en el orden en que se pidieron.
    pub fn drain(&mut self) -> Vec<T> {
        std::mem::take(&mut self.list)
            .into_values()
            .map(|asked| asked.then)
            .collect()
    }
}

/// Cuántas veces se vuelve a abrir un motor que se cae, para no hacerlo sin
/// fin: tres por minuto, cada vez esperando algo más.
#[derive(Debug, Default)]
pub struct Restarts {
    falls: VecDeque<Instant>,
}

impl Restarts {
    pub const WINDOW: Duration = Duration::from_secs(60);
    const WAITS: [Duration; 3] = [
        Duration::from_millis(300),
        Duration::from_secs(2),
        Duration::from_secs(6),
    ];

    /// Se acaba de caer: cuánto esperar antes de abrirlo, o `None` si ya no
    /// merece la pena insistir.
    pub fn fell(&mut self, now: Instant) -> Option<Duration> {
        while self
            .falls
            .front()
            .is_some_and(|t| now.duration_since(*t) > Self::WINDOW)
        {
            self.falls.pop_front();
        }
        let wait = Self::WAITS.get(self.falls.len()).copied()?;
        self.falls.push_back(now);
        Some(wait)
    }

    /// Caídas dentro del último minuto. A la segunda se salta la canción que
    /// sonaba, por si es la que lo tumba.
    pub fn recent(&self) -> usize {
        self.falls.len()
    }

    /// El usuario lo pide a mano: se empieza de cero.
    pub fn forget(&mut self) {
        self.falls.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lily_proto::{Answer, Event, Reply};

    #[test]
    fn restarts_stop_after_three_in_a_minute() {
        let mut r = Restarts::default();
        let t = Instant::now();
        assert!(r.fell(t).is_some());
        assert!(r.fell(t + Duration::from_secs(1)).is_some());
        assert_eq!(r.recent(), 2);
        assert!(r.fell(t + Duration::from_secs(5)).is_some());
        assert_eq!(r.fell(t + Duration::from_secs(9)), None);
        // Pasado el minuto vuelve a tener su oportunidad.
        assert!(r.fell(t + Duration::from_secs(90)).is_some());
        r.forget();
        assert_eq!(r.recent(), 0);
    }

    #[test]
    fn endless_lines_are_skipped() {
        let mut text = vec![b'x'; MAX_LINE + 10];
        text.extend(b"\nhola\n\nfin sin salto");
        let mut seen = Vec::new();
        lines(&text[..], |l| {
            seen.push(String::from_utf8_lossy(l).into_owned())
        });
        assert_eq!(seen, ["hola", ""]);
    }

    #[test]
    fn a_stuck_engine_does_not_pile_up_orders() {
        let (client, inbox) = Client::loose();
        let sent = (0..10_000)
            .take_while(|id| client.send(*id, Cmd::Pause).is_ok())
            .count();
        assert_eq!(sent, ROOM);
        assert_eq!(client.send(1, Cmd::Pause), Err(Unsent::Stuck));
        // En cuanto recoge una, vuelve a haber sitio.
        inbox.recv().unwrap();
        assert_eq!(client.send(1, Cmd::Pause), Ok(()));
        drop(inbox);
        assert_eq!(client.send(1, Cmd::Pause), Err(Unsent::Stuck));
    }

    #[test]
    fn long_orders_are_counted_in_bytes() {
        let (client, _inbox) = Client::loose();
        let long = |len: usize| Cmd::SearchLyric {
            text: "a".repeat(len),
        };
        assert_eq!(client.send(1, long(MAX_LINE)), Err(Unsent::TooLong));
        let sent = (0..100)
            .take_while(|id| client.send(*id, long(900_000)).is_ok())
            .count();
        assert_eq!(sent, ROOM_BYTES / 900_000);
        // Una corta todavía cabe.
        assert_eq!(client.send(1, Cmd::Pause), Ok(()));
    }

    #[test]
    fn what_was_written_leaves_room() {
        let (orders, inbox) = sync_channel(ROOM);
        let queued = AtomicUsize::new(6);
        orders.send("hola".to_owned()).unwrap();
        orders.send("ya".to_owned()).unwrap();
        drop(orders);
        let mut out = Vec::new();
        write(&mut out, &inbox, &queued);
        assert_eq!(
            (out.as_slice(), queued.into_inner()),
            (&b"hola\nya\n"[..], 0)
        );
    }

    #[test]
    fn no_answer_is_awaited_forever() {
        let t = Instant::now();
        let after = |secs| t + Duration::from_secs(secs);
        let mut p = Pending::default();
        p.add(1, patience(&Cmd::Pause), t, "pausa");
        let import = Cmd::Import {
            url: String::new(),
            save: false,
        };
        p.add(2, patience(&import), t, "lista");
        p.add(3, patience(&Cmd::Pause), t, "contestada");
        assert_eq!(p.take(3), Some("contestada"));
        assert_eq!(p.take(3), None);
        assert!(p.late(after(29)).is_empty());
        assert_eq!(p.late(after(31)), [(t, "pausa")]);
        // Mientras avance, la importación sigue viva.
        p.renew(2, after(290));
        assert!(p.late(after(580)).is_empty());
        assert_eq!(p.late(after(591)), [(t, "lista")]);
        assert!(p.is_empty());
        for id in 0..Pending::<&str>::MAX as u64 {
            assert!(!p.is_full());
            p.add(id, Duration::ZERO, t, "x");
        }
        assert!(p.is_full());
        assert_eq!(p.drain().len(), Pending::<&str>::MAX);
    }

    #[test]
    fn messages_are_told_apart() {
        let reply: Message = serde_json::from_str(r#"{"id":3,"ok":{"type":"done"}}"#).unwrap();
        assert_eq!(reply, Message::Reply(Reply::new(3, Ok(Answer::Done))));
        let event: Message = serde_json::from_str(r#"{"event":"ready","version":1}"#).unwrap();
        assert_eq!(event, Message::Event(Event::Ready { version: 1 }));
    }

    /// El hilo que lee tiene poca pila, y una página de artista es grande.
    #[test]
    fn the_biggest_answer_fits_in_the_reader() {
        use lily_proto::{AlbumCard, Artist, Service, Site, Song};
        let long = "ñ".repeat(200);
        let song = Song {
            title: long.clone(),
            artist: long.clone(),
            sites: Service::ALL
                .map(|service| Site::Outside {
                    service,
                    url: format!("https://example.org/{long}"),
                    exact: true,
                })
                .to_vec(),
            ..Song::default()
        };
        let album = AlbumCard {
            title: long.clone(),
            sites: song.sites.clone(),
            ..AlbumCard::default()
        };
        let page = Artist {
            top: vec![song; 80],
            albums: vec![album; 200],
            ..Artist::default()
        };
        let sent = Message::Reply(Reply::new(3, Ok(Answer::Artist(page))));
        let line = serde_json::to_vec(&sent).unwrap();
        assert!(line.len() < MAX_LINE, "{}", line.len());
        let thread = std::thread::Builder::new().stack_size(256 * 1024);
        let read = thread
            .spawn(move || serde_json::from_slice::<Message>(&line).unwrap() == sent)
            .unwrap();
        assert!(read.join().unwrap());
    }

    /// Un programa cualquiera que lee su entrada sirve para probar el trato:
    /// `findstr` devuelve cada línea tal cual.
    #[cfg(windows)]
    #[test]
    fn a_child_is_opened_read_and_closed() {
        let (tx, rx) = std::sync::mpsc::channel();
        let client = Client::start(Path::new("findstr.exe"), &["/n", "."], move |m| {
            let _ = tx.send(matches!(m, Incoming::Closed));
        })
        .unwrap();
        assert!(client.pid() > 0);
        assert_eq!(client.send(1, Cmd::Pause), Ok(()));
        drop(client);
        // Al cortar la entrada termina, y lo último siempre es el cierre.
        let mut last = false;
        while let Ok(closed) = rx.recv_timeout(Duration::from_secs(5)) {
            last = closed;
        }
        assert!(last);
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_engine_is_an_error() {
        assert!(Client::start(Path::new("C:/no/existe/lily-engine.exe"), &[], |_| {}).is_err());
    }
}
