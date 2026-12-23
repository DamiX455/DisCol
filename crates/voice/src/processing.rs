//! Procesamiento mono a 48 kHz, por tramas de 20 ms. Sin asignaciones
//! después de crear el historial de la llamada.
use crate::{FRAME_SAMPLES as N, MonoFrame, StereoFrame};

const MAX_DELAY: usize = 12 * N; // cola de salida, dispositivo y propagación
const TAPS: usize = 48;

pub struct Echo {
    history: Vec<f32>,
    delay: Option<usize>,
    coherence: f32,
    taps: [f32; TAPS],
    search_in: u8,
    silent_frames: u8,
}

impl Default for Echo {
    fn default() -> Self {
        Self {
            history: vec![0.; MAX_DELAY + N + TAPS],
            delay: None,
            coherence: 0.,
            taps: [0.; TAPS],
            search_in: 0,
            silent_frames: 13,
        }
    }
}

impl Echo {
    /// Mezcla final (incluidos volumen, sonidos y directo), antes del
    /// remuestreo del dispositivo. La búsqueda incluye la cola de salida.
    pub fn reference(&mut self, mix: &StereoFrame) {
        self.history.copy_within(N.., 0);
        let tail = &mut self.history[MAX_DELAY + TAPS..];
        let mut peak = 0f32;
        for (x, pair) in tail.iter_mut().zip(mix.as_chunks::<2>().0) {
            *x = (pair[0] + pair[1]) * 0.5;
            peak = peak.max(x.abs());
        }
        self.silent_frames = if peak < 0.0005 {
            self.silent_frames.saturating_add(1)
        } else {
            0
        };
    }

    fn window(&self, delay: usize) -> &[f32] {
        let start = MAX_DELAY + TAPS - delay;
        &self.history[start..start + N]
    }

    // Búsqueda dispersa; la aceptación siempre usa las 960 muestras.
    fn search(&self, mic: &MonoFrame) -> usize {
        let mut best = (0., 0);
        for delay in 0..=MAX_DELAY {
            let x = self.window(delay);
            let (mut dot, mut energy) = (0., 0.00001);
            for i in (0..N).step_by(19) {
                dot += x[i] * mic[i];
                energy += x[i] * x[i];
            }
            let score = dot * dot / energy;
            if score > best.0 {
                best = (score, delay);
            }
        }
        best.1
    }

    /// Correlación normalizada al cuadrado y ganancia del camino directo.
    fn fit(&self, mic: &MonoFrame, power: f32, delay: usize) -> (f32, f32) {
        let (mut dot, mut energy) = (0., 0.000001);
        for (&x, &y) in self.window(delay).iter().zip(mic) {
            dot += x * y;
            energy += x * x;
        }
        (dot * dot / (energy * power), dot / energy)
    }

    pub fn cancel(&mut self, mic: &mut MonoFrame) {
        let power = mic.iter().map(|x| x * x).sum::<f32>();
        if self.silent_frames > 12 || power < 0.00001 {
            self.search_in = 0;
            return;
        }
        let mut delay = self.delay.unwrap_or(0);
        let mut fit = self.fit(mic, power, delay);
        if self.delay.is_some() && fit.0 < 0.85 {
            // Una lectura de la cola puede incluir dos tramas juntas.
            let previous = delay;
            for d in [previous.saturating_sub(N), (previous + N).min(MAX_DELAY)] {
                let next = self.fit(mic, power, d);
                if next.0 > fit.0 {
                    fit = next;
                    delay = d;
                }
            }
            // Los relojes de entrada y salida pueden derivar unas muestras.
            for d in delay.saturating_sub(4)..=(delay + 4).min(MAX_DELAY) {
                let next = self.fit(mic, power, d);
                if next.0 > fit.0 {
                    fit = next;
                    delay = d;
                }
            }
        }
        if self.search_in == 0 && fit.0 < 0.6 {
            let d = self.search(mic);
            let next = self.fit(mic, power, d);
            if next.0 > fit.0 {
                fit = next;
                delay = d;
            }
            self.search_in = 6;
        }
        self.search_in = self.search_in.saturating_sub(1);
        // Doble habla: congelar los coeficientes. Solo se resta un eco
        // previamente aprendido si sigue explicando parte de la señal.
        // Tras converger, una caída incluso moderada de la correlación
        // puede ser una segunda voz más baja que la de los altavoces.
        let aligned = self.delay == Some(delay);
        let adapt =
            fit.0 >= 0.60 && fit.1.abs() <= 2. && (!aligned || fit.0 >= self.coherence - 0.06);
        self.coherence = if !aligned && adapt {
            fit.0
        } else {
            (self.coherence * 0.996).max(if adapt { fit.0 } else { 0. })
        };
        if !adapt {
            let Some(known) = self.delay else { return };
            delay = known;
            if self.fit(mic, power, delay).0 < 0.04 {
                return;
            }
        } else if self.delay != Some(delay) {
            self.taps.fill(0.);
            self.taps[TAPS - 1] = fit.1;
            self.delay = Some(delay);
        }
        let mut residual = [0.; N];
        let mut remaining = 0.;
        for (i, (&y, out)) in mic.iter().zip(&mut residual).enumerate() {
            let start = MAX_DELAY - delay + i + 1;
            let x = &self.history[start..start + TAPS];
            let prediction = x.iter().zip(&self.taps).map(|(x, w)| x * w).sum::<f32>();
            *out = y - prediction;
            remaining += *out * *out;
            if adapt {
                // NLMS con regularización en tramos de baja energía.
                let norm = 0.0001 + x.iter().map(|x| x * x).sum::<f32>();
                let step = 0.15 * *out / norm;
                for (w, x) in self.taps.iter_mut().zip(x) {
                    *w += step * x;
                }
            }
        }
        if remaining < power * 0.98 {
            *mic = residual;
        }
    }
}

pub struct Gain {
    gain: f32,
    limiter: f32,
    speech: u8,
}

impl Default for Gain {
    fn default() -> Self {
        Self {
            gain: 1.,
            limiter: 1.,
            speech: 0,
        }
    }
}

impl Gain {
    /// Después del filtro de ruido. El VAD de transmisión sigue usando la
    /// señal sin ganancia, para no abrir la puerta con el ruido amplificado.
    pub fn apply(&mut self, frame: &mut MonoFrame, threshold: f32) {
        let rms = (frame.iter().map(|x| x * x).sum::<f32>() / N as f32).sqrt();
        // No elevar el soplido de banda ancha, incluso si el usuario ha
        // bajado mucho el umbral de transmisión. Se conserva la atenuación
        // de entradas fuertes y el limitador se aplica siempre.
        let loud = rms > threshold.max(0.006)
            && (rms >= 0.1
                || frame.windows(2).map(|s| s[0] * s[1]).sum::<f32>()
                    > 0.45 * rms * rms * N as f32);
        self.speech = if loud {
            self.speech.saturating_add(1)
        } else {
            0
        };
        let before = self.gain;
        if self.speech >= 3 {
            let target = (0.1 / rms).clamp(0.125, 6.);
            let rate = if target < before { 0.16 } else { 0.03 };
            if (target - before).abs() > before * 0.06 {
                self.gain += rate * (target - before);
            }
        }
        // En pausas no se amplifica el fondo ni se olvida la ganancia
        // aprendida. Ataque inmediato del limitador, recuperación gradual.
        let ceiling = if loud { 6. } else { 1. };
        for (i, x) in frame.iter_mut().enumerate() {
            let gain = before + (self.gain - before) * (i + 1) as f32 / N as f32;
            *x *= gain.min(ceiling);
            self.limiter =
                (self.limiter + (1. - self.limiter) * 0.00025).min(0.95 / x.abs().max(0.0001));
            *x *= self.limiter;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: &mut u32) -> MonoFrame {
        std::array::from_fn(|_| {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (*seed as f32 / u32::MAX as f32 - 0.5) * 0.5
        })
    }

    fn rms(frame: &MonoFrame) -> f32 {
        (frame.iter().map(|x| x * x).sum::<f32>() / N as f32).sqrt()
    }

    #[test]
    fn delayed_echo_and_double_talk() {
        let mut echo = Echo::default();
        let mut seed = 15;
        let mut history = vec![0.; 3 * N + 37];
        for k in 0..25 {
            let far = noise(&mut seed);
            echo.reference(&std::array::from_fn(|i| far[i / 2]));
            history.extend_from_slice(&far);
            let near = match k {
                0..15 => [0.; N],
                15..20 => noise(&mut seed).map(|s| s * 0.25),
                _ => noise(&mut seed),
            };
            let mut mic = std::array::from_fn(|i| {
                let j = k * N + i;
                near[i] + history[j] * 0.55 + history[j.saturating_sub(13)] * 0.11
            });
            let input = rms(&mic);
            echo.cancel(&mut mic);
            if (10..15).contains(&k) {
                let db = 20. * (input / rms(&mic).max(1e-9)).log10();
                assert!(db > 24., "Atenuación insuficiente: {db} dB");
            } else if k >= 15 {
                let error = std::array::from_fn(|i| mic[i] - near[i]);
                assert!(rms(&error) < rms(&near) * 0.1);
            }
        }
    }

    #[test]
    fn headphones_preserve_unrelated_voice() {
        let mut echo = Echo::default();
        let mut seed = 65;
        for _ in 0..20 {
            let far = noise(&mut seed);
            echo.reference(&std::array::from_fn(|i| far[i / 2]));
            let mut mic = noise(&mut seed);
            let original = mic;
            echo.cancel(&mut mic);
            assert_eq!(mic, original);
        }
    }

    #[test]
    fn gain_converges_holds_quiet_and_limits_peaks() {
        let mut gain = Gain::default();
        let mut seed = 42;
        for _ in 0..40 {
            let mut hiss = noise(&mut seed).map(|x| x * 0.1);
            let level = rms(&hiss);
            gain.apply(&mut hiss, 0.001);
            assert!(rms(&hiss) <= level);
        }
        for amplitude in [0.04, 0.6] {
            let mut frame = [0.; N];
            for _ in 0..180 {
                frame = std::array::from_fn(|i| amplitude * (i as f32 * 0.13).sin());
                gain.apply(&mut frame, 0.01);
            }
            let db = 20. * rms(&frame).log10();
            assert!((db + 20.).abs() < 1., "Nivel final: {db} dBFS");
            let before = gain.gain;
            for _ in 0..60 {
                frame.fill(0.001);
                gain.apply(&mut frame, 0.01);
                assert!(frame.iter().all(|s| s.abs() <= 0.001));
            }
            assert_eq!(before, gain.gain);
            frame[601] = 12.;
            gain.apply(&mut frame, 0.01);
            assert!(frame[601].abs() <= 0.95001);
        }
    }
}
