//! Ritmo y bandas de lo que suena, para el baile de Lily y los visuales.
//! Solo existe mientras la app lo pide, y en pausa duerme.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use lily_proto::Event;

use crate::out::Out;
use crate::output::Latency;

const SIZE: usize = 1024;
const HOP: usize = 512;
/// Trozos de memoria del ritmo: unos 8 s.
const MEMORY: usize = 384;
const BANDS: usize = 16;

/// Por donde la salida deja una copia de lo que suena, en mono.
#[derive(Default)]
pub struct Tap {
    state: Mutex<TapState>,
    wake: Condvar,
}

#[derive(Default)]
struct TapState {
    samples: Vec<f32>,
    rate: u32,
    closed: bool,
}

impl Tap {
    pub fn push(&self, mix: &[f32], rate: u32) {
        // Unos 24 kHz bastan para lo que se dibuja.
        let every = (rate / 22_050).max(1) as usize;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.rate = rate / every as u32;
        // Si nadie recoge, no se acumula: como mucho, medio segundo.
        if state.samples.len() < 16_384 {
            state.samples.extend(
                mix.chunks_exact(every * 2)
                    .map(|c| c.iter().sum::<f32>() / (every * 2) as f32),
            );
        }
        self.wake.notify_one();
    }

    pub fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closed = true;
        self.wake.notify_one();
    }
}

/// Empieza a avisar. Termina con [`Tap::close`].
pub fn listen(out: Out, latency: Latency, beat: bool, bands: bool) -> Arc<Tap> {
    let tap = Arc::new(Tap::default());
    let task = tap.clone();
    let _ = std::thread::Builder::new()
        .name("lily-ritmo".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut analyzer = Analyzer::new();
            let mut samples = Vec::new();
            loop {
                let rate = {
                    let state = task.state.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut state = task
                        .wake
                        .wait_while(state, |s| !s.closed && s.samples.is_empty())
                        .unwrap_or_else(PoisonError::into_inner);
                    if state.closed {
                        return;
                    }
                    samples.clear();
                    samples.append(&mut state.samples);
                    state.rate
                };
                analyzer.push(&samples, rate);
                if bands {
                    out.event(Event::Bands {
                        bands: analyzer.bands,
                    });
                }
                if beat {
                    let (bpm, phase) = analyzer.beat(latency.ms());
                    out.event(Event::Beat {
                        bpm,
                        phase,
                        energy: analyzer.energy,
                    });
                }
                // 10 avisos por segundo como mucho.
                std::thread::sleep(Duration::from_millis(100));
            }
        });
    tap
}

pub struct Analyzer {
    window: Vec<f32>,
    pending: Vec<f32>,
    rate: f32,
    last: Vec<f32>,
    /// Subidas de energía, una por [`HOP`].
    onsets: Vec<f32>,
    since: usize,
    /// Periodo del pulso en trozos, y su confianza.
    period: f32,
    /// Trozos desde el último golpe.
    beat_at: f32,
    pub bands: [f32; BANDS],
    pub energy: f32,
    loudest: f32,
}

impl Analyzer {
    pub fn new() -> Self {
        Self {
            window: (0..SIZE)
                .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SIZE as f32).cos())
                .collect(),
            pending: Vec::new(),
            rate: 24_000.,
            last: vec![0.; SIZE / 2],
            onsets: Vec::new(),
            since: 0,
            period: 0.,
            beat_at: 0.,
            bands: [0.; BANDS],
            energy: 0.,
            loudest: 0.05,
        }
    }

    pub fn push(&mut self, samples: &[f32], rate: u32) {
        self.rate = rate.max(8_000) as f32;
        self.pending.extend_from_slice(samples);
        let mut from = 0;
        while from + SIZE <= self.pending.len() {
            self.frame(from);
            from += HOP;
        }
        self.pending.drain(..from);
    }

    fn frame(&mut self, from: usize) {
        let mut re: Vec<f32> = self.pending[from..from + SIZE]
            .iter()
            .zip(&self.window)
            .map(|(s, w)| s * w)
            .collect();
        let mut im = vec![0.; SIZE];
        fft(&mut re, &mut im);
        let bin = self.rate / SIZE as f32;
        let mut flux = 0.;
        let mut sums = [0f32; BANDS];
        let mut counts = [0f32; BANDS];
        // De 40 Hz a 11 kHz en 16 pasos iguales al oído.
        let (low, span) = (40f32.ln(), (11_000f32 / 40.).ln());
        for k in 1..SIZE / 2 {
            let hz = k as f32 * bin;
            let level = (re[k] * re[k] + im[k] * im[k]).sqrt() * 4. / SIZE as f32;
            let log = (1. + 100. * level).ln();
            // Cada octava pesa igual: si no, los platillos tapan al bombo.
            let weight = (100. / hz).min(1.);
            flux += (log - self.last[k]).max(0.) * weight;
            self.last[k] = log;
            let band = ((hz.ln() - low) / span * BANDS as f32).floor();
            if (0. ..BANDS as f32).contains(&band) {
                sums[band as usize] += level * level;
                counts[band as usize] += 1.;
            }
        }
        for i in 0..BANDS {
            // Las bandas graves pueden caer entre dos medidas: copian a la de al lado.
            let power = if counts[i] > 0. {
                sums[i]
            } else {
                sums[..i].last().copied().unwrap_or(0.)
            };
            sums[i] = power;
            // De -60 a 0 dB, con los agudos algo realzados.
            let db = 10. * power.max(1e-9).log10() + i as f32 * 0.9;
            let value = ((db + 54.) / 54.).clamp(0., 1.);
            // Sube al momento y baja despacio.
            self.bands[i] = value.max(self.bands[i] * 0.86);
        }
        let loud = (self.pending[from..from + HOP]
            .iter()
            .map(|s| s * s)
            .sum::<f32>()
            / HOP as f32)
            .sqrt();
        self.loudest = loud.max(self.loudest * 0.9995).max(0.02);
        self.energy = (loud / self.loudest).max(self.energy * 0.9).min(1.);

        self.onsets.push(flux);
        if self.onsets.len() > MEMORY {
            self.onsets.remove(0);
        }
        self.beat_at += 1.;
        self.since += 1;
        // Con 4 s ya se puede estimar; luego se repasa cada segundo.
        if self.since >= 46 && self.onsets.len() >= 180 {
            self.since = 0;
            self.track();
        }
    }

    /// Busca el pulso que mejor explica las subidas de energía.
    fn track(&mut self) {
        let n = self.onsets.len();
        // Quita la media de alrededor: cuentan los picos, no el volumen.
        let env: Vec<f32> = (0..n)
            .map(|i| {
                let around = &self.onsets[i.saturating_sub(12)..(i + 13).min(n)];
                (self.onsets[i] - around.iter().sum::<f32>() / around.len() as f32).max(0.)
            })
            .collect();
        let total: f32 = env.iter().map(|x| x * x).sum::<f32>() / n as f32;
        if total < 1e-3 {
            self.period = 0.;
            return;
        }
        let max_lag = (self.fps() * 60. / 60. * 4.) as usize + 2;
        let auto: Vec<f32> = (0..max_lag.min(n))
            .map(|lag| {
                let sum: f32 = env[lag..].iter().zip(&env).map(|(a, b)| a * b).sum();
                sum / (n - lag) as f32 / total
            })
            .collect();
        let at = |lag: f32| {
            let i = lag as usize;
            match (auto.get(i), auto.get(i + 1)) {
                (Some(a), Some(b)) => a + (b - a) * (lag - i as f32),
                _ => 0.,
            }
        };
        let mut best = (0., 0.);
        for step in 0..=480 {
            let bpm = 60. + step as f32 * 0.25;
            let lag = self.fps() * 60. / bpm;
            // Un pulso de verdad se repite también a 2, 3 y 4 tiempos.
            let score = at(lag) + 0.7 * at(lag * 2.) + 0.4 * at(lag * 3.) + 0.4 * at(lag * 4.);
            // Entre 60 y 120, y entre 90 y 180, casi siempre se baila cerca de 120.
            let prior = (-0.5 * ((bpm / 120.).log2() / 0.7).powi(2)).exp();
            if score * prior > best.0 {
                best = (score * prior, lag);
            }
        }
        if best.0 < 0.25 {
            self.period = 0.;
            return;
        }
        let period = best.1;
        // Desfase: dónde caen los golpes, pesando más lo reciente.
        let steps = (period * 2.) as usize;
        let (mut top, mut offset) = (0., 0.);
        for s in 0..steps {
            let shift = s as f32 / 2.;
            let (mut sum, mut back, mut weight) = (0., shift, 1.);
            while back < (n - 1) as f32 && weight > 0.1 {
                let i = n as f32 - 1. - back;
                let k = i as usize;
                let next = env.get(k + 1).copied().unwrap_or(0.);
                sum += (env[k] + (next - env[k]) * (i - k as f32)) * weight;
                back += period;
                weight *= 0.88;
            }
            if sum > top {
                (top, offset) = (sum, shift);
            }
        }
        self.period = period;
        self.beat_at = offset;
    }

    fn fps(&self) -> f32 {
        self.rate / HOP as f32
    }

    /// Pulsos por minuto y fase, ya descontado lo que tarda en oírse.
    pub fn beat(&self, latency_ms: u32) -> (f32, f32) {
        if self.period <= 0. {
            return (0., 0.);
        }
        // Lo que aún no se analizó también ha pasado.
        let ahead = self.pending.len().saturating_sub(HOP) as f32 / HOP as f32;
        let late = latency_ms as f32 / 1000. * self.fps();
        let phase = (self.beat_at + ahead - late).rem_euclid(self.period) / self.period;
        (self.fps() * 60. / self.period, phase)
    }
}

/// FFT de potencias de dos, en el sitio.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (sin, cos) = (-std::f32::consts::TAU / len as f32).sin_cos();
        for start in (0..n).step_by(len) {
            let (mut wr, mut wi) = (1f32, 0f32);
            for a in start..start + len / 2 {
                let b = a + len / 2;
                let (xr, xi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                (re[b], im[b]) = (re[a] - xr, im[a] - xi);
                (re[a], im[a]) = (re[a] + xr, im[a] + xi);
                (wr, wi) = (wr * cos - wi * sin, wr * sin + wi * cos);
            }
        }
        len *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bombo en cada pulso, caja a contratiempo y un fondo de tono.
    fn song(bpm: f32, seconds: f32, rate: u32) -> Vec<f32> {
        let beat = 60. / bpm;
        let mut noise = 1u32;
        (0..(seconds * rate as f32) as usize)
            .map(|i| {
                let t = i as f32 / rate as f32;
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                let hiss = noise as f32 / u32::MAX as f32 - 0.5;
                let k = t % beat;
                let s = (t + beat / 2.) % beat;
                0.6 * (-k * 25.).exp() * (std::f32::consts::TAU * 55. * k).sin()
                    + 0.15 * (-s * 40.).exp() * hiss
                    + 0.08 * (std::f32::consts::TAU * 330. * t).sin()
            })
            .collect()
    }

    #[test]
    fn finds_the_tempo_and_the_beat() {
        for bpm in [72., 90., 100., 120., 128., 140., 174.] {
            let rate = 24_000;
            let song = song(bpm, 14., rate);
            let mut a = Analyzer::new();
            song.chunks(2_400).for_each(|c| a.push(c, rate));
            let (found, phase) = a.beat(0);
            // Doble o mitad también se baila; cualquier otra cosa es un fallo.
            let ratio = [0.5, 1., 2.]
                .into_iter()
                .find(|r| (found / (bpm * r) - 1.).abs() < 0.02);
            let ratio = ratio.unwrap_or_else(|| panic!("{bpm} → {found}"));
            let real = (song.len() as f32 / rate as f32 / (60. / (bpm * ratio))).fract();
            let off = (phase - real + 0.5).rem_euclid(1.) - 0.5;
            // A contratiempo solo puede caer si contó el doble de rápido.
            assert!(
                off.abs() < 0.16 || ratio == 0.5,
                "{bpm}: {phase} y era {real}"
            );
        }
    }

    #[test]
    fn silence_and_noise_have_no_beat() {
        let mut a = Analyzer::new();
        a.push(&vec![0.; 240_000], 24_000);
        assert_eq!(a.beat(0), (0., 0.));
        assert!(a.energy < 0.01 && a.bands.iter().all(|b| *b < 0.01));
    }

    #[test]
    fn each_note_lights_its_band() {
        for (hz, expected) in [(60., 1), (440., 6), (5_000., 13)] {
            let tone: Vec<f32> = (0..24_000)
                .map(|i| (std::f32::consts::TAU * hz * i as f32 / 24_000.).sin() * 0.5)
                .collect();
            let mut a = Analyzer::new();
            a.push(&tone, 24_000);
            let top = (0..BANDS)
                .max_by(|x, y| a.bands[*x].total_cmp(&a.bands[*y]))
                .unwrap();
            assert!(
                top.abs_diff(expected) <= 1,
                "{hz} Hz en la banda {top}: {:?}",
                a.bands
            );
        }
    }
}
