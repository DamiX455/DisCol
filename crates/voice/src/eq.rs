//! Ecualizador de voces: cinco bandas sobre tramas estéreo de 20 ms a
//! 48 kHz (filtros bicuadráticos de la guía RBJ). Plano no existe: quien
//! llama guarda `None` y no gasta nada.
//!
//! Para no recortar, lo que suben las bandas se descuenta antes: el pico de
//! la respuesta conjunta queda en 0 dB. Así solo cambia el reparto, nunca
//! empuja la voz contra el limitador de la mezcla.

use crate::{FRAME_SAMPLES, SAMPLE_RATE, StereoFrame};

/// Centro de cada banda, en Hz. La primera y la última son estanterías.
pub const CENTERS: [f32; BANDS] = [120., 300., 1_000., 3_000., 8_000.];
pub const BANDS: usize = 5;
/// Subida o bajada máxima de una banda, en dB.
pub const MAX_DB: i8 = 12;

/// Ganancia de cada banda, en dB enteros.
pub type Bands = [i8; BANDS];

/// Anchura de las bandas centrales.
const Q: f32 = 0.9;

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    /// Estado de cada canal (forma directa II traspuesta).
    z: [[f32; 2]; 2],
}

impl Biquad {
    fn new(band: usize, db: f32) -> Self {
        let a = 10f32.powf(db / 40.);
        let w = std::f32::consts::TAU * CENTERS[band] / SAMPLE_RATE as f32;
        let (sin, cos) = w.sin_cos();
        let (b, d) = if band == 0 || band == BANDS - 1 {
            // Estantería con pendiente 1; la aguda es la grave con el
            // coseno cambiado de signo.
            let s = if band == 0 { 1. } else { -1. };
            let k = 2. * a.sqrt() * sin / 2. * std::f32::consts::SQRT_2;
            (
                [
                    a * ((a + 1.) - s * (a - 1.) * cos + k),
                    s * 2. * a * ((a - 1.) - s * (a + 1.) * cos),
                    a * ((a + 1.) - s * (a - 1.) * cos - k),
                ],
                [
                    (a + 1.) + s * (a - 1.) * cos + k,
                    s * -2. * ((a - 1.) + s * (a + 1.) * cos),
                    (a + 1.) + s * (a - 1.) * cos - k,
                ],
            )
        } else {
            let alpha = sin / (2. * Q);
            (
                [1. + alpha * a, -2. * cos, 1. - alpha * a],
                [1. + alpha / a, -2. * cos, 1. - alpha / a],
            )
        };
        Self {
            b: b.map(|x| x / d[0]),
            a: [d[1] / d[0], d[2] / d[0]],
            z: [[0.; 2]; 2],
        }
    }

    fn run(&mut self, channel: usize, x: f32) -> f32 {
        let z = &mut self.z[channel];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }

    /// Módulo de la respuesta en `hz`.
    fn gain(&self, hz: f32) -> f32 {
        let w = std::f32::consts::TAU * hz / SAMPLE_RATE as f32;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2. * w).sin_cos();
        let up = (
            self.b[0] + self.b[1] * c1 + self.b[2] * c2,
            self.b[1] * s1 + self.b[2] * s2,
        );
        let down = (
            1. + self.a[0] * c1 + self.a[1] * c2,
            self.a[0] * s1 + self.a[1] * s2,
        );
        (up.0.hypot(up.1)) / (down.0.hypot(down.1)).max(1e-9)
    }
}

/// Un ecualizador con su memoria: uno por voz (o por mezcla). 250 bytes.
#[derive(Clone)]
pub struct Eq {
    bands: Bands,
    filters: [Biquad; BANDS],
    count: usize,
    trim: f32,
}

impl Eq {
    /// `None` si todo está a 0 dB: no hay nada que hacer.
    pub fn new(bands: Bands) -> Option<Self> {
        let bands = bands.map(|b| b.clamp(-MAX_DB, MAX_DB));
        let mut filters = [Biquad::default(); BANDS];
        let mut count = 0;
        for (i, &db) in bands.iter().enumerate().filter(|b| *b.1 != 0) {
            filters[count] = Biquad::new(i, f32::from(db));
            count += 1;
        }
        if count == 0 {
            return None;
        }
        let mut eq = Self {
            bands,
            filters,
            count,
            trim: 1.,
        };
        // 64 puntos de 40 Hz a 20 kHz bastan para curvas tan anchas.
        let peak = (0..64)
            .map(|i| eq.response(40. * 500f32.powf(i as f32 / 63.)))
            .fold(1f32, f32::max);
        eq.trim = 1. / peak;
        Some(eq)
    }

    pub fn bands(&self) -> Bands {
        self.bands
    }

    /// Ganancia total en `hz`, con el descuento incluido.
    pub fn response(&self, hz: f32) -> f32 {
        self.filters[..self.count]
            .iter()
            .map(|f| f.gain(hz))
            .product::<f32>()
            * self.trim
    }

    pub fn process(&mut self, pcm: &mut StereoFrame) {
        for i in 0..FRAME_SAMPLES {
            for c in 0..2 {
                let x = pcm[2 * i + c];
                let mut y = if x.is_finite() { x * self.trim } else { 0. };
                for f in &mut self.filters[..self.count] {
                    y = f.run(c, y);
                }
                pcm[2 * i + c] = y;
            }
        }
        // Las colas diminutas (subnormales) gastan mucha CPU en silencio.
        for z in self.filters[..self.count]
            .iter_mut()
            .flat_map(|f| f.z.iter_mut().flatten())
        {
            if z.abs() < 1e-15 {
                *z = 0.;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAR: Bands = [-4, -2, 1, 4, 2];

    fn db(x: f32) -> f32 {
        20. * x.log10()
    }

    /// Pico y amplitud (por su energía: a 8 kHz las muestras no caen en la
    /// cresta) de un tono de `hz` tras pasar por `eq`, ya asentado.
    fn tone(eq: &mut Eq, hz: f32, level: f32) -> (f32, f32) {
        let (mut peak, mut power) = (0f32, 0f32);
        for f in 0..20 {
            let mut pcm: StereoFrame = std::array::from_fn(|i| {
                let t = (f * FRAME_SAMPLES + i / 2) as f32 / SAMPLE_RATE as f32;
                (t * hz * std::f32::consts::TAU).sin() * level
            });
            eq.process(&mut pcm);
            if f >= 10 {
                peak = pcm.iter().fold(peak, |m, x| m.max(x.abs()));
                power += pcm.iter().map(|x| x * x).sum::<f32>();
            }
        }
        (peak, (power / (10 * FRAME_SAMPLES) as f32).sqrt())
    }

    #[test]
    fn flat_costs_nothing() {
        assert!(Eq::new([0; BANDS]).is_none());
    }

    #[test]
    fn each_band_moves_its_own_frequency() {
        for i in 0..BANDS {
            for level in [-12i8, -6, 6, 12] {
                let mut b = [0; BANDS];
                b[i] = level;
                let eq = Eq::new(b).unwrap();
                let hz = [30., 300., 1_000., 3_000., 18_000.][i];
                let far = if i < 2 { 18_000. } else { 30. };
                let moved = db(eq.response(hz)) - db(eq.response(far));
                assert!(
                    (moved - f32::from(level)).abs() < 1.2,
                    "banda {i} a {level}: {moved}"
                );
            }
        }
    }

    #[test]
    fn the_filter_does_what_its_curve_says() {
        for hz in [120., 1_000., 3_000., 8_000.] {
            let mut eq = Eq::new(CLEAR).unwrap();
            let want = eq.response(hz) * 0.5;
            let got = tone(&mut eq, hz, 0.5).1;
            assert!((got - want).abs() < 0.02, "{hz} Hz: {got} y no {want}");
        }
    }

    #[test]
    fn boosting_never_clips_a_full_tone() {
        for bands in [[12; BANDS], CLEAR, [6, 4, 0, 0, 0], [12, -12, 12, -12, 12]] {
            let mut eq = Eq::new(bands).unwrap();
            for hz in [60., 120., 300., 1_000., 3_000., 8_000., 15_000.] {
                assert!(tone(&mut eq, hz, 1.).0 <= 1.02, "{bands:?} a {hz} Hz");
            }
        }
    }

    #[test]
    fn broken_samples_do_not_stick() {
        let mut eq = Eq::new(CLEAR).unwrap();
        let mut bad = [f32::NAN; 2 * FRAME_SAMPLES];
        eq.process(&mut bad);
        assert!(bad.iter().all(|x| x.is_finite()));
        let mut quiet = [0.; 2 * FRAME_SAMPLES];
        for _ in 0..200 {
            quiet = [0.; 2 * FRAME_SAMPLES];
            eq.process(&mut quiet);
        }
        assert!(quiet.iter().all(|&x| x == 0.));
    }
}
