//! Cambiar la velocidad de una grabación sin cambiar el tono (WSOLA): se
//! toman trozos de 40 ms más o menos separados y cada uno se coloca donde
//! mejor encaja con el anterior antes de fundirlos.

use crate::{FRAME_SAMPLES, StereoFrame};

/// Medio trozo: lo que se funde, y lo que sale cada vez (20 ms).
const HOP: usize = FRAME_SAMPLES;
/// Cuánto se busca a cada lado (10 ms: el periodo de una voz grave).
const SEARCH: usize = HOP / 2;
/// Se compara una muestra de cada ocho.
const STEP: usize = 8;

#[derive(Default)]
pub struct Stretch {
    /// Estéreo intercalado; `base` es la posición de su primera muestra.
    buf: Vec<f32>,
    base: u64,
    /// Dónde tocaría el próximo trozo, en muestras de la grabación.
    at: f64,
    /// Continuación natural del último trozo.
    next: Option<u64>,
    /// Final de la grabación, cuando se conoce.
    end: Option<u64>,
}

impl Stretch {
    /// Muestras de la grabación ya reproducidas.
    pub fn position(&self) -> u64 {
        self.end.map_or(self.at as u64, |e| e.min(self.at as u64))
    }

    /// Tras saltar la fuente a la muestra `at`.
    pub fn restart(&mut self, at: u64) {
        self.buf.clear();
        self.base = at;
        self.at = at as f64;
        self.next = None;
        self.end = None;
    }

    fn mono(&self, at: u64) -> f32 {
        let i = 2 * (at - self.base) as usize;
        self.buf[i] + self.buf[i + 1]
    }

    /// Los próximos 20 ms a `speed` (0,5–2). `source` da tramas de 20 ms y
    /// `false` al acabar. Devuelve `false` cuando ya no queda nada.
    pub fn frame(
        &mut self,
        speed: f64,
        mut source: impl FnMut(&mut StereoFrame) -> bool,
        out: &mut StereoFrame,
    ) -> bool {
        let speed = speed.clamp(0.5, 2.);
        let ideal = self.at as u64;
        let need = (ideal + (SEARCH + 2 * HOP) as u64).max(self.next.unwrap_or(0) + 2 * HOP as u64);
        let mut frame = [0.; 2 * FRAME_SAMPLES];
        while self.base + (self.buf.len() as u64 / 2) < need {
            if self.end.is_none() && !source(&mut frame) {
                self.end = Some(self.base + self.buf.len() as u64 / 2);
            }
            if self.end.is_some() {
                frame.fill(0.);
            }
            self.buf.extend_from_slice(&frame);
        }
        if self.end.is_some_and(|e| ideal >= e) {
            out.fill(0.);
            return false;
        }
        let pos = match self.next {
            None => ideal,
            // A velocidad normal sigue sin costuras.
            Some(next) if next.abs_diff(ideal) <= 1 => next,
            Some(next) => {
                let low = ideal.saturating_sub(SEARCH as u64).max(self.base);
                let score = |from: u64| {
                    (0..HOP as u64)
                        .step_by(STEP)
                        .map(|i| self.mono(from + i) * self.mono(next + i))
                        .sum::<f32>()
                };
                (low..ideal + SEARCH as u64)
                    .step_by(STEP)
                    .map(|p| (p, score(p)))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .map_or(ideal, |b| b.0)
            }
        };
        let new = &self.buf[2 * (pos - self.base) as usize..][..2 * HOP];
        match self.next {
            Some(next) if next != pos => {
                let old = &self.buf[2 * (next - self.base) as usize..][..2 * HOP];
                for (i, o) in out.iter_mut().enumerate() {
                    let t = (i / 2) as f32 / HOP as f32;
                    *o = old[i] * (1. - t) + new[i] * t;
                }
            }
            _ => out.copy_from_slice(new),
        }
        let next = pos + HOP as u64;
        self.next = Some(next);
        self.at = if speed == 1. {
            next as f64
        } else {
            self.at + speed * HOP as f64
        };
        let keep = next.min((self.at as u64).saturating_sub(SEARCH as u64));
        let have = self.base + self.buf.len() as u64 / 2;
        let keep = keep.clamp(self.base, have);
        self.buf.drain(..2 * (keep - self.base) as usize);
        self.base = keep;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(i: usize) -> f32 {
        (i as f32 / 48_000. * 220. * std::f32::consts::TAU).sin() * 0.5
    }

    /// Un tono de 220 Hz de `frames` tramas, a `speed`: (salida, posición).
    fn run(frames: usize, speed: f64) -> (Vec<f32>, u64) {
        let mut sent = 0;
        let mut s = Stretch::default();
        let mut out = Vec::new();
        let mut frame = [0.; 2 * FRAME_SAMPLES];
        while s.frame(
            speed,
            |f| {
                if sent == frames {
                    return false;
                }
                for i in 0..HOP {
                    f[2 * i] = tone(sent * HOP + i);
                    f[2 * i + 1] = f[2 * i];
                }
                sent += 1;
                true
            },
            &mut frame,
        ) {
            out.extend(frame.iter().step_by(2));
            assert!(out.len() < 48_000 * 20);
        }
        (out, s.position())
    }

    #[test]
    fn normal_speed_is_untouched() {
        let (out, pos) = run(50, 1.);
        assert_eq!((out.len(), pos), (50 * HOP, 50 * HOP as u64));
        for (i, x) in out.iter().enumerate() {
            assert!((x - tone(i)).abs() < 1e-4);
        }
    }

    #[test]
    fn faster_is_shorter_at_the_same_pitch() {
        for speed in [1.5, 2.] {
            let (out, pos) = run(100, speed);
            let want = 100. * HOP as f64 / speed;
            assert!((out.len() as f64 - want).abs() <= HOP as f64, "{speed}");
            assert_eq!(pos, 100 * HOP as u64);
            let body = &out[HOP..out.len() - 3 * HOP];
            let up = body.windows(2).filter(|w| w[0] <= 0. && w[1] > 0.).count();
            let hz = up as f64 * 48_000. / body.len() as f64;
            assert!((hz - 220.).abs() < 8., "{speed}: {hz} Hz");
            // Sin golpes ni huecos: el nivel se mantiene.
            for part in body.as_chunks::<480>().0 {
                let peak = part.iter().fold(0f32, |m, x| m.max(x.abs()));
                assert!((0.35..0.55).contains(&peak), "{speed}: {peak}");
            }
        }
    }

    #[test]
    fn nothing_to_play() {
        assert_eq!(run(0, 1.5).0.len(), 0);
    }
}
