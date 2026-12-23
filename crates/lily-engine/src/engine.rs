//! Reparte las órdenes: las del reproductor van a su hilo, las de la
//! biblioteca se contestan aquí mismo y las que salen a la red, cada una en
//! su hilo, para que una lenta no pare a las demás.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use lily_proto::{
    Answer, Cmd, Code, Event, Fault, MAX_PAGE, MAX_TRACKS, Order as Request, Source, Track, VERSION,
};

use crate::art::Art;
use crate::db::Db;
use crate::dsp::loudness_curve;
use crate::net::{Net, Result};
use crate::out::Out;
use crate::output::Mode;
use crate::player::{self, Handle, Order};
use crate::sources::Sources;
use crate::{import, lists, local, lyrics, mock, wasapi};

/// Órdenes con red a la vez; las demás esperan su turno.
const MAX_JOBS: u32 = 6;
/// Las que pueden esperar turno, y lo que ocupan entre todas.
const MAX_WAITING: usize = 64;
const MAX_WAITING_BYTES: usize = 4 << 20;
/// Lo que se le espera a una app que no lee antes de darla por perdida.
const PATIENCE: Duration = Duration::from_secs(10);
/// Canciones de la lista que quedan antes de la elegida si no caben todas.
const BEFORE: u32 = 100;

pub struct Options {
    pub data: Option<PathBuf>,
    pub mode: Mode,
    pub mock: bool,
    /// Diagnóstico: a dónde escribir lo que sonaría.
    pub record: Option<PathBuf>,
}

pub struct Engine {
    core: Arc<Core>,
    /// Órdenes que esperan un hilo libre, con lo que ocupan.
    jobs: mpsc::SyncSender<(Request, usize)>,
    waiting: Arc<AtomicUsize>,
}

struct Core {
    out: Out,
    sources: Arc<Sources>,
    player: Handle,
    art: Art,
    device: Mutex<Option<String>>,
    ram: Arc<AtomicBool>,
    ram_thread: AtomicBool,
    /// Las que cargan listas enteras van de una en una.
    heavy: Mutex<()>,
}

impl Engine {
    pub fn start(options: Options, out: Out) -> Option<Self> {
        let data = options.data.unwrap_or_else(std::env::temp_dir);
        let mut warning = None;
        let db = if options.mock {
            mock::library()
        } else {
            match Db::open(&data.join("biblioteca.db")) {
                Ok((db, broken)) => {
                    warning = broken.then(|| {
                        Fault::new(
                            Code::Disk,
                            "La biblioteca estaba dañada: se apartó y empieza una nueva.",
                        )
                    });
                    db
                }
                Err(fault) => {
                    // Sin biblioteca también se puede oír música.
                    warning = Some(fault);
                    Db::memory()
                }
            }
        };
        let net = Arc::new(Net::new(out.clone()));
        let sources = Arc::new(Sources::new(net, Arc::new(db), options.mock));
        let player =
            player::start(options.mode, options.record, out.clone(), sources.clone()).ok()?;
        let core = Arc::new(Core {
            out: out.clone(),
            sources,
            player,
            art: Art::new(data.join("caratulas")),
            device: Mutex::default(),
            ram: Arc::default(),
            ram_thread: AtomicBool::new(false),
            heavy: Mutex::default(),
        });
        out.event(Event::Ready { version: VERSION });
        if let Some(fault) = warning {
            out.event(Event::Error { fault, track: None });
        }
        let (jobs, queue) = mpsc::sync_channel::<(Request, usize)>(MAX_WAITING);
        let running = Arc::new(AtomicU32::new(0));
        let waiting = Arc::new(AtomicUsize::new(0));
        let (task, held) = (core.clone(), waiting.clone());
        // Un hilo que reparte y duerme; los de trabajo nacen y mueren con cada orden.
        std::thread::Builder::new()
            .name("lily-reparto".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                while let Ok((request, size)) = queue.recv() {
                    while running.load(Ordering::Acquire) >= MAX_JOBS
                        || !task.out.room(Duration::ZERO)
                    {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    held.fetch_sub(size, Ordering::AcqRel);
                    running.fetch_add(1, Ordering::AcqRel);
                    let (core, count, id) = (task.clone(), running.clone(), request.id);
                    let spawned = std::thread::Builder::new()
                        .name("lily-orden".into())
                        .stack_size(1 << 20)
                        .spawn(move || {
                            core.answer(request);
                            count.fetch_sub(1, Ordering::AcqRel);
                        });
                    if spawned.is_err() {
                        running.fetch_sub(1, Ordering::AcqRel);
                        task.out.reply(id, Err(busy()));
                    }
                }
            })
            .ok()?;
        Some(Self {
            core,
            jobs,
            waiting,
        })
    }

    /// Atiende una línea. `false` si pide cerrar o si la app ya no lee.
    pub fn line(&self, line: &[u8]) -> bool {
        if !self.core.out.room(PATIENCE) {
            return false;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            return true;
        }
        let request: Request = match serde_json::from_slice(line) {
            Ok(request) => request,
            Err(_) => {
                // Si al menos se lee el número, la app sabe cuál falló.
                #[derive(serde::Deserialize)]
                struct Id {
                    id: u64,
                }
                if let Ok(Id { id }) = serde_json::from_slice(line) {
                    let fault = Fault::new(Code::Invalid, "El motor no entiende esa orden.");
                    self.core.out.reply(id, Err(fault));
                }
                return true;
            }
        };
        if request.cmd == Cmd::Quit {
            self.core.out.reply(request.id, Ok(Answer::Done));
            return false;
        }
        if slow(&request.cmd) {
            let (id, size) = (request.id, line.len());
            let full = self.waiting.fetch_add(size, Ordering::AcqRel) + size > MAX_WAITING_BYTES;
            if full || self.jobs.try_send((request, size)).is_err() {
                self.waiting.fetch_sub(size, Ordering::AcqRel);
                self.core.out.reply(id, Err(busy()));
            }
        } else {
            self.core.answer(request);
        }
        true
    }

    pub fn quit(&self) {
        self.core.player.quit();
        self.core.out.finish(Duration::from_millis(500));
    }
}

fn busy() -> Fault {
    Fault::new(
        Code::RateLimited,
        "El motor está ocupado. Prueba en un momento.",
    )
}

/// Las que pueden tardar: red, muchos archivos o dispositivos.
fn slow(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Search { .. }
            | Cmd::SearchLyric { .. }
            | Cmd::Lyrics { .. }
            | Cmd::Art { .. }
            | Cmd::Import { .. }
            | Cmd::ImportFile { .. }
            | Cmd::Resolve { .. }
            | Cmd::ScanFolder { .. }
            | Cmd::ForgetFolder { .. }
            | Cmd::Export { .. }
            | Cmd::Stats { .. }
            | Cmd::Duplicates { .. }
            | Cmd::Devices
    )
}

impl Core {
    fn answer(self: &Arc<Self>, request: Request) {
        let id = request.id;
        let work = std::panic::AssertUnwindSafe(|| self.run(id, request.cmd));
        let result = std::panic::catch_unwind(work)
            .unwrap_or_else(|_| Err(Fault::new(Code::Internal, "Algo falló dentro del motor.")));
        self.out.reply(id, result);
    }

    fn run(self: &Arc<Self>, id: u64, cmd: Cmd) -> Result<Answer> {
        let (db, sources, player) = (&self.sources.db, &self.sources, &self.player);
        let done = |()| Answer::Done;
        let paged = |(tracks, total): (Vec<Track>, u32)| Answer::Tracks {
            tracks,
            total,
            errors: Vec::new(),
        };
        let progress = |done, total| {
            self.out.event(Event::Progress {
                order: id,
                done,
                total,
            })
        };
        match cmd {
            Cmd::Config {
                sources: list,
                jamendo_client_id,
                history,
            } => {
                if let Some(client) = jamendo_client_id {
                    sources.set_jamendo(&client)?;
                }
                if let Some(list) = list {
                    sources.enable(list);
                }
                match history {
                    Some(on) => player.ask(Order::History(on)),
                    None => Ok(Answer::Done),
                }
            }
            Cmd::Search {
                query,
                sources: list,
                limit,
                page,
            } => self.search(id, &query, list, limit, page.min(50)),
            Cmd::SearchLyric { .. } if sources.mock => Ok(Answer::LyricHits {
                hits: mock::lyric_hits(),
            }),
            Cmd::SearchLyric { text } => lyrics::search(&sources.net, db, &text),
            Cmd::Lyrics { track } => {
                let track = clean(track)?;
                if sources.mock && db.lyrics(&track).is_none() {
                    db.save_lyrics(&track, &mock::lyrics())?;
                }
                lyrics::get(&sources.net, db, &track)
            }
            Cmd::Art { track } => {
                let track = clean(track)?;
                if sources.mock {
                    return Err(Fault::new(Code::NotFound, "No tiene carátula.").of(track.source));
                }
                let path = self.art.get(sources, &track)?;
                Ok(Answer::Art {
                    path: path.to_string_lossy().into_owned(),
                })
            }
            Cmd::Import { url, save } => {
                let read = if sources.mock {
                    mock::list()
                } else {
                    import::read_link(&sources.net, &url)?
                };
                self.import(read, save, progress)
            }
            Cmd::ImportFile { path, save } => {
                let alone = self.alone();
                let read = lists::read_file(&path)?;
                drop(alone);
                self.import(read, save, progress)
            }
            Cmd::Resolve { track } => {
                let tracks = sources.resolve(&clean(track)?)?;
                let total = tracks.len() as u32;
                Ok(paged((tracks, total)))
            }

            Cmd::Play { track, at_ms } => player.ask(Order::Play(track, at_ms)),
            Cmd::Queue {
                tracks,
                index,
                play,
            } => player.ask(Order::SetQueue {
                tracks,
                index,
                play,
            }),
            Cmd::QueueAdd { tracks, next } => player.ask(Order::Add { tracks, next }),
            Cmd::QueueMove { from, to } => player.ask(Order::Move(from, to)),
            Cmd::QueueRemove { index } => player.ask(Order::Remove(index)),
            Cmd::QueueClear => player.ask(Order::Clear),
            Cmd::QueueGet => player.ask(Order::Get),
            Cmd::Pause => player.ask(Order::Pause),
            Cmd::Resume => player.ask(Order::Resume),
            Cmd::Seek { ms } => player.ask(Order::Seek(ms)),
            Cmd::Stop => player.ask(Order::Stop),
            Cmd::Next => player.ask(Order::Next),
            Cmd::Prev => player.ask(Order::Prev),
            Cmd::Repeat { mode } => player.ask(Order::Repeat(mode)),
            Cmd::Shuffle { on } => player.ask(Order::Shuffle(on)),
            Cmd::Volume { value } => player.ask(Order::Params(Box::new(move |p| {
                p.volume = loudness_curve(value)
            }))),
            Cmd::Eq { bands } => player.ask(Order::Params(Box::new(move |p| p.eq = bands))),
            Cmd::Effect {
                speed,
                reverb,
                bass,
            } => {
                let part = |v: f32| if v.is_finite() { v.clamp(0., 1.) } else { 0. };
                player.ask(Order::Params(Box::new(move |p| {
                    (p.reverb, p.bass) = (part(reverb), part(bass));
                })))?;
                player.ask(Order::Speed(speed))
            }
            Cmd::Crossfade { ms } => player.ask(Order::Crossfade(ms)),
            Cmd::Normalize { on } => player.ask(Order::Normalize(on)),
            Cmd::Output { device } => {
                let device = device.filter(|d| !d.is_empty() && d.len() < 300);
                self.device
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone_from(&device);
                player.ask(Order::Device(device))
            }
            Cmd::Devices => Ok(Answer::Devices {
                devices: if sources.mock {
                    vec!["Altavoces de prueba".into()]
                } else {
                    wasapi::names()
                },
                current: self
                    .device
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            }),
            Cmd::Subscribe { beat, bands, ram } => {
                self.watch_ram(ram);
                player.ask(Order::Subscribe { beat, bands })
            }

            Cmd::History { offset, limit } => db.history(offset, limit).map(paged),
            Cmd::ClearHistory => db.clear_history().map(done),
            Cmd::Favorites { offset, limit } => db.favorites(offset, limit).map(paged),
            Cmd::Favorite { track, on } => db.favorite(&track, on).map(done),
            Cmd::IsFavorite { tracks } => Ok(Answer::Flags {
                flags: db.is_favorite(&tracks[..tracks.len().min(MAX_TRACKS)]),
            }),
            Cmd::Local { offset, limit } => db.all_local(offset, limit).map(paged),

            Cmd::PlaylistList => Ok(Answer::Playlists {
                playlists: db.playlists()?,
            }),
            Cmd::PlaylistCreate { name, tracks } => {
                db.create_playlist(&name, &tracks).map(Answer::Playlist)
            }
            Cmd::PlaylistGet {
                playlist,
                offset,
                limit,
            } => db
                .playlist_tracks(playlist, offset, limit.min(MAX_PAGE))
                .map(paged),
            Cmd::PlaylistRename { playlist, name } => db.rename_playlist(playlist, &name).map(done),
            Cmd::PlaylistDelete { playlist } => db.delete_playlist(playlist).map(done),
            Cmd::PlaylistAdd { playlist, tracks } => {
                db.add_to_playlist(playlist, &tracks).map(Answer::Playlist)
            }
            Cmd::PlaylistRemove {
                playlist,
                positions,
            } => db
                .remove_from_playlist(playlist, &positions)
                .map(Answer::Playlist),
            Cmd::PlaylistMove { playlist, from, to } => db
                .move_in_playlist(playlist, from, to)
                .map(Answer::Playlist),
            Cmd::PlaylistPlay { playlist, index } => {
                let (_, total) = db.playlist_tracks(playlist, 0, 0)?;
                if total == 0 {
                    return Err(Fault::new(Code::NotFound, "Esa lista está vacía."));
                }
                if index >= total {
                    return Err(Fault::new(Code::Invalid, "La lista no llega hasta ahí."));
                }
                // De una lista más larga que la cola, el trozo de la elegida.
                let last = total.saturating_sub(MAX_TRACKS as u32);
                let from = index.saturating_sub(BEFORE).min(last);
                let (tracks, _) = db.playlist_tracks(playlist, from, MAX_TRACKS as u32)?;
                player.ask(Order::SetQueue {
                    tracks,
                    index: index - from,
                    play: true,
                })
            }
            Cmd::Duplicates { playlist } => {
                let _alone = self.alone();
                let mut same = lists::Duplicates::default();
                lists::pages(db, playlist, |page| {
                    page.iter().for_each(|t| same.push(t));
                    Ok(())
                })?;
                Ok(Answer::Duplicates {
                    groups: same.groups(),
                })
            }
            Cmd::Export {
                playlist,
                format,
                path,
            } => {
                let _alone = self.alone();
                lists::export(db, playlist, format, &path)
            }
            Cmd::Stats { year, month } => db.stats(year, month).map(Answer::Stats),
            Cmd::ScanFolder { path } => local::scan(db, &path, progress),
            Cmd::ForgetFolder { path } => db.forget_folder(&path).map(done),
            Cmd::Folders => Ok(Answer::Folders {
                folders: db.folders()?,
            }),
            Cmd::Quit => Ok(Answer::Done),
        }
    }

    fn alone(&self) -> MutexGuard<'_, ()> {
        self.heavy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Todas las fuentes a la vez, cada una con su hilo y su fallo.
    fn search(
        self: &Arc<Self>,
        id: u64,
        query: &str,
        list: Vec<Source>,
        limit: u32,
        page: u32,
    ) -> Result<Answer> {
        let active = self.sources.active();
        let mut list = if list.is_empty() { active } else { list };
        list.sort();
        list.dedup();
        if list.is_empty() {
            return Err(Fault::new(
                Code::Disabled,
                "No hay ninguna fuente activada.",
            ));
        }
        let results: Vec<(Source, Result<Vec<Track>>)> = std::thread::scope(|scope| {
            let threads: Vec<_> = list
                .iter()
                .map(|source| {
                    let run = move || {
                        let found = self.sources.search(*source, query, limit, page);
                        if let Ok(tracks) = &found
                            && !tracks.is_empty()
                        {
                            let tracks = tracks.clone();
                            self.out.event(Event::Results {
                                search: id,
                                source: *source,
                                tracks,
                            });
                        }
                        found
                    };
                    (
                        *source,
                        std::thread::Builder::new()
                            .stack_size(512 * 1024)
                            .spawn_scoped(scope, run),
                    )
                })
                .collect();
            threads
                .into_iter()
                .map(|(source, thread)| {
                    let failed = || Err(Fault::new(Code::Internal, "Esa fuente falló.").of(source));
                    (
                        source,
                        thread.map_or_else(|_| failed(), |t| t.join().unwrap_or_else(|_| failed())),
                    )
                })
                .collect()
        });
        let (mut tracks, mut errors) = (Vec::new(), Vec::new());
        for (_, result) in results {
            match result {
                Ok(found) => tracks.extend(found),
                Err(fault) => errors.push(fault),
            }
        }
        // Si fallaron todas, es un fallo; con una que conteste, no.
        if errors.len() == list.len() && errors.len() == 1 {
            return Err(errors.remove(0));
        }
        Ok(Answer::Tracks {
            total: tracks.len() as u32,
            tracks,
            errors,
        })
    }

    fn import(&self, read: lists::Read, save: bool, progress: impl Fn(u32, u32)) -> Result<Answer> {
        let mut import = import::matching(&self.sources, read, progress);
        if save && !import.found.is_empty() {
            let name = if import.name.is_empty() {
                "Lista importada"
            } else {
                &import.name
            };
            import.playlist = Some(self.sources.db.create_playlist(name, &import.found)?.id);
        }
        Ok(Answer::Import(import))
    }

    fn watch_ram(self: &Arc<Self>, on: bool) {
        self.ram.store(on, Ordering::Relaxed);
        if on && !self.ram_thread.swap(true, Ordering::AcqRel) {
            let core = self.clone();
            let _ = std::thread::Builder::new()
                .name("lily-ram".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    while core.ram.load(Ordering::Relaxed) {
                        core.out.event(Event::Ram {
                            private_kb: wasapi::memory().0,
                        });
                        std::thread::sleep(Duration::from_secs(10));
                    }
                    core.ram_thread.store(false, Ordering::Release);
                });
        }
    }
}

fn clean(track: Track) -> Result<Track> {
    track
        .clean()
        .ok_or_else(|| Fault::new(Code::Invalid, "Esa canción no es válida."))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::mpsc::Receiver;
    use std::time::Instant;

    use lily_proto::{MAX_LINE, Message, Queue, Repeat, Reply, Status};

    use super::*;

    struct Pipe(mpsc::Sender<Message>);
    impl Write for Pipe {
        fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
            // Cada escritura es una línea entera y termina en salto.
            assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1);
            assert!(line.len() <= MAX_LINE + 1);
            let _ = self.0.send(serde_json::from_slice(line).unwrap());
            Ok(line.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// El motor entero con datos de prueba, hablado como lo haría la app.
    struct Rig {
        engine: Engine,
        lines: Receiver<Message>,
        id: u64,
        events: Vec<Event>,
    }

    impl Rig {
        fn new() -> Self {
            let (tx, lines) = mpsc::channel();
            let options = Options {
                data: None,
                mode: Mode::Null,
                mock: true,
                record: None,
            };
            let engine = Engine::start(options, Out::new(Pipe(tx))).unwrap();
            let mut rig = Self {
                engine,
                lines,
                id: 0,
                events: Vec::new(),
            };
            rig.until(|e| matches!(e, Event::Ready { version: VERSION }));
            rig
        }

        fn reply(&mut self, line: &[u8]) -> Reply {
            assert!(self.engine.line(line));
            loop {
                match self
                    .lines
                    .recv_timeout(Duration::from_secs(20))
                    .expect("no contestó")
                {
                    Message::Reply(reply) => return reply,
                    Message::Event(event) => self.events.push(event),
                }
            }
        }

        fn ask(&mut self, cmd: Cmd) -> Result<Answer> {
            self.id += 1;
            let line = serde_json::to_vec(&Request { id: self.id, cmd }).unwrap();
            assert!(line.len() <= MAX_LINE);
            let reply = self.reply(&line);
            assert_eq!(reply.id, self.id);
            reply.into_result()
        }

        fn ok(&mut self, cmd: Cmd) -> Answer {
            self.ask(cmd).unwrap()
        }

        fn until(&mut self, wanted: impl Fn(&Event) -> bool) -> Event {
            if let Some(i) = self.events.iter().position(&wanted) {
                return self.events.drain(..=i).next_back().unwrap();
            }
            self.events.clear();
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let left = end.saturating_duration_since(Instant::now());
                match self.lines.recv_timeout(left).expect("el aviso no llegó") {
                    Message::Event(event) if wanted(&event) => return event,
                    _ => {}
                }
            }
        }

        /// Espera a que suene `title` y dice por dónde va.
        fn playing(&mut self, title: &str) -> u64 {
            let event = self.until(|e| {
                matches!(e, Event::State { track: Some(t), status: Status::Playing, .. } if t.title == title)
            });
            let Event::State { pos_ms, .. } = event else {
                unreachable!()
            };
            pos_ms
        }

        fn songs(&mut self) -> Vec<Track> {
            let query = Cmd::Search {
                query: "x".into(),
                sources: vec![Source::Audius],
                limit: 10,
                page: 0,
            };
            let Answer::Tracks { tracks, .. } = self.ok(query) else {
                panic!()
            };
            tracks
        }

        fn queue(&mut self) -> Queue {
            let Answer::Queue(queue) = self.ok(Cmd::QueueGet) else {
                panic!()
            };
            queue
        }
    }

    #[test]
    fn a_search_answers_source_by_source() {
        let mut rig = Rig::new();
        let search = |sources| Cmd::Search {
            query: "luz".into(),
            sources,
            limit: 3,
            page: 0,
        };
        let Answer::Tracks {
            tracks,
            total,
            errors,
        } = rig.ok(search(vec![]))
        else {
            panic!()
        };
        // Todas menos Jamendo, que no tiene clave.
        assert_eq!((tracks.len(), total, errors.len()), (10, 10, 0));
        let id = rig.id;
        let partial = rig
            .events
            .iter()
            .filter(|e| matches!(e, Event::Results { search, .. } if *search == id));
        assert_eq!(partial.count(), 4);
        assert!(tracks.iter().all(|t| t.clone().clean().as_ref() == Some(t)));

        let fault = rig.ask(search(vec![Source::Jamendo])).unwrap_err();
        assert_eq!(
            (fault.code, fault.source),
            (Code::Disabled, Some(Source::Jamendo))
        );
        rig.ok(Cmd::Config {
            sources: Some(vec![Source::Jamendo, Source::Radio]),
            jamendo_client_id: Some("abc123".into()),
            history: None,
        });
        let Answer::Tracks { tracks, .. } = rig.ok(search(vec![])) else {
            panic!()
        };
        assert_eq!(tracks.len(), 6);
        let bad = Cmd::Config {
            sources: None,
            jamendo_client_id: Some("a&b=c".into()),
            history: None,
        };
        assert_eq!(rig.ask(bad).unwrap_err().code, Code::Invalid);
    }

    #[test]
    fn a_queue_plays_from_start_to_end() {
        let mut rig = Rig::new();
        let songs = rig.songs()[..3].to_vec();
        rig.ok(Cmd::ClearHistory);
        rig.ok(Cmd::Queue {
            tracks: songs.clone(),
            index: 0,
            play: true,
        });
        rig.playing(&songs[0].title);
        // Cerca del final: la siguiente entra sola.
        rig.ok(Cmd::Seek {
            ms: songs[0].dur_ms - 800,
        });
        rig.until(|e| matches!(e, Event::Queue(q) if q.index == Some(1)));
        assert!(rig.playing(&songs[1].title) < 1_000);
        // En pausa no avanza, y vuelve por donde iba.
        rig.ok(Cmd::Seek { ms: 50_000 });
        rig.ok(Cmd::Pause);
        rig.until(|e| {
            matches!(
                e,
                Event::State {
                    status: Status::Paused,
                    pos_ms: 50_000..,
                    ..
                }
            )
        });
        // Un salto en pausa también se ve.
        rig.ok(Cmd::Seek { ms: 20_000 });
        rig.until(|e| {
            matches!(
                e,
                Event::State {
                    status: Status::Paused,
                    pos_ms: 20_000,
                    ..
                }
            )
        });
        rig.ok(Cmd::Seek { ms: 50_000 });
        rig.ok(Cmd::Resume);
        let pos = rig.playing(&songs[1].title);
        assert!((49_900..51_500).contains(&pos), "{pos}");
        // Atrás: primero al principio, y otra vez, a la anterior.
        rig.ok(Cmd::Prev);
        rig.until(|e| {
            matches!(
                e,
                Event::State {
                    pos_ms: ..2_000,
                    status: Status::Playing,
                    ..
                }
            )
        });
        assert_eq!(rig.queue().index, Some(1));
        rig.ok(Cmd::Prev);
        rig.playing(&songs[0].title);
        rig.ok(Cmd::Next);
        rig.ok(Cmd::Next);
        rig.playing(&songs[2].title);
        rig.ok(Cmd::Seek {
            ms: songs[2].dur_ms - 500,
        });
        rig.until(|e| {
            matches!(
                e,
                Event::State {
                    status: Status::Stopped,
                    ..
                }
            )
        });
        assert_eq!(rig.queue().tracks.len(), 3);
        // Nada sonó medio minuto: el historial sigue vacío.
        let Answer::Tracks { total, .. } = rig.ok(Cmd::History {
            offset: 0,
            limit: 10,
        }) else {
            panic!()
        };
        assert_eq!(total, 0);
    }

    #[test]
    fn the_queue_obeys() {
        let mut rig = Rig::new();
        let songs = rig.songs();
        rig.ok(Cmd::Queue {
            tracks: songs[..4].to_vec(),
            index: 1,
            play: false,
        });
        assert_eq!(rig.queue().index, Some(1));
        rig.ok(Cmd::QueueAdd {
            tracks: vec![songs[5].clone()],
            next: true,
        });
        rig.ok(Cmd::QueueAdd {
            tracks: vec![songs[6].clone()],
            next: false,
        });
        let ids = |q: &Queue| q.tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        let want = |list: &[usize]| {
            list.iter()
                .map(|i| songs[*i].id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&rig.queue()), want(&[0, 1, 5, 2, 3, 6]));
        rig.ok(Cmd::QueueMove { from: 5, to: 0 });
        assert_eq!(rig.queue().index, Some(2));
        rig.ok(Cmd::QueueRemove { index: 0 });
        rig.ok(Cmd::QueueRemove { index: 1 });
        // Se quitó la actual: apunta a la que iba detrás.
        let queue = rig.queue();
        assert_eq!((ids(&queue), queue.index), (want(&[0, 5, 2, 3]), Some(1)));
        assert_eq!(
            rig.ask(Cmd::QueueMove { from: 9, to: 0 }).unwrap_err().code,
            Code::Invalid
        );

        // Al azar pasan todas una vez, y repitiendo vuelve a empezar.
        rig.ok(Cmd::Shuffle { on: true });
        rig.ok(Cmd::Repeat { mode: Repeat::All });
        let mut seen: Vec<u32> = (0..4)
            .map(|_| {
                rig.ok(Cmd::Next);
                rig.queue().index.unwrap()
            })
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, [0, 1, 2, 3]);
        assert!(rig.queue().shuffle);
        rig.ok(Cmd::QueueClear);
        assert_eq!(rig.queue().index, None);
        rig.ok(Cmd::Next);
        rig.ok(Cmd::Resume);
        rig.until(|e| {
            matches!(
                e,
                Event::State {
                    track: None,
                    status: Status::Stopped,
                    ..
                }
            )
        });
        let many = vec![songs[0].clone(); MAX_TRACKS + 1];
        assert!(
            rig.ask(Cmd::Queue {
                tracks: many,
                index: 0,
                play: false
            })
            .is_err()
        );
    }

    #[test]
    fn a_crossfade_starts_the_next_one_early() {
        let mut rig = Rig::new();
        let songs = rig.songs()[..2].to_vec();
        rig.ok(Cmd::Crossfade { ms: 3_000 });
        rig.ok(Cmd::Queue {
            tracks: songs.clone(),
            index: 0,
            play: true,
        });
        rig.playing(&songs[0].title);
        rig.ok(Cmd::Seek {
            ms: songs[0].dur_ms - 4_000,
        });
        let time = Instant::now();
        rig.playing(&songs[1].title);
        assert!(
            time.elapsed() < Duration::from_millis(2_500),
            "{:?}",
            time.elapsed()
        );
    }

    #[test]
    fn beats_come_only_when_asked() {
        let mut rig = Rig::new();
        let songs = rig.songs();
        rig.ok(Cmd::Play {
            track: songs[0].clone(),
            at_ms: 0,
        });
        rig.playing(&songs[0].title);
        assert!(
            !rig.events
                .iter()
                .any(|e| matches!(e, Event::Beat { .. } | Event::Bands { .. }))
        );
        rig.ok(Cmd::Subscribe {
            beat: true,
            bands: false,
            ram: true,
        });
        rig.until(|e| matches!(e, Event::Ram { private_kb: 1.. }));
        let time = Instant::now();
        let mut count = 0;
        // Los golpes de prueba van a 120 por minuto.
        loop {
            let Event::Beat { bpm, phase, energy } = rig.until(|e| matches!(e, Event::Beat { .. }))
            else {
                unreachable!()
            };
            count += 1;
            assert!((0. ..=1.).contains(&phase) && (0. ..=1.).contains(&energy));
            if bpm > 0. {
                assert!((bpm - 120.).abs() < 3. || (bpm - 60.).abs() < 2., "{bpm}");
                break;
            }
        }
        assert!(count as f32 <= time.elapsed().as_secs_f32() * 10. + 2.);
        rig.ok(Cmd::Subscribe {
            beat: false,
            bands: false,
            ram: false,
        });
        rig.events.clear();
        rig.until(|e| matches!(e, Event::State { .. }));
        rig.events.clear();
        std::thread::sleep(Duration::from_millis(400));
        rig.ok(Cmd::QueueGet);
        assert!(!rig.events.iter().any(|e| matches!(e, Event::Beat { .. })));
    }

    #[test]
    fn importing_saves_what_it_finds() {
        let mut rig = Rig::new();
        let link = Cmd::Import {
            url: "https://www.deezer.com/playlist/1".into(),
            save: true,
        };
        let Answer::Import(import) = rig.ok(link) else {
            panic!()
        };
        assert_eq!(
            (import.total, import.read, import.missing.len()),
            (15, 11, 1)
        );
        assert_eq!(import.missing[0].title, "Esta no está");
        assert!(
            rig.events
                .iter()
                .any(|e| matches!(e, Event::Progress { total: 11, .. }))
        );
        let list = import.playlist.unwrap();
        rig.ok(Cmd::PlaylistPlay {
            playlist: list,
            index: 2,
        });
        let queue = rig.queue();
        assert_eq!((queue.tracks.len(), queue.index), (10, Some(2)));
        let Answer::Playlists { playlists } = rig.ok(Cmd::PlaylistList) else {
            panic!()
        };
        let mine = playlists
            .iter()
            .find(|p| p.name == "Con repetidas")
            .unwrap()
            .id;
        let Answer::Duplicates { groups } = rig.ok(Cmd::Duplicates { playlist: mine }) else {
            panic!()
        };
        assert_eq!(groups, [vec![0, 3], vec![1, 5]]);
    }

    #[test]
    fn a_big_list_with_long_data_is_imported_and_saved_whole() {
        let mut rig = Rig::new();
        let song = rig.songs()[0].clone();
        // 2.000 canciones de unos 700 bytes: no caben enteras en una línea.
        let tracks: Vec<Track> = (0..2_000)
            .map(|i| Track {
                id: format!("L{i}"),
                title: format!("Canción {i} con un título de los largos"),
                album: "Un álbum ".repeat(12),
                art: format!("https://x.org/{i}/{}", "c".repeat(200)),
                link: format!("https://x.org/{i}/{}", "l".repeat(100)),
                ..song.clone()
            })
            .collect();
        let list = serde_json::json!({"name": "Enorme", "tracks": tracks}).to_string();
        assert!(list.len() > MAX_LINE);
        let name = format!("lily-enorme-{}.json", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, list).unwrap();
        let order = Cmd::ImportFile {
            path: path.to_string_lossy().into_owned(),
            save: false,
        };
        let answer = rig.ask(order);
        std::fs::remove_file(&path).unwrap();
        let Answer::Import(import) = answer.unwrap() else {
            panic!()
        };
        assert_eq!((import.found.len(), import.missing.len()), (2_000, 0));
        assert!(
            import
                .found
                .iter()
                .zip(&tracks)
                .all(|(a, b)| { (&a.id, &a.title, &a.artist) == (&b.id, &b.title, &b.artist) })
        );
        // Y la app puede devolverla entera para guardarla.
        let saved = rig.ok(Cmd::PlaylistCreate {
            name: import.name,
            tracks: import.found,
        });
        let Answer::Playlist(saved) = saved else {
            panic!()
        };
        assert_eq!(saved.count, 2_000);
    }

    #[test]
    fn a_list_longer_than_the_queue_starts_anywhere() {
        let mut rig = Rig::new();
        let song = rig.songs()[0].clone();
        let tracks: Vec<Track> = (0..2_300)
            .map(|i| Track {
                id: format!("L{i}"),
                ..song.clone()
            })
            .collect();
        let db = rig.engine.core.sources.db.clone();
        let list = db.create_playlist("Larga", &tracks[..1_000]).unwrap().id;
        db.add_to_playlist(list, &tracks[1_000..2_000]).unwrap();
        db.add_to_playlist(list, &tracks[2_000..]).unwrap();
        for index in [0, 50, 1_000, 1_500, 2_299] {
            rig.ok(Cmd::PlaylistPlay {
                playlist: list,
                index,
            });
            let queue = rig.queue();
            assert_eq!(queue.tracks.len(), MAX_TRACKS);
            let now = &queue.tracks[queue.index.unwrap() as usize];
            assert_eq!(now.id, format!("L{index}"));
        }
        let past = Cmd::PlaylistPlay {
            playlist: list,
            index: 2_300,
        };
        assert_eq!(rig.ask(past).unwrap_err().code, Code::Invalid);
    }

    #[test]
    fn too_many_slow_orders_are_refused() {
        let mut rig = Rig::new();
        // Seis ocupadas en esto: las demás esperan su turno.
        let core = rig.engine.core.clone();
        let hold = core.alone();
        let line = |id: u64| {
            let cmd = Cmd::Duplicates { playlist: 1 };
            serde_json::to_vec(&Request { id, cmd }).unwrap()
        };
        let all = 100..300;
        for id in all.clone() {
            assert!(rig.engine.line(&line(id)));
        }
        // Lo demás sigue contestando mientras tanto.
        rig.id = 1_000;
        let mut early = Vec::new();
        rig.engine.line(
            &serde_json::to_vec(&Request {
                id: 999,
                cmd: Cmd::QueueGet,
            })
            .unwrap(),
        );
        loop {
            match rig.lines.recv_timeout(Duration::from_secs(5)).unwrap() {
                Message::Reply(reply) if reply.id == 999 => break,
                Message::Reply(reply) => early.push(reply),
                Message::Event(_) => {}
            }
        }
        assert!(
            early
                .iter()
                .all(|r| r.error.as_ref().unwrap().code == Code::RateLimited)
        );
        assert!((100..=200).contains(&early.len()), "{}", early.len());
        drop(hold);
        // Ninguna se queda sin contestar.
        let mut left = 200 - early.len();
        while left > 0 {
            if let Message::Reply(_) = rig.lines.recv_timeout(Duration::from_secs(5)).unwrap() {
                left -= 1;
            }
        }
        // Y con pocas, pero enormes, también hay tope.
        let hold = core.alone();
        let text = "x".repeat(MAX_LINE - 200);
        for id in 0..12 {
            let cmd = Cmd::SearchLyric { text: text.clone() };
            let (engine, id) = (&rig.engine, 2_000 + id);
            // Las que ya se atienden no cuentan: se llena el turno primero.
            engine.line(&line(3_000 + id));
            engine.line(&serde_json::to_vec(&Request { id, cmd }).unwrap());
        }
        assert!(rig.engine.waiting.load(Ordering::Acquire) <= MAX_WAITING_BYTES);
        drop(hold);
    }

    #[test]
    fn without_speakers_the_song_waits() {
        let mut rig = Rig::new();
        let song = rig.songs()[0].clone();
        rig.ok(Cmd::Play {
            track: song.clone(),
            at_ms: 10_000,
        });
        assert!(rig.playing(&song.title) >= 10_000);
        // Se desenchufan: avisa, y la posición se queda quieta.
        let output = |name: &str| Cmd::Output {
            device: (!name.is_empty()).then(|| name.into()),
        };
        rig.ok(output("roto"));
        let warned =
            |e: &Event| matches!(e, Event::Error { fault, .. } if fault.code == Code::Audio);
        let waiting = |e: &Event| {
            matches!(
                e,
                Event::State {
                    status: Status::Loading,
                    playing: false,
                    ..
                }
            )
        };
        // Los dos avisos, en el orden que sea.
        let (mut told, mut stopped) = (false, None);
        while !told || stopped.is_none() {
            match rig.until(|e| warned(e) || waiting(e)) {
                Event::State { pos_ms, .. } => stopped = Some(pos_ms),
                _ => told = true,
            }
        }
        let before = stopped.unwrap();
        std::thread::sleep(Duration::from_millis(400));
        rig.events.clear();
        rig.ok(output(""));
        let now = rig.playing(&song.title);
        assert!(now.abs_diff(before) < 150, "{before} {now}");
    }

    #[test]
    fn recording_never_opens_a_speaker_and_ends_whole() {
        let name = format!("lily-motor-{}.wav", std::process::id());
        let path = std::env::temp_dir().join(name);
        let (tx, lines) = mpsc::channel();
        let options = Options {
            data: None,
            mode: Mode::Null,
            mock: true,
            record: Some(path.clone()),
        };
        let mut rig = Rig {
            engine: Engine::start(options, Out::new(Pipe(tx))).unwrap(),
            lines,
            id: 0,
            events: Vec::new(),
        };
        let song = rig.songs()[0].clone();
        rig.ok(Cmd::Play {
            track: song.clone(),
            at_ms: 0,
        });
        rig.playing(&song.title);
        std::thread::sleep(Duration::from_millis(1_200));
        let time = Instant::now();
        rig.engine.quit();
        assert!(time.elapsed() < Duration::from_millis(250));
        let data = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let size = u32::from_le_bytes(data[40..44].try_into().unwrap());
        assert_eq!(size as usize, data.len() - 44);
        assert!((1.0..3.).contains(&(size as f32 / 384_000.)), "{size}");
        assert!(data[44..].iter().any(|b| *b != 0));
    }

    #[test]
    fn next_and_back_tell_the_queue() {
        let mut rig = Rig::new();
        let mut songs = rig.songs()[..3].to_vec();
        let length = 60_000;
        songs.iter_mut().for_each(|s| s.dur_ms = length);
        rig.ok(Cmd::Queue {
            tracks: songs,
            index: 0,
            play: true,
        });
        rig.until(|e| matches!(e, Event::Queue(q) if q.index == Some(0)));
        rig.ok(Cmd::Next);
        rig.until(|e| matches!(e, Event::Queue(q) if q.index == Some(1)));
        rig.ok(Cmd::Prev);
        rig.until(|e| matches!(e, Event::Queue(q) if q.index == Some(0)));
        // Y al pasar sola, con y sin fundido.
        for (ms, index) in [(0, 1), (1_000, 2)] {
            rig.ok(Cmd::Crossfade { ms });
            rig.ok(Cmd::Seek { ms: length - 1_500 });
            rig.until(|e| matches!(e, Event::Queue(q) if q.index == Some(index)));
        }
    }

    #[test]
    fn nonsense_is_answered_and_nothing_breaks() {
        let mut rig = Rig::new();
        let reply = rig.reply(br#"{"id":77,"cmd":"fly"}"#);
        assert_eq!((reply.id, reply.error.unwrap().code), (77, Code::Invalid));
        let reply =
            rig.reply(br#"{"id":78,"cmd":"play","track":{"source":"audius","id":"../../x"}}"#);
        assert_eq!(reply.error.unwrap().code, Code::Invalid);
        let reply = rig.reply(br#"{"id":79,"cmd":"volume","value":1e30}"#);
        assert!(reply.ok.is_some());
        assert!(rig.engine.line(b"{}\r\n") && rig.engine.line(b"\n") && rig.engine.line(b"\xff\0"));
        assert!(!rig.engine.line(br#"{"id":80,"cmd":"quit"}"#));
        rig.engine.quit();
    }
}
