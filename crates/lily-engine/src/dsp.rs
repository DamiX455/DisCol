//! Efectos sobre la mezcla, en estéreo intercalado: ecualizador, graves,
//! eco, volumen y limitador. Todo cambio entra poco a poco: ni un chasquido.
//! Lo que está a cero no se calcula.

use std::f32::consts::{SQRT_2, TAU};

use lily_proto::{EQ_HZ, EQ_MAX_DB};

/// Muestras entre dos ajustes de los filtros (1,3 ms a 48 kHz).
const STEP: usize = 64;
/// dB que puede moverse un filtro en cada paso.
const SLEW: f32 = 0.4;
/// Una octava por banda.
const Q: f32 = 1.41;
const BASS_DB: f32 = 9.;

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [[f32; 2]; 2],
}

impl Biquad {
    /// Campana (guía RBJ).
    fn peak(&mut self, hz: f32, db: f32, rate: f32) {
        let a = 10f32.powf(db / 40.);
        let (sin, cos) = (TAU * hz / rate).sin_cos();
        let alpha = sin / (2. * Q);
        self.set(
            [1. + alpha * a, -2. * cos, 1. - alpha * a],
            [1. + alpha / a, -2. * cos, 1. - alpha / a],
        );
    }

    /// Estantería grave con pendiente 1.
    fn low_shelf(&mut self, hz: f32, db: f32, rate: f32) {
        let a = 10f32.powf(db / 40.);
        let (sin, cos) = (TAU * hz / rate).sin_cos();
        let k = 2. * a.sqrt() * sin / SQRT_2;
        self.set(
            [
                a * ((a + 1.) - (a - 1.) * cos + k),
                2. * a * ((a - 1.) - (a + 1.) * cos),
                a * ((a + 1.) - (a - 1.) * cos - k),
            ],
            [
                (a + 1.) + (a - 1.) * cos + k,
                -2. * ((a - 1.) + (a + 1.) * cos),
                (a + 1.) + (a - 1.) * cos - k,
            ],
        );
    }

    fn set(&mut self, b: [f32; 3], a: [f32; 3]) {
        self.b = b.map(|b| b / a[0]);
        self.a = [a[1] / a[0], a[2] / a[0]];
    }

    fn run(&mut self, block: &mut [f32]) {
        for frame in block.as_chunks_mut::<2>().0 {
            for (s, z) in frame.iter_mut().zip(&mut self.z) {
                let y = self.b[0] * *s + z[0];
                z[0] = self.b[1] * *s - self.a[0] * y + z[1];
                z[1] = self.b[2] * *s - self.a[1] * y;
                *s = y;
            }
        }
    }

    /// Un filtro callado deja números tan pequeños que frenan al procesador.
    fn settle(&mut self) {
        for z in self.z.iter_mut().flatten() {
            if z.abs() < 1e-15 {
                *z = 0.;
            }
        }
    }
}

/// Un filtro que va hacia su ganancia sin saltos.
#[derive(Clone, Copy, Default)]
struct Band {
    filter: Biquad,
    now: f32,
    goal: f32,
}

impl Band {
    fn run(&mut self, block: &mut [f32], tune: impl Fn(&mut Biquad, f32)) {
        if self.now != self.goal {
            self.now += (self.goal - self.now).clamp(-SLEW, SLEW);
            tune(&mut self.filter, self.now);
        } else if self.goal == 0. {
            // Plano: el filtro no hace nada y no se calcula.
            self.filter.z = Default::default();
            return;
        }
        self.filter.run(block);
        self.filter.settle();
    }
}

/// Lo que elige el usuario.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub eq: [f32; 10],
    pub bass: f32,
    pub reverb: f32,
    /// Ganancia final, ya con la curva del oído.
    pub volume: f32,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            eq: [0.; 10],
            bass: 0.,
            reverb: 0.,
            volume: 1.,
        }
    }
}

/// De la barra de volumen (0 a 1) a ganancia. Con el cuadrado, la mitad de
/// la barra suena más o menos a la mitad.
pub fn loudness_curve(value: f32) -> f32 {
    let v = if value.is_finite() {
        value.clamp(0., 1.)
    } else {
        0.
    };
    v * v
}

pub struct Chain {
    rate: f32,
    params: Params,
    eq: [Band; 10],
    bass: Band,
    reverb: Option<Box<Reverb>>,
    volume: f32,
    limiter: Limiter,
}

impl Chain {
    pub fn new(rate: u32, params: Params) -> Self {
        let mut chain = Self {
            rate: rate as f32,
            params: Params::default(),
            eq: Default::default(),
            bass: Band::default(),
            reverb: None,
            volume: params.volume,
            limiter: Limiter::new(rate as f32),
        };
        chain.set(params);
        chain
    }

    pub fn set(&mut self, params: Params) {
        self.params = params;
        for (band, db) in self.eq.iter_mut().zip(params.eq) {
            band.goal = if db.is_finite() {
                db.clamp(-EQ_MAX_DB, EQ_MAX_DB)
            } else {
                0.
            };
        }
        self.bass.goal = params.bass.clamp(0., 1.) * BASS_DB;
        if params.reverb > 0. && self.reverb.is_none() {
            self.reverb = Some(Box::new(Reverb::new(self.rate)));
        }
    }

    /// Lo que tarda el sonido en salir de aquí, en muestras.
    pub fn delay(&self) -> usize {
        self.limiter.line.len() / 2
    }

    pub fn run(&mut self, mix: &mut [f32]) {
        let rate = self.rate;
        for block in mix.chunks_mut(STEP * 2) {
            for (band, hz) in self.eq.iter_mut().zip(EQ_HZ) {
                // Cerca del límite de la salida, la campana se deforma.
                if hz < rate * 0.45 {
                    band.run(block, |f, db| f.peak(hz, db, rate));
                }
            }
            self.bass.run(block, |f, db| f.low_shelf(100., db, rate));
            if let Some(reverb) = &mut self.reverb
                && reverb.run(block, self.params.reverb)
            {
                // El eco ya se apagó del todo: se suelta su memoria.
                self.reverb = None;
            }
            let step = (self.params.volume - self.volume) / 4.;
            for (i, frame) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let gain = self.volume + step * (i + 1) as f32 / STEP as f32;
                frame[0] *= gain;
                frame[1] *= gain;
            }
            self.volume += step * (block.len() / 2) as f32 / STEP as f32;
            if (self.volume - self.params.volume).abs() < 1e-5 {
                self.volume = self.params.volume;
            }
            self.limiter.run(block);
        }
    }
}

/// Baja el volumen justo antes de un pico, para que nada recorte.
struct Limiter {
    line: Vec<f32>,
    /// Ganancia que pide cada muestra que está en `line`.
    asks: Vec<f32>,
    at: usize,
    gain: f32,
    release: f32,
}

const CEILING: f32 = 0.98;

impl Limiter {
    fn new(rate: f32) -> Self {
        let frames = (rate * 0.004) as usize;
        Self {
            line: vec![0.; frames * 2],
            asks: vec![1.; frames],
            at: 0,
            gain: 1.,
            release: 1. - (-1. / (rate * 0.12)).exp(),
        }
    }

    fn run(&mut self, block: &mut [f32]) {
        let frames = self.asks.len();
        // Lo que falta por llegar al pico más cercano marca la bajada.
        let mut lowest = self.asks.iter().copied().fold(1., f32::min);
        for frame in block.as_chunks_mut::<2>().0 {
            let peak = frame[0].abs().max(frame[1].abs());
            let ask = if peak > CEILING { CEILING / peak } else { 1. };
            let old = std::mem::replace(&mut self.asks[self.at], ask);
            lowest = if ask <= lowest {
                ask
            } else if old <= lowest {
                self.asks.iter().copied().fold(1., f32::min)
            } else {
                lowest
            };
            if lowest < self.gain {
                // Llega abajo cuando el pico sale de la línea.
                self.gain -= (self.gain - lowest) * (8. / frames as f32).min(1.);
            } else {
                self.gain += (lowest - self.gain) * self.release;
            }
            let out = &mut self.line[self.at * 2..self.at * 2 + 2];
            let (l, r) = (out[0], out[1]);
            out.copy_from_slice(frame);
            frame[0] = (l * self.gain).clamp(-1., 1.);
            frame[1] = (r * self.gain).clamp(-1., 1.);
            self.at = (self.at + 1) % frames;
        }
    }
}

/// Eco de sala: ocho retardos con pérdidas y cuatro difusores por canal,
/// según el esquema clásico de Schroeder y Moorer.
struct Reverb {
    combs: [[Comb; 8]; 2],
    diffusers: [[Delay; 4]; 2],
    wet: f32,
    /// Muestras seguidas en silencio con el eco apagado.
    quiet: u32,
}

struct Delay {
    data: Vec<f32>,
    at: usize,
}

struct Comb {
    delay: Delay,
    low: f32,
}

impl Delay {
    fn new(seconds: f32, rate: f32) -> Self {
        Self {
            data: vec![0.; ((seconds * rate) as usize).max(1)],
            at: 0,
        }
    }

    fn swap(&mut self, value: f32) {
        self.data[self.at] = if value.abs() < 1e-15 { 0. } else { value };
        self.at = (self.at + 1) % self.data.len();
    }
}

impl Reverb {
    fn new(rate: f32) -> Self {
        // Tiempos primos entre sí, en ms, para que no se oiga un tono.
        const COMBS: [f32; 8] = [25.3, 26.9, 29.0, 30.7, 32.2, 33.8, 35.3, 36.7];
        const DIFFUSERS: [f32; 4] = [12.6, 10.0, 7.7, 5.1];
        // El canal derecho va un poco más largo: así suena ancho.
        let side = |extra: f32| {
            (
                COMBS.map(|ms| Comb {
                    delay: Delay::new((ms + extra) / 1000., rate),
                    low: 0.,
                }),
                DIFFUSERS.map(|ms| Delay::new((ms + extra) / 1000., rate)),
            )
        };
        let ((a, c), (b, d)) = (side(0.), side(0.52));
        Self {
            combs: [a, b],
            diffusers: [c, d],
            wet: 0.,
            quiet: 0,
        }
    }

    /// `true` cuando ya no queda nada que oír.
    fn run(&mut self, block: &mut [f32], amount: f32) -> bool {
        let goal = amount.clamp(0., 1.) * 0.5;
        let step = (goal - self.wet) / 8.;
        let frames = (block.len() / 2) as f32;
        let mut loud = 0f32;
        for (i, frame) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let input = (frame[0] + frame[1]) * 0.03;
            let wet = self.wet + step * i as f32 / frames;
            for ((out, combs), diffusers) in frame
                .iter_mut()
                .zip(&mut self.combs)
                .zip(&mut self.diffusers)
            {
                let mut sum = 0.;
                for comb in combs {
                    let value = comb.delay.data[comb.delay.at];
                    comb.low = value * 0.75 + comb.low * 0.25;
                    comb.delay.swap(input + comb.low * 0.86);
                    sum += value;
                }
                for delay in diffusers {
                    let value = delay.data[delay.at];
                    delay.swap(sum + value * 0.5);
                    sum = value - sum;
                }
                loud = loud.max(sum.abs());
                *out = *out * (1. - wet * 0.4) + sum * wet * 2.;
            }
        }
        self.wet += step;
        if (self.wet - goal).abs() < 1e-5 {
            self.wet = goal;
        }
        self.quiet = if goal == 0. && self.wet == 0. {
            self.quiet + 1
        } else {
            0
        };
        self.quiet > 4 && (loud < 1e-4 || self.quiet > 4000)
    }
}

/// Volumen percibido de una canción (como mide la norma BS.1770): sirve para
/// que todas suenen parecido.
pub struct Loudness {
    filters: [Biquad; 2],
    block: Vec<f32>,
    size: usize,
    sum: f64,
    count: u32,
}

impl Loudness {
    /// A dónde se lleva cada canción, en LUFS.
    const GOAL: f32 = -15.;

    pub fn new(rate: u32) -> Self {
        let rate = rate as f32;
        // Realce de agudos y corte de graves de la norma, a cualquier frecuencia.
        let mut shelf = Biquad::default();
        let (db, hz, q) = (3.999_844f32, 1_681.974_5f32, 0.707_175_24f32);
        let k = (std::f32::consts::PI * hz / rate).tan();
        let (vh, vb) = (
            10f32.powf(db / 20.),
            10f32.powf(db / 20.).powf(0.499_666_77),
        );
        shelf.set(
            [
                vh + vb * k / q + k * k,
                2. * (k * k - vh),
                vh - vb * k / q + k * k,
            ],
            [1. + k / q + k * k, 2. * (k * k - 1.), 1. - k / q + k * k],
        );
        let mut high = Biquad::default();
        let (hz, q) = (38.135_47f32, 0.500_327_05f32);
        let k = (std::f32::consts::PI * hz / rate).tan();
        let a0 = 1. + k / q + k * k;
        high.set(
            [a0, -2. * a0, a0],
            [a0, 2. * (k * k - 1.), 1. - k / q + k * k],
        );
        Self {
            filters: [shelf, high],
            block: Vec::new(),
            size: (rate * 0.1) as usize * 2,
            sum: 0.,
            count: 0,
        }
    }

    pub fn push(&mut self, mut audio: &[f32]) {
        while !audio.is_empty() {
            let n = (self.size - self.block.len()).min(audio.len());
            self.block.extend_from_slice(&audio[..n]);
            audio = &audio[n..];
            if self.block.len() == self.size {
                for filter in &mut self.filters {
                    filter.run(&mut self.block);
                    filter.settle();
                }
                let power = self.block.iter().map(|s| f64::from(s * s)).sum::<f64>()
                    / (self.size / 2) as f64;
                self.block.clear();
                // Ni los silencios ni los trozos muy flojos cuentan.
                let floor = if self.count > 0 {
                    self.sum / f64::from(self.count) * 0.1
                } else {
                    0.
                };
                if lufs(power) > -70. && power > floor {
                    self.sum += power;
                    self.count += 1;
                }
            }
        }
    }

    /// Lo medido hasta ahora; `None` si aún es poco.
    pub fn lufs(&self) -> Option<f32> {
        (self.count >= 4).then(|| lufs(self.sum / f64::from(self.count)))
    }

    /// Lo que hay que subir o bajar una canción de `lufs`.
    pub fn gain_db(lufs: f32) -> f32 {
        (Self::GOAL - lufs).clamp(-15., 6.)
    }
}

fn lufs(power: f64) -> f32 {
    (-0.691 + 10. * power.max(1e-12).log10()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, level: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| [(TAU * hz * i as f32 / 48_000.).sin() * level; 2])
            .collect()
    }
    fn peak(s: &[f32]) -> f32 {
        s.iter().fold(0., |m, x| m.max(x.abs()))
    }
    fn jump(s: &[f32]) -> f32 {
        s.windows(3).fold(0., |m, w| m.max((w[2] - w[0]).abs()))
    }

    #[test]
    fn flat_changes_nothing_but_the_delay() {
        let input = tone(440., 0.5, 9600);
        let mut chain = Chain::new(48_000, Params::default());
        let mut out = input.clone();
        out.chunks_mut(960).for_each(|c| chain.run(c));
        let d = chain.delay() * 2;
        for (a, b) in input.iter().zip(&out[d..]) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    #[test]
    fn each_band_raises_its_own_note() {
        for (i, hz) in EQ_HZ.iter().enumerate() {
            let mut eq = [0.; 10];
            eq[i] = 6.;
            let mut chain = Chain::new(
                48_000,
                Params {
                    eq,
                    ..Default::default()
                },
            );
            let mut out = tone(*hz, 0.1, 96_000);
            chain.run(&mut out);
            let power = out[96_000..].iter().map(|s| s * s).sum::<f32>() / 96_000.;
            let db = 10. * (power / 0.005).log10();
            assert!((db - 6.).abs() < 0.3, "{hz} Hz: {db} dB");
        }
    }

    #[test]
    fn nothing_clips_even_with_everything_up() {
        let params = Params {
            eq: [12.; 10],
            bass: 1.,
            reverb: 1.,
            volume: 1.,
        };
        let mut chain = Chain::new(48_000, params);
        let mut out = tone(60., 0.9, 48_000);
        for (i, s) in out.iter_mut().enumerate() {
            *s += if i % 9600 < 200 { 0.9 } else { 0. };
        }
        out.chunks_mut(960).for_each(|c| chain.run(c));
        assert!(peak(&out) <= 1.);
        assert!(peak(&out[20_000..]) > 0.8);
    }

    #[test]
    fn changes_do_not_click() {
        let mut chain = Chain::new(48_000, Params::default());
        let mut out = tone(200., 0.3, 48_000);
        let still = jump(&out);
        for (i, block) in out.chunks_mut(960).enumerate() {
            match i {
                10 => chain.set(Params {
                    volume: 0.1,
                    ..Default::default()
                }),
                20 => chain.set(Params {
                    eq: [-12.; 10],
                    bass: 1.,
                    reverb: 0.8,
                    volume: 1.,
                }),
                30 => chain.set(Params {
                    reverb: 0.8,
                    ..Default::default()
                }),
                40 => chain.set(Params::default()),
                _ => {}
            }
            chain.run(block);
        }
        // El salto entre muestras no pasa mucho del que ya tiene el tono más fuerte.
        assert!(jump(&out) < still * 3., "{} {}", jump(&out), still);
    }

    #[test]
    fn echo_lingers_and_then_frees_itself() {
        let mut chain = Chain::new(
            48_000,
            Params {
                reverb: 0.8,
                ..Default::default()
            },
        );
        let mut hit = tone(500., 0.8, 4800);
        chain.run(&mut hit);
        let mut tail = vec![0.; 9600];
        chain.run(&mut tail);
        assert!(peak(&tail[2000..]) > 0.005);
        chain.set(Params::default());
        for _ in 0..200 {
            chain.run(&mut vec![0.; 9600]);
        }
        assert!(chain.reverb.is_none());
    }

    #[test]
    fn loudness_matches_the_reference_tone() {
        // Un tono de 997 Hz a -20 dBFS en los dos canales mide -20 LUFS.
        for rate in [44_100, 48_000, 96_000] {
            let mut meter = Loudness::new(rate);
            let level = 10f32.powf(-20. / 20.);
            let tone: Vec<f32> = (0..rate * 3)
                .flat_map(|i| [(TAU * 997. * i as f32 / rate as f32).sin() * level; 2])
                .collect();
            meter.push(&tone);
            let lufs = meter.lufs().unwrap();
            assert!((lufs + 20.).abs() < 0.3, "{rate}: {lufs}");
            assert!((Loudness::gain_db(lufs) - 5.).abs() < 0.3);
        }
        let mut quiet = Loudness::new(48_000);
        quiet.push(&vec![0.; 96_000]);
        assert_eq!(quiet.lufs(), None);
    }

    #[test]
    fn volume_bar() {
        assert_eq!(loudness_curve(0.), 0.);
        assert_eq!(loudness_curve(1.), 1.);
        assert_eq!(loudness_curve(f32::NAN), 0.);
        assert_eq!(loudness_curve(7.), 1.);
    }
}
