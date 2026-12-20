//! Sonidos cortos de la llamada (silenciar, ensordecer, entrar, salir…),
//! sintetizados al vuelo: sin muestras guardadas, sin reservar memoria.
//!
//! Cada sonido es una secuencia de dos o tres notas de una escala
//! pentatónica, con timbre de marimba suave (fundamental más dos armónicos
//! débiles), ataque de 4 ms y caída exponencial. Subir de tono significa
//! «encendido» (activar el micrófono, dejar de ensordecer, entrar) y bajar,
//! «apagado». Se suman a la mezcla de 20 ms que ya va a los altavoces:
//! nunca abren un dispositivo propio.

use crate::{FRAME_SAMPLES, SAMPLE_RATE, StereoFrame};

/// Un sonido de la llamada.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    Mute,
    Unmute,
    Deafen,
    Undeafen,
    /// Entramos en la llamada.
    Join,
    /// Salimos (cabe entero en el anillo de 200 ms de los altavoces).
    Leave,
    /// Otra persona entra en nuestro canal.
    PeerJoin,
    /// Otra persona sale.
    PeerLeave,
    /// Uno de [`CHIMES`]: avisos y entradas a elegir. Por índice; uno que no
    /// existe suena como el primero.
    Chime(u8),
}

/// Sonidos de fábrica para avisos y entradas: nombre y notas.
pub struct Chime {
    pub name: &'static str,
    notes: &'static [Note],
    /// Nivel del segundo y del tercer armónico: el timbre.
    tone: [f32; 2],
}

const MARIMBA: [f32; 2] = [0.28, 0.08];

const fn chime(name: &'static str, notes: &'static [Note], tone: [f32; 2]) -> Chime {
    Chime { name, notes, tone }
}

/// El orden es el que se guarda en disco: añadir solo al final.
pub static CHIMES: [Chime; 10] = [
    chime(
        "Campanita",
        &[n(E6, 90, 0.8), n(C6, 320, 0.9)],
        [0.05, 0.22],
    ),
    chime("Gota", &[n(G5, 45, 0.9), n(D6, 130, 0.8)], [0.02, 0.]),
    chime(
        "Marimba",
        &[n(C5, 90, 1.), n(G5, 90, 0.9), n(E5, 220, 0.9)],
        MARIMBA,
    ),
    chime("Cristal", &[n(A5, 70, 0.7), n(E6, 380, 0.7)], [0., 0.35]),
    chime(
        "Arpa",
        &[
            n(C5, 70, 0.8),
            n(E5, 70, 0.8),
            n(G5, 70, 0.85),
            n(C6, 300, 0.9),
        ],
        [0.35, 0.12],
    ),
    chime(
        "Burbujas",
        &[n(D5, 50, 0.9), n(A5, 50, 0.8), n(D6, 120, 0.7)],
        [0.02, 0.],
    ),
    chime(
        "Timbre suave",
        &[n(G5, 220, 0.8), n(E5, 320, 0.9)],
        [0.12, 0.05],
    ),
    chime("Madera", &[n(C5, 60, 1.), n(C5, 110, 0.8)], [0.5, 0.3]),
    chime(
        "Amanecer",
        &[
            n(G4, 120, 0.9),
            n(C5, 120, 0.9),
            n(E5, 120, 0.85),
            n(G5, 360, 0.8),
        ],
        [0.18, 0.04],
    ),
    chime("Toque grave", &[n(G4, 90, 1.), n(C4, 240, 1.)], [0.3, 0.1]),
];

/// Una nota: frecuencia en Hz, duración en ms y nivel relativo.
#[derive(Clone, Copy)]
struct Note {
    freq: f32,
    ms: u16,
    level: f32,
}

const fn n(freq: f32, ms: u16, level: f32) -> Note {
    Note { freq, ms, level }
}

// Pentatónica de Do: Do5, Re5, Mi5, Sol5, La5 y Do6.
const C4: f32 = 261.63;
const G4: f32 = 392.;
const C5: f32 = 523.25;
const D5: f32 = 587.33;
const E5: f32 = 659.26;
const G5: f32 = 783.99;
const A5: f32 = 880.;
const C6: f32 = 1046.5;
const D6: f32 = 1174.66;
const E6: f32 = 1318.51;

const UNMUTE: [Note; 2] = [n(E5, 70, 0.9), n(A5, 110, 1.)];
const MUTE: [Note; 2] = [n(A5, 70, 1.), n(E5, 110, 0.9)];
const UNDEAFEN: [Note; 3] = [n(C5, 60, 0.85), n(E5, 60, 0.9), n(G5, 110, 1.)];
const DEAFEN: [Note; 3] = [n(G5, 60, 1.), n(E5, 60, 0.9), n(C5, 110, 0.85)];
const JOIN: [Note; 2] = [n(G5, 80, 0.9), n(C6, 160, 1.)];
const LEAVE: [Note; 2] = [n(C6, 60, 0.9), n(G5, 90, 0.85)];
const PEER_JOIN: [Note; 2] = [n(D5, 60, 0.6), n(A5, 110, 0.65)];
const PEER_LEAVE: [Note; 2] = [n(A5, 60, 0.65), n(D5, 110, 0.6)];

impl Cue {
    fn notes(self) -> &'static [Note] {
        match self {
            Cue::Unmute => &UNMUTE,
            Cue::Mute => &MUTE,
            Cue::Undeafen => &UNDEAFEN,
            Cue::Deafen => &DEAFEN,
            Cue::Join => &JOIN,
            Cue::Leave => &LEAVE,
            Cue::PeerJoin => &PEER_JOIN,
            Cue::PeerLeave => &PEER_LEAVE,
            Cue::Chime(i) => chime_of(i).notes,
        }
    }

    fn tone(self) -> [f32; 2] {
        match self {
            Cue::Chime(i) => chime_of(i).tone,
            _ => MARIMBA,
        }
    }

    /// Duración total en milisegundos.
    pub fn millis(self) -> u32 {
        self.notes().iter().map(|n| u32::from(n.ms)).sum()
    }
}

fn chime_of(i: u8) -> &'static Chime {
    CHIMES.get(usize::from(i)).unwrap_or(&CHIMES[0])
}

/// Amplitud de pico de un sonido al 100 %: unos -12 dBFS, por debajo de la voz.
const PEAK: f32 = 0.22;
/// Ataque y cola de cada nota, en muestras (4 ms y 6 ms).
const ATTACK: u32 = SAMPLE_RATE / 250;
const RELEASE: u32 = SAMPLE_RATE * 6 / 1000;

/// Reproduce un sonido de la llamada trama a trama. Pesa unos bytes.
#[derive(Default)]
pub struct CuePlayer {
    cue: Option<Cue>,
    note: usize,
    /// Muestra dentro de la nota actual.
    t: u32,
    phase: f32,
    /// Caída de la envolvente actual y el factor por muestra.
    env: f32,
    decay: f32,
}

impl CuePlayer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Empieza `cue` (corta el que sonara).
    pub fn play(&mut self, cue: Cue) {
        self.cue = Some(cue);
        self.note = 0;
        self.start_note();
    }

    /// Si queda algo por sonar.
    pub fn playing(&self) -> bool {
        self.cue.is_some()
    }

    /// Lo que queda por sonar, en milisegundos.
    pub fn remaining_ms(&self) -> u32 {
        let Some(cue) = self.cue else {
            return 0;
        };
        let notes = cue.notes();
        let rest: u32 = notes[self.note..].iter().map(|n| u32::from(n.ms)).sum();
        rest.saturating_sub(self.t * 1000 / SAMPLE_RATE)
    }

    /// Para en seco (p. ej. sin altavoces).
    pub fn stop(&mut self) {
        self.cue = None;
    }

    fn start_note(&mut self) {
        self.t = 0;
        self.phase = 0.;
        self.env = 1.;
        if let Some(note) = self.cue.and_then(|c| c.notes().get(self.note)) {
            // La envolvente cae a 1/e en un tercio de la nota.
            let len = note_len(note) as f32;
            self.decay = (-3. / len).exp();
        }
    }

    /// Suma las próximas 20 ms a `mix` (estéreo intercalado), con
    /// `volume` de 0 a 1. Devuelve si sigue sonando.
    pub fn mix_into(&mut self, mix: &mut StereoFrame, volume: f32) -> bool {
        let volume = if volume.is_finite() {
            volume.clamp(0., 1.)
        } else {
            0.
        };
        for i in 0..FRAME_SAMPLES {
            let Some(cue) = self.cue else {
                break;
            };
            let notes = cue.notes();
            let note = notes[self.note];
            let len = note_len(&note);
            let x = self.sample(&note, len, cue.tone()) * volume;
            mix[2 * i] = (mix[2 * i] + x).clamp(-1., 1.);
            mix[2 * i + 1] = (mix[2 * i + 1] + x).clamp(-1., 1.);
            self.t += 1;
            if self.t >= len {
                self.note += 1;
                if self.note >= notes.len() {
                    self.cue = None;
                } else {
                    self.start_note();
                }
            }
        }
        self.playing()
    }

    fn sample(&mut self, note: &Note, len: u32, [second, third]: [f32; 2]) -> f32 {
        let attack = (self.t as f32 / ATTACK as f32).min(1.);
        let release = (len.saturating_sub(self.t) as f32 / RELEASE as f32).min(1.);
        let p = self.phase;
        let tone = p.sin() + second * (2. * p).sin() + third * (3. * p).sin();
        let x = PEAK / (1. + second + third) * note.level * self.env * attack * release * tone;
        self.phase += std::f32::consts::TAU * note.freq / SAMPLE_RATE as f32;
        if self.phase > std::f32::consts::TAU {
            self.phase -= std::f32::consts::TAU;
        }
        self.env *= self.decay;
        x
    }
}

fn note_len(note: &Note) -> u32 {
    SAMPLE_RATE / 1000 * u32::from(note.ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Cue; 8] = [
        Cue::Mute,
        Cue::Unmute,
        Cue::Deafen,
        Cue::Undeafen,
        Cue::Join,
        Cue::Leave,
        Cue::PeerJoin,
        Cue::PeerLeave,
    ];

    /// El sonido entero, en mono (canal izquierdo).
    fn render(cue: Cue, volume: f32) -> Vec<f32> {
        let mut p = CuePlayer::new();
        p.play(cue);
        let mut out = Vec::new();
        let mut frames = 0;
        loop {
            let mut mix = [0.; 2 * FRAME_SAMPLES];
            let more = p.mix_into(&mut mix, volume);
            out.extend(mix.iter().step_by(2));
            frames += 1;
            assert!(frames < 100, "no termina");
            if !more {
                break;
            }
        }
        out
    }

    /// Frecuencia media por cruces por cero de un tramo.
    fn pitch(x: &[f32]) -> f32 {
        let crossings = x.windows(2).filter(|w| w[0] < 0. && w[1] >= 0.).count();
        crossings as f32 * SAMPLE_RATE as f32 / x.len() as f32
    }

    #[test]
    fn every_cue_is_short_quiet_and_click_free() {
        for cue in ALL {
            let x = render(cue, 1.);
            let ms = x.len() as u32 * 1000 / SAMPLE_RATE;
            assert!(ms <= 260, "{cue:?} dura {ms} ms");
            assert!(ms >= cue.millis(), "{cue:?} se corta");
            let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(peak > 0.05 && peak <= PEAK, "{cue:?} pico {peak}");
            // Sin clics: ningún salto mayor que el de un seno de 1 kHz a pico.
            let jump = x.windows(2).fold(0f32, |m, w| m.max((w[1] - w[0]).abs()));
            assert!(jump < 0.05, "{cue:?} salto {jump}");
            // Empieza y acaba en silencio.
            assert!(x[0].abs() < 1e-3 && x.last().unwrap().abs() < 0.01);
        }
    }

    #[test]
    fn every_chime_is_pleasant_and_different() {
        let mut seen: Vec<Vec<f32>> = Vec::new();
        for i in 0..CHIMES.len() as u8 {
            let x = render(Cue::Chime(i), 1.);
            let name = CHIMES[usize::from(i)].name;
            assert!(Cue::Chime(i).millis() <= 800, "{name} es largo");
            let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(peak > 0.08 && peak <= PEAK, "{name} pico {peak}");
            let jump = x.windows(2).fold(0f32, |m, w| m.max((w[1] - w[0]).abs()));
            assert!(jump < 0.06, "{name} salto {jump}");
            assert!(x[0].abs() < 1e-3 && x.last().unwrap().abs() < 0.01);
            assert!(!seen.contains(&x), "{name} repetido");
            seen.push(x);
        }
        // Un índice de una versión más nueva suena como el primero.
        assert_eq!(render(Cue::Chime(250), 1.), seen[0]);
    }

    #[test]
    fn on_goes_up_and_off_goes_down() {
        for (on, off) in [
            (Cue::Unmute, Cue::Mute),
            (Cue::Undeafen, Cue::Deafen),
            (Cue::Join, Cue::Leave),
            (Cue::PeerJoin, Cue::PeerLeave),
        ] {
            let up = render(on, 1.);
            let down = render(off, 1.);
            let half = |x: &[f32]| -> (f32, f32) {
                let q = x.len() / 4;
                (pitch(&x[..q]), pitch(&x[x.len() - 2 * q..x.len() - q]))
            };
            let (a, b) = half(&up);
            assert!(b > a * 1.1, "{on:?}: {a} → {b}");
            let (a, b) = half(&down);
            assert!(b < a / 1.1, "{off:?}: {a} → {b}");
        }
    }

    #[test]
    fn volume_scales_and_zero_is_silent() {
        let full = render(Cue::Mute, 1.);
        let half = render(Cue::Mute, 0.5);
        for (a, b) in full.iter().zip(&half) {
            assert!((a * 0.5 - b).abs() < 1e-6);
        }
        assert!(render(Cue::Mute, 0.).iter().all(|&v| v == 0.));
        assert!(render(Cue::Mute, f32::NAN).iter().all(|&v| v == 0.));
    }

    #[test]
    fn adds_on_top_of_the_mix_and_clamps() {
        let mut p = CuePlayer::new();
        p.play(Cue::Join);
        let mut mix = [0.95; 2 * FRAME_SAMPLES];
        p.mix_into(&mut mix, 1.);
        assert!(mix.iter().all(|v| (-1. ..=1.).contains(v)));
        assert!(mix.iter().any(|&v| v != 0.95));
    }

    #[test]
    fn remaining_and_restart() {
        let mut p = CuePlayer::new();
        assert!(!p.playing());
        assert_eq!(p.remaining_ms(), 0);
        p.play(Cue::Leave);
        assert_eq!(p.remaining_ms(), Cue::Leave.millis());
        let mut mix = [0.; 2 * FRAME_SAMPLES];
        p.mix_into(&mut mix, 1.);
        assert_eq!(p.remaining_ms(), Cue::Leave.millis() - 20);
        p.play(Cue::Join);
        assert_eq!(p.remaining_ms(), Cue::Join.millis());
        p.stop();
        assert!(!p.playing());
        // Sin sonido no toca la mezcla.
        let mut mix = [0.25; 2 * FRAME_SAMPLES];
        assert!(!p.mix_into(&mut mix, 1.));
        assert!(mix.iter().all(|&v| v == 0.25));
    }
}
