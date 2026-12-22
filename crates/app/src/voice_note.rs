//! Mensajes de voz: grabar el micrófono en Ogg/Opus y reproducir los
//! recibidos. Cada cosa tiene su hilo y su flujo de audio propio, que solo
//! existen mientras dura; una llamada en curso sigue con los suyos.
//!
//! En la app falsa y en las pruebas nunca se abre un dispositivo: se graba
//! un sonido inventado y se «reproduce» con el reloj.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dl_voice::{
    CaptureBuffer, Clip, Encoder, FRAME_SAMPLES, MonoFrame, OggWriter, SAMPLE_RATE, StereoFrame,
    Stretch,
};

use crate::audio::{Capture, MicHold, Output, Playback, Solo};
use crate::audio_prefs;
use crate::denoise::Stage;

/// Lo máximo que se graba: 20 minutos (unos 5 MB).
pub const MAX_FRAMES: usize = 20 * 60 * 50;
/// Menos de esto es un clic sin querer.
const MIN_FRAMES: usize = 25;
/// Tramas por punto de la onda (100 ms).
const LEVEL_FRAMES: usize = 5;
/// Cada cuánto trabajan los dos hilos.
const TICK: Duration = Duration::from_millis(20);
/// Lo que queda en el altavoz cuando ya no hay más que mandarle.
const TAIL: Duration = Duration::from_millis(80);
const FAKE: bool = cfg!(any(test, feature = "mock"));

/// Una grabación terminada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub ogg: Arc<[u8]>,
    pub ms: u32,
    /// Un punto cada 100 ms.
    pub wave: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Otro punto de la onda.
    Level(u8),
    Done(Note),
    Failed(&'static str),
}

const RUN: u8 = 0;
const FINISH: u8 = 1;
const CANCEL: u8 = 2;

/// Una grabación en marcha; soltarla la cancela.
pub struct Recorder(Arc<AtomicU8>);

impl Recorder {
    /// Termina: llegará `Done` (o `Failed`).
    pub fn finish(&self) {
        let _ = self
            .0
            .compare_exchange(RUN, FINISH, Ordering::Relaxed, Ordering::Relaxed);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self
            .0
            .compare_exchange(RUN, CANCEL, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// Empieza a grabar. `event` se llama desde el hilo de la grabación.
pub fn record(event: impl Fn(Event) + Send + 'static) -> Option<Recorder> {
    record_limit(MAX_FRAMES, event)
}

/// Tres segundos como máximo, incluso si se bloquea la interfaz.
pub fn mic_test() -> Option<(Recorder, std::sync::mpsc::Receiver<Event>)> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let recorder = record_limit(150, move |event| {
        if !matches!(event, Event::Level(_)) {
            let _ = tx.try_send(event);
        }
    })?;
    Some((recorder, rx))
}

fn record_limit(limit: usize, event: impl Fn(Event) + Send + 'static) -> Option<Recorder> {
    let stop = Arc::new(AtomicU8::new(RUN));
    let theirs = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("nota-voz".into())
        .spawn(move || {
            if let Some(last) = recording(&theirs, &event, limit) {
                event(last);
            }
        })
        .ok()?;
    Some(Recorder(stop))
}

enum Mic {
    Device(Solo, Capture),
    Fake(Instant, usize),
}

impl Mic {
    fn open() -> Option<(Self, u32, u16)> {
        if FAKE {
            return Some((Mic::Fake(Instant::now(), 0), SAMPLE_RATE, 1));
        }
        let (solo, capture) = Solo::input().ok()?;
        let (rate, channels) = (capture.rate, capture.channels);
        Some((Mic::Device(solo, capture), rate, channels))
    }

    /// Todo lo que haya llegado. `false`: se desconectó.
    fn read(&mut self, out: &mut Vec<f32>) -> bool {
        match self {
            Mic::Device(solo, capture) => {
                let ready = capture.ring.slots();
                if let Ok(chunk) = capture.ring.read_chunk(ready) {
                    let (a, b) = chunk.as_slices();
                    out.extend_from_slice(a);
                    out.extend_from_slice(b);
                    chunk.commit_all();
                }
                !solo.lost()
            }
            Mic::Fake(start, sent) => {
                let now = (start.elapsed().as_secs_f64() * f64::from(SAMPLE_RATE)) as usize;
                out.extend((*sent..now).map(fake_voice));
                *sent = now;
                true
            }
        }
    }
}

/// Algo con la forma de una voz: sílabas de un tono que sube y baja.
fn fake_voice(i: usize) -> f32 {
    let t = i as f32 / SAMPLE_RATE as f32;
    let syllable = (t * 9.).sin().max(0.) * (0.55 + 0.45 * (t * 1.7).sin());
    (t * 180. * std::f32::consts::TAU).sin() * syllable * 0.5
}

/// De pico lineal a punto de la onda: −50 dB es el suelo.
fn level(peak: f32) -> u8 {
    let db = 20. * peak.max(1e-6).log10();
    ((db + 50.) / 50. * 255.).clamp(0., 255.) as u8
}

struct Tape {
    encoder: Encoder,
    ogg: OggWriter,
    frames: usize,
    peak: f32,
    wave: Vec<u8>,
    packet: [u8; 1500],
}

impl Tape {
    fn new() -> Option<Self> {
        let encoder = Encoder::note().ok()?;
        let skip = u16::try_from(encoder.lookahead()).ok()?;
        // El número de serie solo distingue flujos dentro de un archivo.
        Some(Self {
            encoder,
            ogg: OggWriter::new(1, skip),
            frames: 0,
            peak: 0.,
            wave: Vec::new(),
            packet: [0; 1500],
        })
    }

    /// Una trama; el punto de la onda que complete.
    fn push(&mut self, pcm: &MonoFrame) -> Option<u8> {
        if let Some(n) = self.encoder.encode(pcm, &mut self.packet) {
            self.ogg.push(&self.packet[..n]);
        }
        self.frames += 1;
        self.peak = pcm.iter().fold(self.peak, |m, x| m.max(x.abs()));
        if !self.frames.is_multiple_of(LEVEL_FRAMES) {
            return None;
        }
        let point = level(std::mem::take(&mut self.peak));
        self.wave.push(point);
        Some(point)
    }

    fn finish(mut self) -> Note {
        let samples = (self.frames * FRAME_SAMPLES) as u64;
        // Una trama más saca lo que el códec aún retiene.
        if let Some(n) = self.encoder.encode(&[0.; FRAME_SAMPLES], &mut self.packet) {
            self.ogg.push(&self.packet[..n]);
        }
        Note {
            ogg: self.ogg.finish(samples).into(),
            ms: u32::try_from(self.frames * 20).unwrap_or(u32::MAX),
            wave: self.wave,
        }
    }
}

/// El hilo de la grabación. `None`: se canceló.
fn recording(stop: &AtomicU8, event: &impl Fn(Event), limit: usize) -> Option<Event> {
    const NO_MIC: &str = "No se pudo abrir el micrófono.";
    // Mientras tanto, la llamada en curso no oye esta grabación.
    let _hold = MicHold::new();
    let Some((mut mic, rate, channels)) = Mic::open() else {
        return Some(Event::Failed(t!(NO_MIC)));
    };
    let (Some(mut capture), Some(mut tape)) = (CaptureBuffer::new(rate, channels), Tape::new())
    else {
        return Some(Event::Failed(t!(NO_MIC)));
    };
    let mut stage = Stage::new();
    let mut pending: Vec<f32> = Vec::new();
    let started = Instant::now();
    loop {
        std::thread::sleep(TICK);
        let state = stop.load(Ordering::Relaxed);
        if state == CANCEL {
            return None;
        }
        let alive = mic.read(&mut pending);
        stage.refresh();
        let mut used = 0;
        loop {
            let n = capture.push(&pending[used..]);
            used += n;
            let mut popped = false;
            while let Some(frame) = capture.pop() {
                popped = true;
                if let Some(point) = tape.push(stage.apply(frame)) {
                    event(Event::Level(point));
                }
                if tape.frames == limit {
                    return Some(Event::Done(tape.finish()));
                }
            }
            if n == 0 && !popped {
                break;
            }
        }
        pending.drain(..used);
        if state == FINISH
            || !alive
            || (limit < MAX_FRAMES && started.elapsed() >= Duration::from_secs(3))
        {
            return Some(if tape.frames < MIN_FRAMES {
                Event::Failed(if alive {
                    t!("El mensaje de voz es demasiado corto.")
                } else {
                    t!(NO_MIC)
                })
            } else {
                Event::Done(tape.finish())
            });
        }
    }
}

// ------------------------------------------------------------ reproductor

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Playing,
    Ended,
    Failed,
}

struct Shared {
    stop: AtomicBool,
    paused: AtomicBool,
    /// Décimas: 10, 15 o 20.
    speed: AtomicU8,
    /// Muestra a la que saltar; `u64::MAX`: ninguna.
    seek: AtomicU64,
    /// Muestra por la que va.
    position: AtomicU64,
    state: AtomicU8,
}

/// Una nota sonando; soltarla la para.
pub struct Player {
    shared: Arc<Shared>,
    /// Duración en muestras.
    total: u64,
}

impl Player {
    /// `None` si el archivo no se entiende.
    pub fn start(data: Arc<[u8]>, speed: u8) -> Option<Self> {
        let clip = Clip::open(data)?;
        let total = clip.samples()?;
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            speed: AtomicU8::new(speed),
            seek: AtomicU64::new(u64::MAX),
            position: AtomicU64::new(0),
            state: AtomicU8::new(State::Playing as u8),
        });
        let theirs = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("oir-nota".into())
            .spawn(move || {
                let end = playing(&theirs, clip);
                theirs.state.store(end as u8, Ordering::Release);
            })
            .ok()?;
        Some(Self { shared, total })
    }

    pub fn set_paused(&self, on: bool) {
        self.shared.paused.store(on, Ordering::Relaxed);
    }

    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed)
    }

    pub fn set_speed(&self, tenths: u8) {
        self.shared.speed.store(tenths, Ordering::Relaxed);
    }

    /// Salta a esa parte (0–1).
    pub fn seek(&self, part: f32) {
        let at = (self.total as f64 * f64::from(part.clamp(0., 1.))) as u64;
        self.shared.position.store(at, Ordering::Relaxed);
        self.shared.seek.store(at, Ordering::Relaxed);
    }

    /// Parte reproducida (0–1) y milisegundos.
    pub fn position(&self) -> (f32, u32) {
        let at = self.shared.position.load(Ordering::Relaxed).min(self.total);
        (
            (at as f64 / self.total.max(1) as f64) as f32,
            u32::try_from(at / u64::from(SAMPLE_RATE / 1000)).unwrap_or(u32::MAX),
        )
    }

    pub fn state(&self) -> State {
        match self.shared.state.load(Ordering::Acquire) {
            0 => State::Playing,
            1 => State::Ended,
            _ => State::Failed,
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

pub(crate) enum Speaker {
    Device(Solo, Playback, Output),
    Fake(Instant, usize),
}

impl Speaker {
    pub(crate) fn open() -> Option<Self> {
        if FAKE {
            return Some(Speaker::Fake(Instant::now(), 0));
        }
        let (solo, playback) = Solo::output().ok()?;
        let output = Output::new(playback.rate, playback.channels)?;
        Some(Speaker::Device(solo, playback, output))
    }

    pub(crate) fn lost(&self) -> bool {
        matches!(self, Speaker::Device(solo, ..) if solo.lost())
    }

    /// Tramas que caben ahora.
    pub(crate) fn wanted(&self) -> usize {
        match self {
            Speaker::Device(_, playback, output) => output.wanted(playback),
            Speaker::Fake(start, sent) => {
                (start.elapsed().as_millis() as usize / 20 + 1).saturating_sub(*sent)
            }
        }
    }

    pub(crate) fn push(&mut self, frame: &StereoFrame) {
        match self {
            Speaker::Device(_, playback, output) => output.push(frame, playback),
            Speaker::Fake(_, sent) => *sent += 1,
        }
    }
}

/// El hilo del reproductor.
fn playing(shared: &Shared, mut clip: Clip) -> State {
    let mut speaker: Option<Speaker> = None;
    let mut stretch = Stretch::default();
    let mut frame = [0.; 2 * FRAME_SAMPLES];
    let mut gain = audio_prefs::output_gain();
    let mut seen = audio_prefs::generation();
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return State::Ended;
        }
        if shared.paused.load(Ordering::Relaxed) {
            // En pausa no se queda con el altavoz.
            speaker = None;
            std::thread::sleep(TICK * 2);
            continue;
        }
        let seek = shared.seek.swap(u64::MAX, Ordering::Relaxed);
        if seek != u64::MAX && clip.seek(seek) {
            stretch.restart(seek);
        }
        if audio_prefs::generation() != seen {
            seen = audio_prefs::generation();
            gain = audio_prefs::output_gain();
        }
        let speed = f64::from(shared.speed.load(Ordering::Relaxed)) / 10.;
        let out = match &mut speaker {
            Some(s) => s,
            None => match Speaker::open() {
                Some(s) => speaker.insert(s),
                None => return State::Failed,
            },
        };
        if out.lost() {
            return State::Failed;
        }
        for _ in 0..out.wanted() {
            if !stretch.frame(speed, |f| clip.frame(f), &mut frame) {
                std::thread::sleep(TAIL);
                // Un salto de última hora la reanuda.
                if shared.seek.load(Ordering::Relaxed) != u64::MAX {
                    break;
                }
                return State::Ended;
            }
            for x in &mut frame {
                *x = (*x * gain).clamp(-1., 1.);
            }
            out.push(&frame);
        }
        if shared.seek.load(Ordering::Relaxed) == u64::MAX {
            shared.position.store(stretch.position(), Ordering::Relaxed);
        }
        std::thread::sleep(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn tape(frames: usize) -> Note {
        let mut t = Tape::new().unwrap();
        for f in 0..frames {
            let pcm: MonoFrame = std::array::from_fn(|i| fake_voice(f * FRAME_SAMPLES + i));
            t.push(&pcm);
        }
        t.finish()
    }

    #[test]
    fn a_note_knows_its_length_and_wave() {
        let n = tape(100);
        assert_eq!((n.ms, n.wave.len()), (2000, 20));
        assert!(n.wave.iter().any(|&p| p > 150) && n.wave.iter().any(|&p| p < 60));
        let clip = Clip::open(n.ogg).unwrap();
        assert_eq!(clip.samples(), Some(96_000));
    }

    #[test]
    fn levels_follow_the_ear() {
        assert_eq!((level(0.), level(1.), level(2.)), (0, 255, 255));
        assert!(level(0.1) > 120 && level(0.1) < 180);
    }

    #[test]
    fn test_recording_is_bounded_without_ui() {
        let (tx, rx) = mpsc::channel();
        let _rec = record_limit(25, move |e| drop(tx.send(e))).unwrap();
        let events: Vec<_> = rx.iter().collect();
        assert!(matches!(events.last(), Some(Event::Done(note)) if note.ms == 500));
    }

    #[test]
    fn recording_finishes_or_is_dropped() {
        let (tx, rx) = mpsc::channel();
        let r = record(move |e| drop(tx.send(e))).unwrap();
        std::thread::sleep(Duration::from_millis(900));
        r.finish();
        let events: Vec<Event> = rx.iter().collect();
        assert!(matches!(events.last(), Some(Event::Done(n)) if n.ms >= 500));
        assert!(events.len() > 4);

        let (tx, rx) = mpsc::channel();
        drop(record(move |e| drop(tx.send(e))).unwrap());
        assert!(!rx.iter().any(|e| matches!(e, Event::Done(_))));
    }

    #[test]
    fn a_click_is_not_a_message() {
        let (tx, rx) = mpsc::channel();
        record(move |e| drop(tx.send(e))).unwrap().finish();
        assert!(matches!(rx.iter().last(), Some(Event::Failed(_))));
    }

    #[test]
    fn player_speeds_up_pauses_and_seeks() {
        let until = |p: &Player, limit: f32| {
            let start = Instant::now();
            while p.state() == State::Playing {
                assert!(start.elapsed().as_secs_f32() < limit, "{:?}", p.position());
                std::thread::sleep(Duration::from_millis(10));
            }
            start.elapsed().as_secs_f32()
        };
        let n = tape(100);
        let p = Player::start(Arc::clone(&n.ogg), 20).unwrap();
        let took = until(&p, 5.);
        assert!(took > 0.8, "{took}");
        assert_eq!((p.state(), p.position()), (State::Ended, (1., 2000)));

        let p = Player::start(n.ogg, 10).unwrap();
        p.set_paused(true);
        std::thread::sleep(Duration::from_millis(150));
        let before = p.position();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(p.position(), before);
        p.seek(0.9);
        p.set_paused(false);
        assert!(until(&p, 5.) < 1.5);
    }

    #[test]
    fn not_a_note() {
        assert!(Player::start(Arc::from(&b"hola"[..]), 10).is_none());
    }
}
