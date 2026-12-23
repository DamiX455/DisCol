//! Lo que el motor escribe: una línea JSON por mensaje en stdout. La escribe
//! un hilo aparte: si la app deja de leer, ni el sonido ni el cierre esperan.

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lily_proto::{Answer, Code, Event, Fault, MAX_LINE, Message, Reply};

/// Con más que esto sin leer se tiran los avisos sueltos.
const MAX_EVENTS: usize = 1 << 20;
/// Con más que esto no se aceptan órdenes: las respuestas no se tiran nunca.
const MAX_PENDING: usize = 4 << 20;
/// La app descarta las líneas más largas que [`MAX_LINE`]. Se deja un poco de
/// sitio: una lista importada vuelve en la orden que la guarda.
const MAX_SENT: usize = MAX_LINE - 1024;

#[derive(Clone)]
pub struct Out(Arc<Inner>);

struct Inner {
    pending: Mutex<Pending>,
    wake: Condvar,
    /// Servidores ya avisados con [`Event::Contact`].
    hosts: Mutex<HashSet<String>>,
}

#[derive(Default)]
struct Pending {
    lines: VecDeque<(Kind, Vec<u8>)>,
    bytes: usize,
    /// Una línea va camino de la app.
    writing: bool,
    /// La app ya no escucha.
    closed: bool,
}

/// De qué va una línea sin leer.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Reply,
    /// Suceso suelto: solo se pierde si la app lleva mucho sin leer.
    Event,
    // De estos solo importa el último: uno nuevo quita al que nadie leyó.
    State,
    Beat,
    Bands,
    Ram,
    Queue,
    Progress(u64),
}

impl Out {
    pub fn new(mut sink: impl Write + Send + 'static) -> Self {
        let inner = Arc::new(Inner {
            pending: Mutex::default(),
            wake: Condvar::new(),
            hosts: Mutex::default(),
        });
        let task = inner.clone();
        let started = std::thread::Builder::new()
            .name("lily-voz".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let mut pending = task.lock();
                while !pending.closed {
                    let Some((_, line)) = pending.lines.pop_front() else {
                        pending = task
                            .wake
                            .wait(pending)
                            .unwrap_or_else(PoisonError::into_inner);
                        continue;
                    };
                    pending.bytes -= line.len();
                    pending.writing = true;
                    drop(pending);
                    let sent = sink.write_all(&line).and_then(|()| sink.flush());
                    pending = task.lock();
                    pending.writing = false;
                    if sent.is_err() {
                        // Su stdin también se cerró: el motor termina solo.
                        *pending = Pending {
                            closed: true,
                            ..Default::default()
                        };
                    }
                    task.wake.notify_all();
                }
            });
        if started.is_err() {
            inner.lock().closed = true;
        }
        Self(inner)
    }

    fn line(&self, kind: Kind, mut message: Message) {
        let mut step = 0;
        let mut line = loop {
            let Ok(line) = serde_json::to_vec(&message) else {
                return;
            };
            if line.len() <= MAX_SENT {
                break line;
            }
            if !lighten(&mut message, step) {
                // Un aviso se pierde; una orden siempre recibe respuesta.
                let Message::Reply(Reply { id, .. }) = message else {
                    return;
                };
                let fault = Fault::new(Code::Invalid, "Esa lista es demasiado grande.");
                message = Message::Reply(Reply::new(id, Err(fault)));
            }
            step += 1;
        };
        drop(message);
        line.push(b'\n');
        let mut pending = self.0.lock();
        if pending.closed {
            return;
        }
        match kind {
            Kind::Reply => {}
            Kind::Event if pending.bytes + line.len() > MAX_EVENTS => return,
            Kind::Event => {}
            _ => {
                if let Some(i) = pending.lines.iter().position(|(k, _)| *k == kind)
                    && let Some((_, old)) = pending.lines.remove(i)
                {
                    pending.bytes -= old.len();
                }
            }
        }
        pending.bytes += line.len();
        pending.lines.push_back((kind, line));
        drop(pending);
        self.0.wake.notify_all();
    }

    pub fn event(&self, event: Event) {
        let kind = match &event {
            Event::State { .. } => Kind::State,
            Event::Beat { .. } => Kind::Beat,
            Event::Bands { .. } => Kind::Bands,
            Event::Ram { .. } => Kind::Ram,
            Event::Queue(_) => Kind::Queue,
            Event::Progress { order, .. } => Kind::Progress(*order),
            _ => Kind::Event,
        };
        self.line(kind, Message::Event(event));
    }

    pub fn reply(&self, id: u64, result: Result<Answer, Fault>) {
        self.line(Kind::Reply, Message::Reply(Reply::new(id, result)));
    }

    pub fn contact(&self, host: &str) {
        let mut hosts = self.0.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        // Las emisoras pueden traer cualquier servidor: la lista no crece sin fin.
        if hosts.len() < 200 && !hosts.contains(host) {
            hosts.insert(host.to_owned());
            drop(hosts);
            self.event(Event::Contact {
                host: host.to_owned(),
            });
        }
    }

    /// Espera a que quepan más respuestas. `false` si la app no lee en `time`.
    pub fn room(&self, time: Duration) -> bool {
        self.wait(time, |p| p.closed || p.bytes < MAX_PENDING)
    }

    /// Al cerrar: lo que quede por leer, si la app lo lee en `time`.
    pub fn finish(&self, time: Duration) -> bool {
        self.wait(time, |p| p.closed || (p.lines.is_empty() && !p.writing))
    }

    fn wait(&self, time: Duration, done: impl Fn(&Pending) -> bool) -> bool {
        let pending = self.0.lock();
        let (pending, _) = self
            .0
            .wake
            .wait_timeout_while(pending, time, |p| !done(p))
            .unwrap_or_else(PoisonError::into_inner);
        done(&pending)
    }
}

/// Quita a las canciones de un mensaje lo que menos falta hace, un poco más en
/// cada paso. `false` si ya no queda nada que quitar. Al guardarlas o pedir su
/// carátula, el motor completa lo que falte con lo que ya sabe.
fn lighten(message: &mut Message, step: usize) -> bool {
    let (tracks, missing) = match message {
        Message::Reply(Reply {
            ok: Some(Answer::Import(import)),
            ..
        }) => (&mut import.found, Some(&mut import.missing)),
        Message::Reply(Reply {
            ok: Some(Answer::Queue(queue)),
            ..
        })
        | Message::Event(Event::Queue(queue)) => (&mut queue.tracks, None),
        Message::Reply(Reply {
            ok: Some(Answer::Tracks { tracks, .. }),
            ..
        })
        | Message::Event(Event::Results { tracks, .. }) => (tracks, None),
        _ => return false,
    };
    let empty = |text: &mut String| *text = String::new();
    match step {
        // Para pintarla se usa la orden `art`, que no mira esto.
        0 => tracks.iter_mut().for_each(|t| empty(&mut t.art)),
        1 => tracks.iter_mut().for_each(|t| {
            empty(&mut t.genre);
            empty(&mut t.album);
        }),
        2 => tracks.iter_mut().for_each(|t| empty(&mut t.link)),
        3 | 4 => {
            let most = if step == 3 { 80 } else { 40 };
            let names = tracks.iter_mut().map(|t| (&mut t.title, &mut t.artist));
            let lost = missing.into_iter().flatten();
            let names = names.chain(lost.map(|m| (&mut m.title, &mut m.artist)));
            for (title, artist) in names {
                for text in [title, artist] {
                    if let Some((at, _)) = text.char_indices().nth(most) {
                        text.truncate(at);
                    }
                }
            }
        }
        _ => return false,
    }
    true
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use lily_proto::{Import, Queue, Source, Track};

    use super::*;

    /// Una app que no lee hasta que se le da permiso.
    struct Stuck(mpsc::Receiver<()>, Arc<Mutex<Vec<String>>>);
    impl Write for Stuck {
        fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            let line = String::from_utf8(line.to_vec()).unwrap();
            self.1.lock().unwrap().push(line);
            Ok(self.1.lock().unwrap().last().unwrap().len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_app_that_does_not_read_blocks_nothing() {
        let (go, wait) = mpsc::channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = Out::new(Stuck(wait, seen.clone()));
        let time = Instant::now();
        let long = "x".repeat(1_000);
        for i in 0..20_000 {
            out.event(Event::Ram { private_kb: i });
            out.event(Event::Contact { host: long.clone() });
        }
        out.reply(7, Ok(Answer::Done));
        // Sin leer nada: ni se para ni guarda los 20 MB.
        assert!(!out.finish(Duration::from_millis(50)));
        assert!(time.elapsed() < Duration::from_secs(10));
        assert!(out.room(Duration::ZERO));
        assert!(out.0.lock().bytes <= MAX_EVENTS + 2_000);

        drop(go);
        assert!(out.finish(Duration::from_secs(10)));
        let seen = seen.lock().unwrap();
        // La respuesta llega, y del aviso repetido solo el último.
        assert!(seen.last().unwrap().contains("\"id\":7"));
        let ram: Vec<_> = seen.iter().filter(|l| l.contains("private_kb")).collect();
        assert!(
            ram.len() <= 2 && ram.last().unwrap().contains("19999"),
            "{ram:?}"
        );
    }

    #[test]
    fn answers_pile_up_only_so_far() {
        let (go, wait) = mpsc::channel();
        let out = Out::new(Stuck(wait, Arc::default()));
        for id in 0..6 {
            let path = "x".repeat(MAX_SENT - 100);
            out.reply(id, Ok(Answer::Art { path }));
        }
        assert!(!out.room(Duration::from_millis(20)));
        for _ in 0..3 {
            go.send(()).unwrap();
        }
        assert!(out.room(Duration::from_secs(5)));
    }

    #[test]
    fn a_reply_always_fits_in_a_line() {
        let (go, wait) = mpsc::channel();
        drop(go);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = Out::new(Stuck(wait, seen.clone()));
        let track = |i: usize, id: usize, title: usize| Track {
            source: Source::Archive,
            id: format!("x/{i}{}", "i".repeat(id)),
            title: format!("{i} {}", "ñ".repeat(title)),
            artist: "a".repeat(100),
            album: "b".repeat(100),
            dur_ms: 200_000,
            art: format!("https://x.org/{}", "c".repeat(150)),
            genre: "g".repeat(50),
            link: format!("https://x.org/{}", "l".repeat(100)),
        };
        let import = |id, title| {
            Answer::Import(Import {
                read: 2_000,
                found: (0..2_000).map(|i| track(i, id, title)).collect(),
                ..Default::default()
            })
        };
        // Cabe quitando poco; cabe recortando nombres; no hay manera.
        out.reply(1, Ok(import(10, 40)));
        out.reply(2, Ok(import(120, 280)));
        out.reply(3, Ok(import(500, 40)));
        let tracks = (0..1_000).map(|i| track(i, 400, 280)).collect();
        out.event(Event::Queue(Queue {
            tracks,
            index: Some(7),
            ..Default::default()
        }));
        out.reply(
            4,
            Ok(Answer::Art {
                path: "x".repeat(MAX_LINE),
            }),
        );
        assert!(out.finish(Duration::from_secs(10)));
        let seen = seen.lock().unwrap();
        assert!(seen.iter().all(|l| l.len() <= MAX_LINE));
        let replies: Vec<Reply> = seen
            .iter()
            .filter_map(|l| match serde_json::from_str(l).unwrap() {
                Message::Reply(reply) => Some(reply),
                Message::Event(Event::Queue(queue)) => {
                    assert_eq!((queue.tracks.len(), queue.index), (1_000, Some(7)));
                    None
                }
                Message::Event(_) => panic!(),
            })
            .collect();
        assert!(replies.iter().map(|r| r.id).eq(1..=4));
        for (reply, letters) in replies.iter().zip([40, 80]) {
            let Some(Answer::Import(import)) = &reply.ok else {
                panic!()
            };
            assert_eq!(import.found.len(), 2_000);
            assert!(import.found.iter().all(|t| t.clone().clean().is_some()));
            let title = import.found[0].title.chars().count();
            assert!((letters - 2..=letters + 2).contains(&title), "{title}");
        }
        for reply in &replies[2..] {
            assert_eq!(reply.error.as_ref().unwrap().code, Code::Invalid);
        }
    }
}
