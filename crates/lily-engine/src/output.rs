//! La salida de sonido: un hilo que mezcla las canciones que suenan, les
//! aplica los efectos y las entrega a Windows en modo compartido. Parado o
//! en pausa no hace nada: ni despierta.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::beat::Tap;
use crate::deck::Deck;
use crate::dsp::{Chain, Loudness, Params};
use crate::resample::{Converter, Resampler};
use crate::wasapi::Speaker;

/// Muestras por vuelta de la mezcla: 10 ms.
const BLOCK: usize = 480;
/// Fundido al pausar, saltar o cambiar a mano, en ms: evita el chasquido.
const QUICK: f32 = 25.;

pub enum Ctl {
    /// Empieza esta canción; lo que suene se va en `fade_ms`.
    Start {
        deck: Deck,
        fade_ms: u32,
    },
    /// La siguiente, que entra sin hueco cuando acabe la actual. Desde aquí es
    /// de la salida: contestará con [`Note::Chained`] o con [`Note::Freed`].
    Chain(Option<Deck>),
    /// Calla y suelta todo.
    Clear,
    Pause,
    Resume,
    Params(Params),
    Speed(f32),
    Normalize(bool),
    Device(Option<String>),
    Tap(Option<Arc<Tap>>),
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Note {
    /// Empezó a sonar la que iba detrás.
    Chained(u64),
    /// La que iba detrás se soltó sin llegar a sonar.
    Freed(u64),
    Ended(u64),
    /// Se perdió la salida de sonido, o volvió.
    Device(bool),
}

/// Dónde se oye, para no enseñar una posición adelantada.
#[derive(Clone, Default)]
pub struct Latency(Arc<AtomicU32>);

impl Latency {
    pub fn ms(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
}

pub struct Output {
    ctl: Sender<Ctl>,
    pub latency: Latency,
    /// Se cierra cuando el hilo termina.
    done: Receiver<()>,
}

/// A dónde va el sonido.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Speaker,
    /// Abre el dispositivo de verdad, pero solo le manda silencio.
    Muted,
    /// Sin dispositivo: el reloj del equipo marca el paso.
    Null,
}

impl Output {
    pub fn start(
        mode: Mode,
        record: Option<&Path>,
        note: impl Fn(Note) + Send + 'static,
    ) -> std::io::Result<Self> {
        let recorder = record.map(Recorder::create).transpose()?;
        let (ctl, orders) = mpsc::channel();
        let (alive, done) = mpsc::channel::<()>();
        let latency = Latency::default();
        let shared = latency.clone();
        std::thread::Builder::new()
            .name("lily-salida".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut worker = Worker::new(mode, orders, shared, Box::new(note));
                worker.recorder = recorder;
                worker.run();
                drop(alive);
            })?;
        Ok(Self { ctl, latency, done })
    }

    /// Calla y espera un poco a que el altavoz y la grabación se cierren.
    pub fn quit(&self) {
        self.send(Ctl::Quit);
        let _ = self.done.recv_timeout(Duration::from_millis(300));
    }

    /// Sin hilo: la prueba lee las órdenes y contesta por él.
    #[cfg(test)]
    pub fn fake() -> (Self, Receiver<Ctl>) {
        let (ctl, orders) = mpsc::channel();
        let fake = Self {
            ctl,
            latency: Latency::default(),
            done: mpsc::channel().1,
        };
        (fake, orders)
    }

    pub fn send(&self, ctl: Ctl) {
        let _ = self.ctl.send(ctl);
    }
}

/// Va de un valor a otro en línea recta.
#[derive(Clone, Copy, Debug)]
struct Ramp {
    now: f32,
    goal: f32,
    step: f32,
}

impl Ramp {
    fn at(now: f32) -> Self {
        Self {
            now,
            goal: now,
            step: 0.,
        }
    }

    fn to(&mut self, goal: f32, ms: f32, rate: u32) {
        self.goal = goal;
        self.step = (1000. / (ms.max(1.) * rate as f32)).abs();
    }

    fn next(&mut self) -> f32 {
        if self.now < self.goal {
            self.now = (self.now + self.step).min(self.goal);
        } else if self.now > self.goal {
            self.now = (self.now - self.step).max(self.goal);
        }
        // Misma potencia sumando las dos canciones de un fundido.
        match self.now {
            0. => 0.,
            1. => 1.,
            x => (x * std::f32::consts::FRAC_PI_2).sin(),
        }
    }

    fn silent(&self) -> bool {
        self.now == 0. && self.goal == 0.
    }
}

/// Una canción dentro de la mezcla.
struct Slot {
    deck: Deck,
    resampler: Resampler,
    /// Fundido de entrada y salida.
    fade: Ramp,
    /// Cortes: saltos y esperas a la red.
    gate: Ramp,
    /// Último salto atendido.
    turn: u32,
    /// Ganancia del volumen igualado, en dB; `None` antes de empezar.
    level: Option<f32>,
    /// Se quedó sin sonido y espera a tener bastante.
    starved: bool,
    leaving: bool,
    input: Vec<f32>,
}

/// Lo que deja de sonar ya no hace falta: ni su descarga ni su memoria.
impl Drop for Slot {
    fn drop(&mut self) {
        self.deck.close();
    }
}

impl Slot {
    fn new(deck: Deck, fade: Ramp) -> Self {
        Self {
            deck,
            resampler: Resampler::new(),
            fade,
            gate: Ramp::at(1.),
            turn: 0,
            level: None,
            starved: true,
            leaving: false,
            input: Vec::new(),
        }
    }

    /// Suma su sonido a `out`. Si la canción termina aquí, dice en qué muestra.
    fn mix(&mut self, out: &mut [f32], rate: u32, speed: f64, normalize: bool) -> Option<usize> {
        let end = self.sound(out, rate, speed, normalize);
        self.deck.set_sounding(!self.starved);
        end
    }

    fn sound(&mut self, out: &mut [f32], rate: u32, speed: f64, normalize: bool) -> Option<usize> {
        let frames = out.len() / 2;
        let (source, wanted) = self.deck.shape();
        if wanted != self.turn {
            if self.gate.now > 0. && !self.starved {
                self.gate.to(0., QUICK / 3., rate);
            } else {
                // Ya no se oye: a por lo del salto.
                self.deck.faded(wanted);
                self.turn = wanted;
                self.resampler.reset();
                self.gate = Ramp::at(0.);
                self.starved = true;
            }
        }
        if self.starved {
            let look = self.deck.look();
            if look.eof && look.empty && look.failed.is_none() && wanted == self.turn {
                return Some(0);
            }
            if !look.ready || look.failed.is_some() {
                return look.failed.is_some().then_some(0);
            }
            self.starved = false;
            self.gate.to(1., QUICK / 3., rate);
        }
        let goal = match self.deck.lufs() {
            Some(lufs) if normalize => Loudness::gain_db(lufs),
            _ => 0.,
        };
        // Al empezar, directo; luego, como mucho 1,5 dB por segundo.
        let slew = 1.5 * frames as f32 / rate as f32;
        let level = self
            .level
            .map_or(goal, |now| now + (goal - now).clamp(-slew, slew));
        let before = 10f32.powf(self.level.unwrap_or(level) / 20.);
        let after = 10f32.powf(level / 20.);
        self.level = Some(level);

        let step = f64::from(source) / f64::from(rate) * speed;
        let need = self.resampler.needs(frames, step);
        self.input.clear();
        let pull = self.deck.pull(&mut self.input, need, self.turn);
        let mut end = None;
        if pull.frames < need {
            if pull.eof {
                end = Some(((pull.frames as f64 / step) as usize).min(frames));
            } else if wanted == self.turn {
                // La red no llega: se apaga suave y se espera.
                let n = pull.frames.min(96);
                for (i, frame) in self.input.rchunks_exact_mut(2).take(n).enumerate() {
                    let gain = i as f32 / n as f32;
                    frame[0] *= gain;
                    frame[1] *= gain;
                }
                self.starved = true;
            }
        }
        let (fade, gate) = (&mut self.fade, &mut self.gate);
        let (mut level, change) = (before, (after - before) / frames as f32);
        self.resampler.mix(&self.input, step, frames, out, || {
            level += change;
            fade.next() * gate.next() * level
        });
        if self.starved {
            self.gate = Ramp::at(0.);
        }
        end
    }
}

/// Lo que el altavoz recibió y quizá no sonó: si cambia o lo desenchufan, se
/// repite en el nuevo.
#[derive(Default)]
struct Unheard {
    /// Lo último entregado.
    recent: Vec<f32>,
    /// Rescatado del altavoz anterior; sale antes que nada nuevo.
    again: Vec<f32>,
    rate: u32,
}

impl Unheard {
    /// Lo que cabe dentro del altavoz, y algo más.
    const MS: usize = 150;

    fn push(&mut self, mix: &[f32], rate: u32) {
        let most = rate as usize * Self::MS / 1000 * 2;
        self.recent.extend_from_slice(mix);
        let extra = self.recent.len().saturating_sub(most);
        self.recent.drain(..extra);
    }

    /// Las últimas `frames` muestras, a `rate`, no llegaron a oírse.
    fn lost(&mut self, frames: usize, rate: u32) {
        // Si tampoco acabó de sonar lo rescatado antes, va detrás.
        let extra = self.recent.len().saturating_sub(frames * 2);
        self.recent.drain(..extra);
        self.recent.append(&mut self.again);
        self.again = std::mem::take(&mut self.recent);
        self.rate = rate;
    }

    /// Para el altavoz nuevo: a su frecuencia y sin chasquido.
    fn ready(&mut self, rate: u32) {
        self.recent.clear();
        if self.again.is_empty() {
            return;
        }
        if self.rate != rate {
            Converter::new(self.rate, rate).run(&mut self.again);
        }
        let mut fade = Ramp::at(0.);
        fade.to(1., 5., rate);
        for frame in self.again.as_chunks_mut::<2>().0 {
            let gain = fade.next();
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }
}

/// Diagnóstico: guarda en un WAV lo que iría a los altavoces.
struct Recorder {
    file: File,
    /// Bytes de sonido escritos.
    bytes: u32,
    data: Vec<u8>,
}

impl Recorder {
    const RATE: u32 = 48_000;
    const MAX: u32 = 60 * Self::RATE * 8;

    fn create(path: &Path) -> std::io::Result<Self> {
        if path
            .extension()
            .is_none_or(|e| !e.eq_ignore_ascii_case("wav"))
        {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let mut this = Self {
            file: File::create(path)?,
            bytes: 0,
            data: Vec::new(),
        };
        this.header()?;
        Ok(this)
    }

    /// La cabecera dice el tamaño: se repasa cada poco y al terminar.
    fn header(&mut self) -> std::io::Result<()> {
        let mut head = Vec::with_capacity(44);
        head.extend(b"RIFF");
        head.extend((36 + self.bytes).to_le_bytes());
        head.extend(b"WAVEfmt \x10\0\0\0\x03\0\x02\0");
        head.extend(Self::RATE.to_le_bytes());
        head.extend((Self::RATE * 8).to_le_bytes());
        head.extend(b"\x08\0\x20\0data");
        head.extend(self.bytes.to_le_bytes());
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&head)?;
        self.file.seek(SeekFrom::End(0)).map(drop)
    }

    /// `Err` al llegar al tope o si el disco falla: ya no se graba más.
    fn push(&mut self, mix: &[f32]) -> Result<(), ()> {
        let left = (Self::MAX - self.bytes) as usize / 4;
        self.data.clear();
        let samples = mix.iter().take(left);
        self.data.extend(samples.flat_map(|s| s.to_le_bytes()));
        self.file.write_all(&self.data).map_err(drop)?;
        let before = self.bytes / (Self::RATE * 8);
        self.bytes += self.data.len() as u32;
        if self.bytes / (Self::RATE * 8) != before {
            self.header().map_err(drop)?;
        }
        if self.bytes < Self::MAX {
            Ok(())
        } else {
            Err(())
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.header();
    }
}

struct Worker {
    mode: Mode,
    orders: Receiver<Ctl>,
    note: Box<dyn Fn(Note) + Send>,
    latency: Latency,
    device: Option<String>,
    slots: Vec<Slot>,
    next: Option<Deck>,
    params: Params,
    chain: Option<Chain>,
    speed: Ramp,
    normalize: bool,
    /// Pausa y reanudación, con su fundido.
    transport: Ramp,
    tap: Option<Arc<Tap>>,
    mix: Vec<f32>,
    unheard: Unheard,
    recorder: Option<Recorder>,
    quit: bool,
}

impl Worker {
    fn new(
        mode: Mode,
        orders: Receiver<Ctl>,
        latency: Latency,
        note: Box<dyn Fn(Note) + Send>,
    ) -> Self {
        Self {
            mode,
            orders,
            note,
            latency,
            device: None,
            slots: Vec::new(),
            next: None,
            params: Params::default(),
            chain: None,
            speed: Ramp::at(1.),
            normalize: true,
            transport: Ramp::at(1.),
            tap: None,
            mix: Vec::new(),
            unheard: Unheard::default(),
            recorder: None,
            quit: false,
        }
    }

    fn run(mut self) {
        let mut lost = false;
        while !self.quit {
            // Sin nada que sonar, a dormir hasta la próxima orden.
            if self.idle() {
                match self.orders.recv() {
                    Ok(ctl) => self.order(ctl, 48_000),
                    Err(_) => return,
                }
                continue;
            }
            match Speaker::open(self.mode, self.device.as_deref()) {
                Ok(speaker) => {
                    if std::mem::take(&mut lost) {
                        (self.note)(Note::Device(true));
                    }
                    if self.play(speaker).is_err() && !self.quit {
                        // Desenchufado o cambiado: se prueba enseguida con el nuevo.
                        self.wait(Duration::from_millis(150));
                    }
                }
                Err(()) => {
                    self.slots.iter().for_each(|s| s.deck.set_sounding(false));
                    if !std::mem::replace(&mut lost, true) {
                        (self.note)(Note::Device(false));
                    }
                    self.wait(Duration::from_secs(2));
                }
            }
        }
    }

    fn idle(&self) -> bool {
        self.slots.is_empty() || self.transport.silent()
    }

    /// Atiende órdenes durante un rato, sin sonar.
    fn wait(&mut self, time: Duration) {
        let until = Instant::now() + time;
        while !self.quit {
            let left = until.saturating_duration_since(Instant::now());
            match self.orders.recv_timeout(left) {
                Ok(ctl) => {
                    // Se eligió otro altavoz: no hay por qué esperar más.
                    if self.obey(ctl, 48_000) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => return,
                Err(RecvTimeoutError::Disconnected) => self.quit = true,
            }
        }
    }

    /// Suena hasta que no quede nada, haya pausa o falle el dispositivo.
    fn play(&mut self, mut speaker: Speaker) -> Result<(), ()> {
        let rate = speaker.rate;
        let mut chain = Chain::new(rate, self.params);
        self.latency.0.store(
            speaker.latency_ms() + (chain.delay() as u32 * 1000) / rate,
            Ordering::Relaxed,
        );
        chain.set(self.params);
        self.chain = Some(chain);
        self.unheard.ready(rate);
        // Tras el último sonido, lo justo para que salga la cola del búfer.
        let mut tail = 0;
        let limit = rate as usize / 4;
        // Lo que no llegó a oírse además de lo que quede en el altavoz.
        let (lost, result) = 'sound: loop {
            loop {
                match self.orders.try_recv() {
                    Ok(ctl) => {
                        if self.obey(ctl, rate) {
                            break 'sound (Some(0), Ok(()));
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => self.quit = true,
                }
                if self.quit {
                    break;
                }
            }
            if self.quit {
                return Ok(());
            }
            let mut free = match speaker.room() {
                Ok(free) => free,
                Err(()) => break (Some(0), Err(())),
            };
            while free > 0 {
                self.fill(free.min(BLOCK), rate);
                let frames = self.mix.len() / 2;
                free -= frames;
                tail = if self.idle() { tail + frames } else { 0 };
                if speaker.write(&self.mix).is_err() {
                    break 'sound (Some(frames), Err(()));
                }
                if speaker.real() {
                    self.unheard.push(&self.mix, rate);
                }
            }
            if tail > limit {
                break (None, Ok(()));
            }
            // Una orden despierta antes de tiempo.
            match self.orders.recv_timeout(Speaker::PERIOD) {
                Ok(ctl) => {
                    if self.obey(ctl, rate) {
                        break (Some(0), Ok(()));
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => self.quit = true,
            }
        };
        match lost {
            Some(frames) => {
                if frames > 0 {
                    self.unheard.push(&self.mix, rate);
                }
                self.unheard.lost(speaker.pending() + frames, rate);
            }
            None => self.unheard = Unheard::default(),
        }
        self.chain = None;
        self.mix = Vec::new();
        result
    }

    /// Atiende una orden. `true` si hay que cambiar de altavoz.
    fn obey(&mut self, ctl: Ctl, rate: u32) -> bool {
        match ctl {
            Ctl::Device(name) => {
                let change = name != self.device;
                self.device = name;
                change
            }
            ctl => {
                self.order(ctl, rate);
                false
            }
        }
    }

    /// Deja en `mix` lo siguiente para el altavoz: hasta `frames` muestras.
    fn fill(&mut self, frames: usize, rate: u32) {
        let again = &mut self.unheard.again;
        if again.is_empty() {
            return self.block(frames, rate);
        }
        let n = again.len().min(frames * 2);
        self.mix.clear();
        self.mix.extend(again.drain(..n));
    }

    /// Mezcla en `mix` las siguientes `frames` muestras.
    fn block(&mut self, frames: usize, rate: u32) {
        self.mix.clear();
        self.mix.resize(frames * 2, 0.);
        if !self.transport.silent() {
            // La velocidad se acerca sin prisa: suena a disco, no a salto.
            let speed = self.speed.now + (self.speed.goal - self.speed.now) * 0.15;
            self.speed.now = if (speed - self.speed.goal).abs() < 1e-3 {
                self.speed.goal
            } else {
                speed
            };
            let speed = f64::from(self.speed.now);
            let mut ended = None;
            for slot in &mut self.slots {
                if let Some(at) = slot.mix(&mut self.mix, rate, speed, self.normalize) {
                    if slot.leaving {
                        slot.fade = Ramp::at(0.);
                    } else {
                        ended = Some((slot.deck.id, at));
                    }
                }
            }
            if let Some((id, at)) = ended {
                self.slots.retain(|s| s.deck.id != id);
                match self.next.take() {
                    // Justo en la muestra siguiente: sin hueco.
                    Some(deck) => {
                        let mut slot = Slot::new(deck, Ramp::at(1.));
                        slot.turn = slot.deck.shape().1;
                        let _ = slot.mix(&mut self.mix[at * 2..], rate, speed, self.normalize);
                        // Pegada a la anterior no hace falta entrar suave.
                        (self.note)(Note::Chained(slot.deck.id));
                        self.slots.push(slot);
                    }
                    None => (self.note)(Note::Ended(id)),
                }
            }
            // La que se iba y se quedó sin sonido ya no tiene nada que decir.
            self.slots
                .retain(|s| !(s.leaving && (s.fade.silent() || s.starved)));
            if self.transport.now != 1. || self.transport.goal != 1. {
                for frame in self.mix.as_chunks_mut::<2>().0 {
                    let gain = self.transport.next();
                    frame[0] *= gain;
                    frame[1] *= gain;
                }
            }
        }
        if let Some(chain) = &mut self.chain {
            chain.run(&mut self.mix);
        }
        if let Some(tap) = &self.tap {
            tap.push(&self.mix, rate);
        }
        self.recorder.take_if(|r| r.push(&self.mix).is_err());
    }

    /// La que iba detrás ya no hace falta.
    fn free(&mut self) {
        if let Some(deck) = self.next.take() {
            deck.close();
            (self.note)(Note::Freed(deck.id));
        }
    }

    fn order(&mut self, ctl: Ctl, rate: u32) {
        match ctl {
            Ctl::Start { deck, fade_ms } => {
                let (silent, id) = (self.idle(), deck.id);
                self.unheard.again.clear();
                // La que iba detrás puede ser justo esta.
                self.next.take_if(|n| n.id == id);
                self.free();
                for slot in self.slots.iter_mut().filter(|s| s.deck.id != id) {
                    slot.leaving = true;
                    slot.fade.to(
                        0.,
                        if silent {
                            1.
                        } else {
                            QUICK.max(fade_ms as f32)
                        },
                        rate,
                    );
                }
                if silent {
                    self.slots.retain(|s| s.deck.id == id);
                }
                if self.slots.iter().any(|s| s.deck.id == id) {
                    // Entró ella sola justo antes de pedirla.
                    self.transport.to(1., QUICK, rate);
                    return;
                }
                // Nunca más de una saliendo: tres canciones a la vez son un lío.
                let extra = self.slots.len().saturating_sub(2);
                self.slots.drain(..extra);
                let mut fade = Ramp::at(if fade_ms > 0 { 0. } else { 1. });
                fade.to(1., fade_ms as f32, rate);
                let mut slot = Slot::new(deck, fade);
                slot.turn = slot.deck.shape().1;
                slot.gate = Ramp::at(0.);
                self.slots.push(slot);
                self.transport = Ramp::at(1.);
            }
            Ctl::Chain(deck) => {
                self.free();
                self.next = deck;
            }
            Ctl::Clear => {
                self.unheard.again.clear();
                self.free();
                if self.transport.silent() {
                    self.slots.clear();
                }
                for slot in &mut self.slots {
                    slot.leaving = true;
                    slot.fade.to(0., QUICK, rate);
                }
            }
            Ctl::Pause => {
                self.unheard.again.clear();
                self.transport.to(0., QUICK, rate);
            }
            Ctl::Resume => self.transport.to(1., QUICK, rate),
            Ctl::Params(params) => {
                self.params = params;
                if let Some(chain) = &mut self.chain {
                    chain.set(params);
                }
            }
            Ctl::Speed(speed) => {
                self.speed.goal = speed;
                if self.idle() {
                    self.speed.now = speed;
                }
            }
            Ctl::Normalize(on) => self.normalize = on,
            Ctl::Device(name) => self.device = name,
            Ctl::Tap(tap) => self.tap = tap,
            Ctl::Quit => self.quit = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::deck::Input;
    use crate::deck::tests::{Raw, wav};
    use crate::decode::Decoder;
    use crate::net::Net;

    const RATE: u32 = 48_000;

    struct Rig {
        worker: Worker,
        notes: Arc<Mutex<Vec<Note>>>,
        out: Vec<f32>,
    }

    impl Rig {
        fn new() -> Self {
            let notes = Arc::new(Mutex::new(Vec::new()));
            let seen = notes.clone();
            let note = Box::new(move |n| seen.lock().unwrap().push(n));
            let mut worker = Worker::new(Mode::Null, mpsc::channel().1, Latency::default(), note);
            worker.normalize = false;
            Self {
                worker,
                notes,
                out: Vec::new(),
            }
        }

        /// Un tono con golpes a 120 por minuto, ya listo para sonar.
        fn deck(&self, id: u64, ms: u64) -> Deck {
            let deck = Deck::open(id, Arc::new(Net::local()), 0, move || {
                Ok(Input::Tone { ms })
            });
            ready(&deck);
            deck
        }

        fn run(&mut self, ms: usize) {
            for _ in 0..ms / 10 {
                // El descodificador va en otro hilo: se le deja llenar.
                for slot in &self.worker.slots {
                    let look = slot.deck.look();
                    if !look.eof && !look.ready && slot.turn == slot.deck.shape().1 {
                        ready(&slot.deck);
                    }
                }
                self.worker.block(BLOCK, RATE);
                self.out.extend_from_slice(&self.worker.mix);
            }
        }

        /// El mayor salto entre dos muestras seguidas.
        fn jump(&self) -> f32 {
            self.out
                .windows(3)
                .map(|w| (w[2] - w[0]).abs())
                .fold(0., f32::max)
        }

        fn peak(&self, from_ms: usize, to_ms: usize) -> f32 {
            self.out[from_ms * 96..to_ms * 96]
                .iter()
                .fold(0., |m, s| m.max(s.abs()))
        }
    }

    fn ready(deck: &Deck) {
        for _ in 0..500 {
            let look = deck.look();
            if look.ready || look.failed.is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("no llegó a estar lista");
    }

    #[test]
    fn songs_in_a_row_have_no_gap() {
        let mut rig = Rig::new();
        let (a, b) = (rig.deck(1, 600), rig.deck(2, 600));
        rig.worker.order(
            Ctl::Start {
                deck: a,
                fade_ms: 0,
            },
            RATE,
        );
        rig.worker.order(Ctl::Chain(Some(b)), RATE);
        rig.run(1_500);
        assert_eq!(
            *rig.notes.lock().unwrap(),
            [Note::Chained(2), Note::Ended(2)]
        );
        assert!(rig.worker.idle());
        // La segunda empieza justo donde acaba la primera.
        let (first, second) = (
            &rig.out[2_000..40_000],
            &rig.out[2_000 + 28_800 * 2..40_000 + 28_800 * 2],
        );
        let worst = first
            .iter()
            .zip(second)
            .map(|(a, b)| (a - b).abs())
            .fold(0., f32::max);
        assert!(worst < 1e-3, "{worst}");
    }

    #[test]
    fn nothing_the_user_does_clicks() {
        let mut rig = Rig::new();
        let long = rig.deck(1, 60_000);
        rig.worker.order(
            Ctl::Start {
                deck: long.clone(),
                fade_ms: 30,
            },
            RATE,
        );
        rig.run(730);
        // Saltar, a la vez que suena un golpe.
        rig.run(290);
        long.seek(30_010);
        rig.run(600);
        assert!(
            (30_400..31_000).contains(&long.look().pos_ms),
            "{}",
            long.look().pos_ms
        );
        // Pausa y vuelta.
        rig.worker.order(Ctl::Pause, RATE);
        rig.run(100);
        assert!(rig.worker.idle());
        let paused = long.look().pos_ms;
        rig.run(200);
        assert_eq!(long.look().pos_ms, paused);
        rig.worker.order(Ctl::Resume, RATE);
        rig.run(520);
        // Otra canción, otra velocidad y todo fuera.
        let other = rig.deck(2, 60_000);
        rig.worker.order(
            Ctl::Start {
                deck: other,
                fade_ms: 30,
            },
            RATE,
        );
        rig.run(510);
        rig.worker.order(Ctl::Speed(1.5), RATE);
        rig.run(800);
        rig.worker.order(Ctl::Speed(1.), RATE);
        rig.run(800);
        rig.worker.order(Ctl::Clear, RATE);
        rig.run(100);
        assert!(rig.worker.slots.is_empty());
        // El tono más empinado cambia 0,004 por muestra; con velocidad, 0,006.
        assert!(rig.jump() < 0.02, "{}", rig.jump());
        assert!(rig.peak(0, 700) > 0.3);
    }

    #[test]
    fn a_crossfade_keeps_both_sounding() {
        let mut rig = Rig::new();
        let (a, b) = (rig.deck(1, 60_000), rig.deck(2, 60_000));
        rig.worker.order(
            Ctl::Start {
                deck: a,
                fade_ms: 0,
            },
            RATE,
        );
        rig.run(1_000);
        rig.worker.order(
            Ctl::Start {
                deck: b,
                fade_ms: 1_000,
            },
            RATE,
        );
        rig.run(500);
        assert_eq!(rig.worker.slots.len(), 2);
        // A la mitad, los dos golpes a la vez: 0,7 cada uno.
        rig.run(700);
        assert_eq!(rig.worker.slots.len(), 1);
        assert!(rig.peak(1_500, 1_600) > 0.45, "{}", rig.peak(1_500, 1_600));
        assert!(rig.jump() < 0.02);
        // Se fue por el fundido, no porque terminara.
        assert!(rig.notes.lock().unwrap().is_empty());
    }

    fn start(deck: &Deck) -> Ctl {
        Ctl::Start {
            deck: deck.clone(),
            fade_ms: 0,
        }
    }

    #[test]
    fn the_next_song_is_freed_or_enters_but_never_both() {
        let mut rig = Rig::new();
        let notes = |rig: &Rig| std::mem::take(&mut *rig.notes.lock().unwrap());
        let (a, b, c) = (rig.deck(1, 600), rig.deck(2, 60_000), rig.deck(3, 60_000));
        rig.worker.order(start(&a), RATE);
        rig.worker.order(Ctl::Chain(Some(b)), RATE);
        rig.worker.order(Ctl::Chain(Some(c.clone())), RATE);
        assert_eq!(notes(&rig), [Note::Freed(2)]);
        rig.run(1_000);
        assert_eq!(notes(&rig), [Note::Chained(3)]);
        // La retiran tarde: ya suena, y sigue.
        rig.worker.order(Ctl::Chain(None), RATE);
        rig.run(1_000);
        assert!(notes(&rig).is_empty());
        assert!(c.look().sounding && c.look().pos_ms > 1_300);
        // La piden cuando ya entró sola: ni dos veces ni desde el principio.
        rig.worker.order(start(&c), RATE);
        rig.run(100);
        assert_eq!(rig.worker.slots.len(), 1);
        assert!(c.look().sounding && c.look().pos_ms > 1_400);
        assert!(rig.jump() < 0.02, "{}", rig.jump());
        // La que iba detrás, pedida a mano, no se suelta.
        let d = rig.deck(4, 60_000);
        rig.worker.order(Ctl::Chain(Some(d.clone())), RATE);
        rig.worker.order(start(&d), RATE);
        rig.run(200);
        assert!(notes(&rig).is_empty() && rig.worker.next.is_none());
        assert!(d.look().sounding && rig.worker.slots.len() == 1);
        // Y callar suelta la que esperaba.
        let e = rig.deck(5, 60_000);
        rig.worker.order(Ctl::Chain(Some(e)), RATE);
        rig.worker.order(Ctl::Clear, RATE);
        assert_eq!(notes(&rig), [Note::Freed(5)]);
    }

    #[test]
    fn waiting_for_the_network_is_not_playing() {
        let mut rig = Rig::new();
        // Un segundo de canción, que llega a trozos.
        let limit = Arc::new(AtomicUsize::new(44));
        let raw = Raw {
            data: Cursor::new(wav(RATE, 1_000)),
            seekable: false,
            limit: limit.clone(),
        };
        let deck = Deck::open(1, Arc::new(Net::local()), 0, move || {
            Ok(Input::Raw(raw, false))
        });
        let ms = |ms: usize| 44 + ms * 48 * 4;
        rig.worker.order(start(&deck), RATE);
        rig.worker.block(BLOCK, RATE);
        assert!(!deck.look().sounding);
        limit.store(ms(400), Ordering::Relaxed);
        ready(&deck);
        rig.worker.block(BLOCK, RATE);
        assert!(deck.look().sounding);
        // Los bloques van más deprisa que quien descodifica: que acabe antes.
        std::thread::sleep(Duration::from_millis(100));
        // Se queda sin nada a los 400 ms y espera.
        for _ in 0..60 {
            rig.worker.block(BLOCK, RATE);
        }
        let stuck = deck.look();
        assert!(!stuck.sounding && stuck.empty && stuck.pos_ms <= 400);
        // Llega algo, pero no bastante: ni suena ni avanza.
        limit.store(ms(500), Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(100));
        rig.worker.block(BLOCK, RATE);
        let still = deck.look();
        assert!(!still.sounding && !still.empty && !still.ready, "{still:?}");
        assert_eq!(still.pos_ms, stuck.pos_ms);
        limit.store(usize::MAX, Ordering::Relaxed);
        ready(&deck);
        rig.worker.block(BLOCK, RATE);
        assert!(deck.look().sounding && deck.look().pos_ms > stuck.pos_ms);
    }

    #[test]
    fn a_new_speaker_goes_on_from_the_last_sound_heard() {
        // Lo mismo con un altavoz y con otro que lo sustituye a mitad.
        for (rate, late) in [(RATE, 0), (RATE, 480), (44_100, 0)] {
            let mut whole = Rig::new();
            let deck = whole.deck(1, 60_000);
            whole.worker.order(start(&deck), RATE);
            whole.run(1_000);

            let mut rig = Rig::new();
            let deck = rig.deck(1, 60_000);
            rig.worker.order(start(&deck), RATE);
            let turn = |rig: &mut Rig, rate| {
                ready(&deck);
                rig.worker.fill(BLOCK, rate);
                rig.worker.unheard.push(&rig.worker.mix, rate);
                rig.out.extend_from_slice(&rig.worker.mix);
            };
            for _ in 0..52 {
                turn(&mut rig, RATE);
            }
            // Dentro quedaban 100 ms: el usuario solo oyó 420.
            rig.worker.unheard.lost(4_800, RATE);
            rig.out.truncate(420 * 96);
            rig.worker.unheard.ready(RATE);
            if late > 0 {
                // El segundo también falla, a los 10 ms de empezar.
                turn(&mut rig, RATE);
                rig.worker.unheard.lost(480, RATE);
                rig.out.truncate(420 * 96);
            }
            rig.worker.unheard.ready(rate);
            let again = rig.worker.unheard.again.len() / 2;
            assert!(again.abs_diff(rate as usize / 10) < 40, "{again}");
            if rate != RATE {
                continue;
            }
            while rig.out.len() < whole.out.len() {
                turn(&mut rig, rate);
            }
            // Igual que sin el cambio, salvo la entrada suave de 5 ms.
            let after = 426 * 96;
            assert_eq!(rig.out[..420 * 96], whole.out[..420 * 96]);
            assert_eq!(rig.out[after..], whole.out[after..]);
            // Si mientras tanto se pide otra cosa, lo viejo no vuelve.
            rig.worker.unheard.lost(4_800, RATE);
            rig.worker.order(Ctl::Clear, RATE);
            assert!(rig.worker.unheard.again.is_empty());
        }
    }

    #[test]
    fn a_recording_is_what_would_sound() {
        let folder = std::env::temp_dir();
        let path = folder.join(format!("lily-grabar-{}.wav", std::process::id()));
        assert!(Recorder::create(&path.with_extension("txt")).is_err());
        let mut rig = Rig::new();
        rig.worker.recorder = Some(Recorder::create(&path).unwrap());
        let deck = rig.deck(1, 60_000);
        rig.worker.order(start(&deck), RATE);
        rig.run(1_500);
        rig.worker.recorder = None;
        let read = || {
            let file = Box::new(File::open(&path).unwrap());
            let mut decoder = Decoder::open(file, "wav", false).unwrap();
            assert_eq!(decoder.rate, RATE);
            let mut sound = Vec::new();
            while decoder.next(&mut sound).unwrap() {}
            sound
        };
        assert!(read() == rig.out && rig.peak(0, 1_000) > 0.3);
        // Un minuto y ni una muestra más.
        let mut recorder = Recorder::create(&path).unwrap();
        let second = vec![0.25; RATE as usize * 2];
        let count = (0..100).take_while(|_| recorder.push(&second).is_ok());
        assert_eq!(count.count(), 59);
        drop(recorder);
        assert_eq!(read().len(), RATE as usize * 2 * 60);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_song_that_fails_ends() {
        let mut rig = Rig::new();
        let bad = lily_proto::Fault::new(lily_proto::Code::Network, "x");
        let deck = Deck::open(9, Arc::new(Net::local()), 0, move || Err(bad));
        ready(&deck);
        rig.worker.order(Ctl::Start { deck, fade_ms: 0 }, RATE);
        rig.run(20);
        assert_eq!(*rig.notes.lock().unwrap(), [Note::Ended(9)]);
    }
}
