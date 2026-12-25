//! El reproductor: la cola, qué suena, qué viene después y los avisos de
//! estado. Un solo hilo decide; parado, no se despierta.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use lily_proto::{Answer, Code, Event, Fault, MAX_TRACKS, Queue, Repeat, Source, Status, Track};

use crate::beat::{self, Tap};
use crate::db::{self, Db};
use crate::deck::{Deck, Look};
use crate::dsp::Params;
use crate::net::Result;
use crate::out::Out;
use crate::output::{Ctl, Latency, Mode, Note, Output};
use crate::sources::Sources;

/// Antes de acabar una canción se abre la siguiente: Internet Archive puede
/// tardar 10 s en contestar.
const PREPARE_MS: u64 = 20_000;
/// Fundido al cambiar a mano o saltar de canción.
const CUT_MS: u32 = 30;
/// Canciones seguidas que pueden fallar antes de parar.
const MAX_FAILURES: u32 = 5;
/// Lo que se espera a que el reproductor coja una orden.
const PATIENCE: Duration = Duration::from_secs(5);

pub enum Msg {
    Order(Order, Sender<Result<Answer>>, Claim),
    Note(Note),
    Quit(Sender<()>),
}

/// De quién es una orden enviada: o la hace el reproductor o la retira quien
/// la pidió, nunca las dos cosas.
#[derive(Clone, Default)]
pub struct Claim(Arc<AtomicU8>);

impl Claim {
    const TAKEN: u8 = 1;
    const DROPPED: u8 = 2;

    /// `true` solo para el primero que la reclama.
    fn is(&self, state: u8) -> bool {
        self.0
            .compare_exchange(0, state, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Lo que se le puede pedir al reproductor.
pub enum Order {
    Play(Track, u64),
    SetQueue {
        tracks: Vec<Track>,
        index: u32,
        play: bool,
    },
    Add {
        tracks: Vec<Track>,
        next: bool,
    },
    Move(u32, u32),
    Remove(u32),
    Clear,
    Get,
    Pause,
    Resume,
    Seek(u64),
    Stop,
    Next,
    Prev,
    Repeat(Repeat),
    Shuffle(bool),
    Params(Box<dyn FnOnce(&mut Params) + Send>),
    Speed(f32),
    Crossfade(u32),
    Normalize(bool),
    Device(Option<String>),
    Subscribe {
        beat: bool,
        bands: bool,
    },
    History(bool),
}

struct Entry {
    key: u32,
    track: Track,
}

struct Playing {
    deck: Deck,
    key: u32,
    track: Track,
    since: i64,
}

impl Playing {
    /// Un fragmento suena suelto, sin entrar en la cola: al acabar se para, y
    /// la cola queda donde estaba.
    fn piece(&self) -> bool {
        self.track.source == Source::Preview
    }
}

/// Lo último que se contó con [`Event::State`]: si cambia, se vuelve a contar.
#[derive(PartialEq)]
struct Told {
    track: Option<(Source, String)>,
    status: Status,
    now: String,
    dur_ms: u64,
    /// Dónde está parada, si no suena: un salto en pausa también se cuenta.
    still_ms: Option<u64>,
}

pub struct Player {
    rx: Receiver<Msg>,
    out: Out,
    db: Arc<Db>,
    sources: Arc<Sources>,
    net: Arc<crate::net::Net>,
    output: Output,
    latency: Latency,
    entries: Vec<Entry>,
    keys: u32,
    decks: u64,
    current: Option<Playing>,
    next: Option<Playing>,
    /// Entregadas a la salida y retiradas después, con la canción a la que
    /// seguían: hasta que ella conteste, alguna pudo entrar justo antes.
    revoked: Vec<(u64, Playing)>,
    /// Entrada de la cola que toca, suene o no.
    at: Option<u32>,
    /// La siguiente ya está entregada a la salida.
    chained: bool,
    paused: bool,
    repeat: Repeat,
    /// Orden al azar, por clave; `None` en orden normal.
    order: Option<Vec<u32>>,
    params: Params,
    speed: f32,
    crossfade: u32,
    normalize: bool,
    tap: Option<Arc<Tap>>,
    asked: (bool, bool),
    history: bool,
    failures: u32,
    seed: u64,
    told: Option<Told>,
    told_at: Instant,
}

/// Para enviar órdenes desde cualquier hilo.
#[derive(Clone)]
pub struct Handle(Sender<Msg>);

impl Handle {
    pub fn ask(&self, order: Order) -> Result<Answer> {
        self.ask_for(order, PATIENCE)
    }

    fn ask_for(&self, order: Order, time: Duration) -> Result<Answer> {
        let (tx, rx) = mpsc::channel();
        let gone = || Fault::new(Code::Internal, "El reproductor se cerró.");
        let claim = Claim::default();
        self.0
            .send(Msg::Order(order, tx, claim.clone()))
            .map_err(|_| gone())?;
        match rx.recv_timeout(time) {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Timeout) if claim.is(Claim::DROPPED) => Err(Fault::new(
                Code::Timeout,
                "El reproductor no contesta: la orden no se hizo.",
            )),
            // Ya la está haciendo: falta poco.
            Err(RecvTimeoutError::Timeout) => rx.recv().map_err(|_| gone())?,
            Err(RecvTimeoutError::Disconnected) => Err(gone()),
        }
    }

    /// Guarda lo que sonaba y para. Espera poco: se está cerrando.
    pub fn quit(&self) {
        let (tx, rx) = mpsc::channel();
        if self.0.send(Msg::Quit(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_millis(800));
        }
    }
}

pub fn start(
    mode: Mode,
    record: Option<PathBuf>,
    out: Out,
    sources: Arc<Sources>,
) -> std::io::Result<Handle> {
    let (tx, rx) = mpsc::channel();
    let notes = tx.clone();
    let output = Output::start(mode, record.as_deref(), move |note| {
        let _ = notes.send(Msg::Note(note));
    })?;
    let player = Player::new(rx, out, sources, output);
    std::thread::Builder::new()
        .name("lily-cola".into())
        .stack_size(512 * 1024)
        .spawn(move || player.run())?;
    Ok(Handle(tx))
}

impl Player {
    fn new(rx: Receiver<Msg>, out: Out, sources: Arc<Sources>, output: Output) -> Self {
        Self {
            rx,
            out,
            db: sources.db.clone(),
            net: sources.net.clone(),
            sources,
            latency: output.latency.clone(),
            output,
            entries: Vec::new(),
            keys: 0,
            decks: 0,
            current: None,
            next: None,
            revoked: Vec::new(),
            at: None,
            chained: false,
            paused: false,
            repeat: Repeat::Off,
            order: None,
            params: Params::default(),
            speed: 1.,
            crossfade: 0,
            normalize: true,
            tap: None,
            asked: (false, false),
            history: true,
            failures: 0,
            seed: std::time::SystemTime::UNIX_EPOCH
                .elapsed()
                .map_or(1, |d| d.as_nanos() as u64)
                | 1,
            told: None,
            told_at: Instant::now(),
        }
    }

    fn run(mut self) {
        loop {
            // En pausa se duerme, salvo que un salto esté a medias.
            let busy = self
                .current
                .as_ref()
                .map(|c| c.deck.look())
                .is_some_and(|l| !self.paused || (l.seeking && l.failed.is_none()));
            let message = if busy {
                self.rx.recv_timeout(Duration::from_millis(100))
            } else {
                self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            let before = self.at;
            let mut listed = false;
            match message {
                // Quien la pidió se cansó de esperar y ya dijo que no se hizo.
                Ok(Msg::Order(_, _, claim)) if !claim.is(Claim::TAKEN) => {}
                Ok(Msg::Order(order, reply, _)) => {
                    let queue = matches!(
                        order,
                        Order::SetQueue { .. }
                            | Order::Add { .. }
                            | Order::Move(..)
                            | Order::Remove(_)
                            | Order::Clear
                            | Order::Repeat(_)
                            | Order::Shuffle(_)
                            | Order::Play(..)
                    );
                    let answer = self.order(order);
                    listed = queue && answer.is_ok();
                    let _ = reply.send(answer);
                }
                Ok(Msg::Note(note)) => self.note(note),
                Ok(Msg::Quit(done)) => {
                    self.leave();
                    self.output.quit();
                    let _ = done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.watch();
            if listed || self.at != before {
                self.out.event(Event::Queue(self.queue()));
            }
            self.tell();
        }
    }

    fn order(&mut self, order: Order) -> Result<Answer> {
        match order {
            Order::Play(track, at_ms) => {
                let track = track.clean().ok_or_else(bad)?;
                self.failures = 0;
                if track.source == Source::Preview {
                    self.drop_next();
                    let piece = self.load(0, track, at_ms);
                    self.begin(piece, CUT_MS);
                    return Ok(Answer::Done);
                }
                let key = match self.entries.iter().find(|e| e.track.same(&track)) {
                    Some(entry) => entry.key,
                    None => {
                        self.room(1)?;
                        self.insert(vec![track], true)
                    }
                };
                self.play(key, at_ms, CUT_MS);
            }
            Order::SetQueue {
                tracks,
                index,
                play,
            } => {
                let index = index as usize;
                if tracks.len() > MAX_TRACKS || (index >= tracks.len() && !tracks.is_empty()) {
                    return Err(bad());
                }
                let clean: Vec<Option<Track>> = tracks.into_iter().map(queued).collect();
                // El índice puede correrse si alguna no era válida.
                let index = clean.iter().take(index).flatten().count();
                self.entries.clear();
                self.order = self.order.is_some().then(Vec::new);
                self.insert(clean.into_iter().flatten().collect(), false);
                let Some(entry) = self.entries.get(index) else {
                    self.at = None;
                    self.stop();
                    return Ok(Answer::Done);
                };
                let (key, track) = (entry.key, entry.track.clone());
                if self.order.is_some() {
                    self.shuffle(Some(key));
                }
                self.failures = 0;
                match &mut self.current {
                    // La misma que ya sonaba: sigue sin cortarse.
                    Some(playing) if playing.track.same(&track) => {
                        playing.key = key;
                        self.at = Some(key);
                        self.drop_next();
                        if play {
                            self.resume();
                        }
                    }
                    _ if play => self.play(key, 0, CUT_MS),
                    _ => {
                        self.stop();
                        self.at = Some(key);
                    }
                }
            }
            Order::Add { tracks, next } => {
                self.room(tracks.len())?;
                let tracks: Vec<Track> = tracks.into_iter().filter_map(queued).collect();
                if !tracks.is_empty() {
                    let first = self.insert(tracks, next);
                    self.at.get_or_insert(first);
                    self.drop_next();
                }
            }
            Order::Move(from, to) => {
                let (from, to) = (from as usize, to as usize);
                if from >= self.entries.len() || to >= self.entries.len() {
                    return Err(bad());
                }
                let entry = self.entries.remove(from);
                self.entries.insert(to, entry);
                self.drop_next();
            }
            Order::Remove(index) => {
                let index = index as usize;
                if index >= self.entries.len() {
                    return Err(bad());
                }
                let key = self.entries[index].key;
                let after = self.follow(key, false).filter(|k| *k != key);
                self.entries.remove(index);
                if let Some(order) = &mut self.order {
                    order.retain(|k| *k != key);
                }
                self.drop_next();
                if self.at == Some(key) {
                    let playing = self.current.is_some() && !self.paused;
                    self.at = after.or_else(|| self.entries.first().map(|e| e.key));
                    match after {
                        _ if self.current.as_ref().is_some_and(Playing::piece) => {}
                        Some(next) if playing => self.play(next, 0, CUT_MS),
                        _ => self.stop(),
                    }
                }
            }
            Order::Clear => {
                self.stop();
                self.entries.clear();
                self.at = None;
                if let Some(order) = &mut self.order {
                    order.clear();
                }
            }
            Order::Get => return Ok(Answer::Queue(self.queue())),
            Order::Pause => self.pause(),
            Order::Resume => {
                self.failures = 0;
                self.resume();
            }
            Order::Seek(ms) => {
                if let Some(playing) = &self.current {
                    playing.deck.seek(ms);
                    // Lejos ya del final: la siguiente se abrirá a su hora.
                    self.drop_next();
                    self.told = None;
                }
            }
            Order::Stop => self.stop(),
            Order::Next => {
                self.failures = 0;
                if let Some(key) = self.at.and_then(|at| self.follow(at, false)) {
                    self.play(key, 0, CUT_MS);
                }
            }
            Order::Prev => {
                self.failures = 0;
                let early = self
                    .current
                    .as_ref()
                    .is_none_or(|p| p.deck.look().pos_ms < 3_000);
                let before = match (&self.current, self.at) {
                    // De un fragmento se vuelve a lo que sonaba.
                    (Some(playing), at) if playing.piece() => at,
                    (_, at) => at.and_then(|at| self.before(at)),
                };
                match before {
                    Some(key) if early => self.play(key, 0, CUT_MS),
                    _ => match (&self.current, self.at) {
                        (Some(playing), _) => {
                            playing.deck.seek(0);
                            self.drop_next();
                        }
                        (None, Some(key)) => self.play(key, 0, CUT_MS),
                        _ => {}
                    },
                }
            }
            Order::Repeat(mode) => {
                self.repeat = mode;
                self.drop_next();
            }
            Order::Shuffle(on) => {
                if on != self.order.is_some() {
                    self.order = on.then(Vec::new);
                    if on {
                        self.shuffle(self.at);
                    }
                    self.drop_next();
                }
            }
            Order::Params(edit) => {
                edit(&mut self.params);
                self.output.send(Ctl::Params(self.params));
            }
            Order::Speed(speed) => {
                self.speed = if speed.is_finite() {
                    speed.clamp(0.5, 2.)
                } else {
                    1.
                };
                self.output.send(Ctl::Speed(self.speed));
                self.told = None;
            }
            Order::Crossfade(ms) => {
                self.crossfade = ms.min(12_000);
                self.drop_next();
            }
            Order::Normalize(on) => {
                self.normalize = on;
                self.output.send(Ctl::Normalize(on));
            }
            Order::Device(name) => self.output.send(Ctl::Device(name)),
            Order::Subscribe { beat, bands } => {
                if self.asked != (beat, bands) {
                    self.asked = (beat, bands);
                    if let Some(tap) = self.tap.take() {
                        tap.close();
                    }
                    if beat || bands {
                        self.tap = Some(beat::listen(
                            self.out.clone(),
                            self.latency.clone(),
                            beat,
                            bands,
                        ));
                    }
                    self.output.send(Ctl::Tap(self.tap.clone()));
                }
            }
            Order::History(on) => self.history = on,
        }
        Ok(Answer::Done)
    }

    // ---- Cola

    fn room(&self, more: usize) -> Result<()> {
        if self.entries.len() + more > MAX_TRACKS {
            return Err(Fault::new(Code::Invalid, "La cola está llena."));
        }
        Ok(())
    }

    /// Mete canciones al final o tras la actual y da la clave de la primera.
    fn insert(&mut self, tracks: Vec<Track>, next: bool) -> u32 {
        let first = self.keys + 1;
        let fresh: Vec<Entry> = tracks
            .into_iter()
            .map(|track| {
                self.keys += 1;
                Entry {
                    key: self.keys,
                    track,
                }
            })
            .collect();
        let keys: Vec<u32> = fresh.iter().map(|e| e.key).collect();
        let place = self.at.filter(|_| next).and_then(|at| self.place(at));
        let at = place.map_or(self.entries.len(), |i| i + 1);
        self.entries.splice(at..at, fresh);
        if let Some(mut order) = self.order.take() {
            let now = self
                .at
                .and_then(|at| order.iter().position(|k| *k == at))
                .map_or(0, |i| i + 1);
            for (i, key) in keys.into_iter().enumerate() {
                // Al azar solo entre las que faltan por sonar.
                let left = order.len().saturating_sub(now);
                let slot = if next {
                    now + i
                } else {
                    now + self.random(left + 1)
                };
                order.insert(slot.min(order.len()), key);
            }
            self.order = Some(order);
        }
        first
    }

    fn place(&self, key: u32) -> Option<usize> {
        self.entries.iter().position(|e| e.key == key)
    }

    fn random(&mut self, below: usize) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed % below.max(1) as u64) as usize
    }

    /// Baraja la cola, con `first` delante.
    fn shuffle(&mut self, first: Option<u32>) {
        let mut keys: Vec<u32> = self.entries.iter().map(|e| e.key).collect();
        for i in (1..keys.len()).rev() {
            let j = self.random(i + 1);
            keys.swap(i, j);
        }
        if let Some(i) = first.and_then(|f| keys.iter().position(|k| *k == f)) {
            keys.swap(0, i);
        }
        self.order = Some(keys);
    }

    /// Las claves en el orden en que suenan.
    fn turns(&self) -> Vec<u32> {
        self.order
            .clone()
            .unwrap_or_else(|| self.entries.iter().map(|e| e.key).collect())
    }

    /// La que va detrás de `key`. `alone` es al terminar sola: ahí cuenta
    /// repetir una.
    fn follow(&self, key: u32, alone: bool) -> Option<u32> {
        if alone && self.repeat == Repeat::One {
            return Some(key);
        }
        let turns = self.turns();
        let i = turns.iter().position(|k| *k == key)?;
        let around = turns.first().filter(|_| self.repeat == Repeat::All);
        turns.get(i + 1).or(around).copied()
    }

    fn before(&self, key: u32) -> Option<u32> {
        let turns = self.turns();
        match turns.iter().position(|k| *k == key)? {
            0 => turns.last().filter(|_| self.repeat == Repeat::All).copied(),
            i => Some(turns[i - 1]),
        }
    }

    fn queue(&self) -> Queue {
        Queue {
            tracks: self.entries.iter().map(|e| e.track.clone()).collect(),
            index: self.at.and_then(|at| self.place(at)).map(|i| i as u32),
            repeat: self.repeat,
            shuffle: self.order.is_some(),
        }
    }

    // ---- Sonar

    fn open(&mut self, key: u32, at_ms: u64) -> Option<Playing> {
        let track = self.entries.get(self.place(key)?)?.track.clone();
        Some(self.load(key, track, at_ms))
    }

    fn load(&mut self, key: u32, track: Track, at_ms: u64) -> Playing {
        self.decks += 1;
        let (sources, wanted) = (self.sources.clone(), track.clone());
        let deck = Deck::open(self.decks, self.net.clone(), at_ms, move || {
            sources.input(&wanted)
        });
        // El volumen de otra vez vale desde la primera nota.
        if let Some(lufs) = self.db.lufs(&track) {
            deck.set_lufs(lufs);
        }
        Playing {
            deck,
            key,
            track,
            since: db::unix(),
        }
    }

    fn play(&mut self, key: u32, at_ms: u64, fade_ms: u32) {
        // Ya abierta por adelantado. Si la tiene la salida, ella la reconoce.
        let ready = self.next.take_if(|n| n.key == key && at_ms == 0);
        if ready.is_some() {
            self.chained = false;
        }
        self.drop_next();
        let Some(playing) = ready.or_else(|| self.open(key, at_ms)) else {
            return;
        };
        self.begin(playing, fade_ms);
        self.at = Some(key);
    }

    fn begin(&mut self, playing: Playing, fade_ms: u32) {
        self.leave();
        self.output.send(Ctl::Start {
            deck: playing.deck.clone(),
            fade_ms,
        });
        self.current = Some(playing);
        self.paused = false;
        self.told = None;
    }

    /// Anota lo escuchado y suelta la canción actual. La salida la apaga con
    /// su fundido y la cierra.
    fn leave(&mut self) {
        // De un fragmento no queda nada.
        let Some(old) = self.current.take().filter(|p| !p.piece()) else {
            return;
        };
        if let Some(wave) = old.deck.wave() {
            self.db.save_wave(&old.track, &wave);
        }
        let (heard, look) = (old.deck.heard_ms(), old.deck.look());
        let half = if look.dur_ms > 0 {
            look.dur_ms / 2
        } else {
            60_000
        };
        if self.history && heard >= half.clamp(1_000, 30_000) {
            let mut track = old.track.clone();
            if track.dur_ms == 0 && !look.live {
                track.dur_ms = look.dur_ms;
            }
            if let Err(fault) = self.db.add_play(&track, old.since, heard) {
                self.out.event(Event::Error { fault, track: None });
            }
        }
        if let Some(lufs) = old.deck.lufs().filter(|_| heard > 60_000 && !look.live) {
            self.db.save_lufs(&old.track, lufs);
        }
    }

    fn drop_next(&mut self) {
        let chained = std::mem::take(&mut self.chained);
        let Some(next) = self.next.take() else { return };
        match &self.current {
            // Puede estar sonando ya: la salida dirá qué fue de ella.
            Some(current) if chained => {
                self.revoked.push((current.deck.id, next));
                self.output.send(Ctl::Chain(None));
            }
            _ => next.deck.close(),
        }
    }

    /// Entró una canción que se acababa de retirar: la cola cambió justo en el
    /// cambio de canción. Si aún es la que toca, se queda.
    fn entered(&mut self, before: u64, mut playing: Playing) {
        let old = self.current.as_ref().filter(|c| c.deck.id == before);
        let Some(old) = old.map(|c| c.key) else {
            // Ya se había pedido otra cosa: la salida la está apagando.
            return;
        };
        self.leave();
        let paused = self.paused;
        match self.follow(old, true) {
            Some(key) => {
                let entry = self.place(key).map(|i| &self.entries[i].track);
                if entry.is_some_and(|t| t.same(&playing.track)) {
                    playing.key = key;
                    self.current = Some(playing);
                    self.started();
                } else {
                    self.play(key, 0, CUT_MS);
                    if paused {
                        self.pause();
                    }
                }
            }
            None => self.stop(),
        }
    }

    fn stop(&mut self) {
        self.drop_next();
        self.output.send(Ctl::Clear);
        self.leave();
        self.paused = false;
        self.told = None;
    }

    fn pause(&mut self) {
        let Some(playing) = &self.current else { return };
        if self.paused {
            return;
        }
        // Una emisora en pausa no guarda nada: al volver, suena lo de ahora.
        if playing.deck.look().live || playing.track.source == Source::Radio {
            self.stop();
            self.paused = true;
        } else {
            self.paused = true;
            self.output.send(Ctl::Pause);
        }
        self.told = None;
    }

    fn resume(&mut self) {
        let paused = std::mem::take(&mut self.paused);
        match (&self.current, self.at) {
            (Some(_), _) if paused => {
                self.output.send(Ctl::Resume);
                self.told = None;
            }
            (None, Some(key)) => self.play(key, 0, CUT_MS),
            _ => {}
        }
    }

    fn note(&mut self, note: Note) {
        match note {
            Note::Chained(id) => {
                if self.next.as_ref().is_some_and(|n| n.deck.id == id) {
                    if let Some(old) = &self.current
                        && let Some(fault) = old.deck.look().failed
                    {
                        self.out.event(Event::Error {
                            fault,
                            track: Some(old.track.clone()),
                        });
                    }
                    self.chained = false;
                    self.leave();
                    self.current = self.next.take();
                    self.started();
                } else if let Some(i) = self.revoked.iter().position(|(_, p)| p.deck.id == id) {
                    let (before, playing) = self.revoked.swap_remove(i);
                    self.entered(before, playing);
                }
            }
            Note::Freed(id) => self.revoked.retain(|(_, p)| p.deck.id != id),
            Note::Ended(id) => {
                if self.current.as_ref().is_some_and(|c| c.deck.id == id) {
                    let failed = self.current.as_ref().and_then(|c| c.deck.look().failed);
                    if let Some(fault) = failed {
                        self.failed(fault);
                    } else {
                        self.failures = 0;
                        self.advance();
                    }
                }
            }
            Note::Device(true) => self.told = None,
            Note::Device(false) => self.out.event(Event::Error {
                fault: Fault::new(Code::Audio, "No hay ninguna salida de sonido."),
                track: None,
            }),
        }
    }

    fn started(&mut self) {
        self.at = self.current.as_ref().map(|c| c.key);
        self.told = None;
    }

    /// Terminó la actual: la siguiente, o se acabó la cola.
    fn advance(&mut self) {
        let piece = self.current.as_ref().is_some_and(Playing::piece);
        match self.at.and_then(|at| self.follow(at, true)) {
            Some(key) if !piece => self.play(key, 0, 0),
            _ => self.stop(),
        }
    }

    fn failed(&mut self, fault: Fault) {
        let track = self.current.as_ref().map(|c| c.track.clone());
        let piece = self.current.as_ref().is_some_and(Playing::piece);
        self.out.event(Event::Error { fault, track });
        self.failures += 1;
        // Repetir una que falla no lleva a ningún lado.
        let next = self
            .at
            .and_then(|at| self.follow(at, false).filter(|n| *n != at));
        match next {
            Some(key) if self.failures < MAX_FAILURES && !piece => self.play(key, 0, 0),
            _ => self.stop(),
        }
    }

    /// Prepara la siguiente y hace el fundido cuando toca.
    fn watch(&mut self) {
        if self.paused {
            return;
        }
        let Some(current) = &self.current else { return };
        let look = current.deck.look();
        if let Some(fault) = look.failed.clone().filter(|_| look.empty) {
            return self.failed(fault);
        }
        if look.live || !look.opened || current.piece() {
            return;
        }
        // Lo que de verdad falta por oír, a la velocidad de ahora.
        let left = match look.dur_ms {
            0 if look.eof => 0,
            0 => return,
            dur => (dur.saturating_sub(look.pos_ms) as f32 / self.speed) as u64,
        };
        // Canciones más cortas que el fundido van seguidas, sin él.
        let fade = if look.dur_ms > u64::from(self.crossfade) * 3 {
            self.crossfade
        } else {
            0
        };
        if self.next.is_none() && (left <= u64::from(fade) + PREPARE_MS || look.eof) {
            let key = self.at.and_then(|at| self.follow(at, true));
            self.next = key.and_then(|key| self.open(key, 0));
        }
        let Some(next) = &self.next else { return };
        let ahead = next.deck.look();
        if ahead.failed.is_some() {
            // Se verá su turno al llegar, con su aviso.
            return;
        }
        if fade > 0 {
            if ahead.ready && left <= u64::from(fade) {
                let key = next.key;
                self.play(key, 0, left.max(200) as u32);
            }
        } else if ahead.ready && !self.chained {
            self.chained = true;
            self.output.send(Ctl::Chain(Some(next.deck.clone())));
        }
    }

    // ---- Avisos

    fn tell(&mut self) {
        let look = self
            .current
            .as_ref()
            .map(|c| c.deck.look())
            .unwrap_or_default();
        let status = match &self.current {
            None if self.paused => Status::Paused,
            None => Status::Stopped,
            Some(_) if self.paused => Status::Paused,
            // Mientras no salga sonido, la posición no puede avanzar.
            Some(_) if look.seeking => Status::Loading,
            Some(_) if look.sounding || (look.eof && look.empty) => Status::Playing,
            Some(_) => Status::Loading,
        };
        let track = match &self.current {
            Some(playing) => Some(&playing.track),
            None => self
                .at
                .and_then(|at| self.place(at))
                .map(|i| &self.entries[i].track),
        };
        let now = Told {
            track: track.map(|t| (t.source, t.id.clone())),
            status,
            now: look.now.clone(),
            dur_ms: look.dur_ms,
            still_ms: (status != Status::Playing).then_some(look.pos_ms),
        };
        let due = status == Status::Playing && self.told_at.elapsed() >= Duration::from_secs(1);
        if self.told.as_ref() == Some(&now) && !due {
            return;
        }
        let event = state(track.cloned(), &look, status, self.speed, self.latency.ms());
        self.out.event(event);
        self.told = Some(now);
        self.told_at = Instant::now();
    }
}

fn state(track: Option<Track>, look: &Look, status: Status, speed: f32, latency: u32) -> Event {
    let dur_ms = match (look.live, look.dur_ms) {
        (true, _) => 0,
        (_, 0) => track.as_ref().map_or(0, |t| t.dur_ms),
        (_, dur) => dur,
    };
    let late = if status == Status::Playing {
        (latency as f32 * speed) as u64
    } else {
        0
    };
    Event::State {
        track,
        pos_ms: look.pos_ms.saturating_sub(late),
        dur_ms,
        playing: status == Status::Playing,
        status,
        speed,
        now: look.now.clone(),
    }
}

/// Lo que puede entrar en la cola: un fragmento no.
fn queued(track: Track) -> Option<Track> {
    track.clean().filter(|t| t.source != Source::Preview)
}

fn bad() -> Fault {
    Fault::new(Code::Invalid, "Esa canción o esa posición no vale.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::song;

    /// El reproductor sin su hilo, y una salida que contesta la prueba.
    fn rig() -> (Player, Receiver<Ctl>, Sender<Msg>) {
        let (tx, rx) = mpsc::channel();
        let out = Out::new(std::io::sink());
        let net = Arc::new(crate::net::Net::new(out.clone()));
        let sources = Arc::new(Sources::new(net, Arc::new(Db::memory()), true));
        let (output, orders) = Output::fake();
        (Player::new(rx, out, sources, output), orders, tx)
    }

    /// A punto de acabar «A», con «B» ya en manos de la salida.
    fn chained() -> (Player, Receiver<Ctl>, u64) {
        let (mut player, orders, _) = rig();
        let tracks = ["A", "B", "C"].map(|n| song(n, n, "Ana")).to_vec();
        let queue = Order::SetQueue {
            tracks,
            index: 0,
            play: true,
        };
        player.order(queue).unwrap();
        player.current.as_ref().unwrap().deck.seek(199_000);
        let time = Instant::now();
        while !player.chained {
            assert!(time.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(2));
            player.watch();
        }
        let next = orders.try_iter().find_map(|c| match c {
            Ctl::Chain(Some(deck)) => Some(deck.id),
            _ => None,
        });
        (player, orders, next.unwrap())
    }

    fn title(player: &Player) -> &str {
        &player.current.as_ref().unwrap().track.title
    }

    fn started(orders: &Receiver<Ctl>) -> Vec<u64> {
        let ids = orders.try_iter().filter_map(|c| match c {
            Ctl::Start { deck, .. } => Some(deck.id),
            _ => None,
        });
        ids.collect()
    }

    #[test]
    fn the_queue_can_change_just_as_the_song_changes() {
        // Se añade una al final cuando «B» ya había entrado: «B» se queda.
        let (mut player, orders, id) = chained();
        let more = Order::Add {
            tracks: vec![song("D", "D", "Ana")],
            next: false,
        };
        player.order(more).unwrap();
        assert!(!player.chained && title(&player) == "A");
        player.note(Note::Chained(id));
        assert_eq!((title(&player), player.revoked.len()), ("B", 0));
        assert_eq!(player.at, Some(player.entries[1].key));
        // Nadie la cerró: sigue descodificando.
        assert!(started(&orders).is_empty());
        let deck = &player.current.as_ref().unwrap().deck;
        while !deck.look().ready {
            std::thread::sleep(Duration::from_millis(2));
        }

        // Si detrás de «A» va ahora otra, suena la otra.
        let (mut player, orders, id) = chained();
        player.order(Order::Move(2, 1)).unwrap();
        player.note(Note::Chained(id));
        assert_eq!(title(&player), "C");
        assert_eq!(started(&orders).len(), 1);

        // O ninguna.
        let (mut player, _orders, id) = chained();
        player.order(Order::Remove(2)).unwrap();
        player.order(Order::Remove(1)).unwrap();
        player.note(Note::Chained(id));
        assert!(player.current.is_none() && player.revoked.is_empty());

        // Si «B» no llegó a entrar, sigue «A» y se vuelve a preparar.
        let (mut player, _orders, id) = chained();
        player.order(Order::Crossfade(0)).unwrap();
        player.note(Note::Freed(id));
        assert!(title(&player) == "A" && player.revoked.is_empty());
        player.watch();
        assert!(player.next.is_some());

        // Se pidió otra canción: el aviso atrasado no la cambia.
        let (mut player, orders, id) = chained();
        player.order(Order::Move(2, 1)).unwrap();
        player.order(Order::Next).unwrap();
        started(&orders);
        player.note(Note::Chained(id));
        assert_eq!(title(&player), "C");
        assert!(started(&orders).is_empty());
    }

    #[test]
    fn next_uses_the_song_already_prepared() {
        let (mut player, orders, id) = chained();
        player.order(Order::Next).unwrap();
        assert_eq!(started(&orders), [id]);
        // Si la salida ya la había metido, su aviso no cambia nada.
        player.note(Note::Chained(id));
        assert_eq!(title(&player), "B");
    }

    #[test]
    fn a_fragment_plays_alone_and_leaves_no_trace() {
        let (mut player, orders, _) = rig();
        player.sources.set_previews(Some("US".into()));
        let queue = Order::SetQueue {
            tracks: ["A", "B"].map(|n| song(n, n, "Ana")).to_vec(),
            index: 0,
            play: true,
        };
        player.order(queue).unwrap();
        let piece = Track {
            source: Source::Preview,
            id: "1109731797".into(),
            title: "Trozo".into(),
            dur_ms: 30_000,
            link: "https://music.apple.com/us/song/1109731797".into(),
            ..song("x", "", "Otra")
        };
        player.order(Order::Play(piece.clone(), 0)).unwrap();
        assert_eq!(title(&player), "Trozo");
        // Ni en la cola, ni aunque se pida.
        let more = Order::Add {
            tracks: vec![piece],
            next: true,
        };
        player.order(more).unwrap();
        let queue = player.queue();
        assert_eq!((queue.tracks.len(), queue.index), (2, Some(0)));
        // Quitar de la cola la que estaba sonando no corta el fragmento.
        player.order(Order::Remove(0)).unwrap();
        assert_eq!((title(&player), player.entries.len()), ("Trozo", 1));
        while !player.current.as_ref().unwrap().deck.look().opened {
            std::thread::sleep(Duration::from_millis(2));
        }
        player.watch();
        assert!(player.next.is_none());
        // Al acabar se para, y la cola sigue ahí.
        let id = started(&orders).pop().unwrap();
        player.note(Note::Ended(id));
        assert!(player.current.is_none());
        assert_eq!(player.queue().index, Some(0));
        assert_eq!(player.db.history(0, 10).unwrap().1, 0);
        player.order(Order::Resume).unwrap();
        assert_eq!(title(&player), "B");
    }

    #[test]
    fn an_order_given_up_is_never_done() {
        let (player, _orders, tx) = rig();
        let handle = Handle(tx);
        let add = || Order::Add {
            tracks: vec![song("A", "A", "Ana")],
            next: false,
        };
        // Nadie atiende: se retira, y cuando vuelva no se hará.
        let fault = handle.ask_for(add(), Duration::from_millis(20));
        assert_eq!(fault.unwrap_err().code, Code::Timeout);
        std::thread::spawn(move || player.run());
        handle.ask(add()).unwrap();
        let Answer::Queue(queue) = handle.ask(Order::Get).unwrap() else {
            panic!()
        };
        assert_eq!(queue.tracks.len(), 1);

        // Empezada pero lenta: se espera su resultado de verdad.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok(Msg::Order(_, reply, claim)) = rx.recv() else {
                panic!()
            };
            assert!(claim.is(Claim::TAKEN));
            std::thread::sleep(Duration::from_millis(100));
            let _ = reply.send(Ok(Answer::Done));
        });
        let handle = Handle(tx);
        let answer = handle.ask_for(Order::Get, Duration::from_millis(20));
        assert_eq!(answer.unwrap(), Answer::Done);
        // Y sin reproductor, se dice.
        let fault = handle.ask(Order::Get).unwrap_err();
        assert_eq!(fault.code, Code::Internal);
    }
}
