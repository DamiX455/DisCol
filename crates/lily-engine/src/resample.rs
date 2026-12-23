//! Cambio de frecuencia y de velocidad en una sola pasada: un filtro sinc
//! con ventana, leído a la fracción exacta que toque. Tocar más deprisa sube
//! el tono, como un disco.

/// Muestras a cada lado del punto que se calcula.
const HALF: usize = 16;
const TAPS: usize = HALF * 2;
/// Posiciones entre dos muestras; en medio se interpola.
const PHASES: usize = 128;

pub struct Resampler {
    table: Vec<f32>,
    /// Corte con el que se hizo la tabla.
    cutoff: f32,
    /// Últimas muestras de entrada, estéreo intercalado.
    history: Vec<f32>,
    /// Fracción ya recorrida hacia la siguiente muestra de entrada.
    at: f64,
}

impl Resampler {
    pub fn new() -> Self {
        Self {
            table: Vec::new(),
            cutoff: 0.,
            history: vec![0.; TAPS * 2],
            at: 0.,
        }
    }

    pub fn reset(&mut self) {
        self.history.clear();
        self.history.resize(TAPS * 2, 0.);
        self.at = 0.;
    }

    /// Muestras de entrada (por canal) para sacar `frames` con paso `step`.
    pub fn needs(&self, frames: usize, step: f64) -> usize {
        (self.at + step * frames as f64) as usize
    }

    /// Suma `frames` muestras a `out`, multiplicadas por `gain`, que devuelve
    /// la ganancia de cada una. `input` trae las que dijo [`Self::needs`]; si
    /// faltan, se completa con silencio.
    pub fn mix(
        &mut self,
        input: &[f32],
        step: f64,
        frames: usize,
        out: &mut [f32],
        mut gain: impl FnMut() -> f32,
    ) {
        let need = self.needs(frames, step);
        // Sin cambios: se copia. El retardo es el mismo que con el filtro,
        // para que empezar o dejar de cambiar la velocidad no dé un salto.
        let exact = step == 1. && self.at == 0.;
        if !exact {
            self.prepare((1. / step).min(1.) as f32);
        }
        let kept = self.history.len();
        self.history
            .extend_from_slice(&input[..input.len().min(need * 2)]);
        self.history.resize(kept + need * 2, 0.);
        let mut at = self.at;
        for frame in out[..frames * 2].as_chunks_mut::<2>().0 {
            let i = at as usize;
            let g = gain();
            if exact {
                let k = (i + HALF - 1) * 2;
                frame[0] += self.history[k] * g;
                frame[1] += self.history[k + 1] * g;
            } else {
                let phase = (at - i as f64) as f32 * PHASES as f32;
                let p = (phase as usize).min(PHASES - 1);
                let blend = phase - p as f32;
                let a = &self.table[p * TAPS..(p + 1) * TAPS];
                let b = &self.table[(p + 1) * TAPS..(p + 2) * TAPS];
                let window = &self.history[i * 2..(i + TAPS) * 2];
                let (mut l, mut r) = (0., 0.);
                for ((s, a), b) in window.as_chunks::<2>().0.iter().zip(a).zip(b) {
                    let k = a + (b - a) * blend;
                    l += s[0] * k;
                    r += s[1] * k;
                }
                frame[0] += l * g;
                frame[1] += r * g;
            }
            at += step;
        }
        self.at = (self.at + step * frames as f64) - need as f64;
        if step == 1. && self.at.abs() < 1e-6 {
            self.at = 0.;
        }
        self.at = self.at.max(0.);
        self.history.drain(..need * 2);
    }

    /// Rehace la tabla solo si el corte cambia de verdad.
    fn prepare(&mut self, limit: f32) {
        let cutoff = limit * 0.95;
        if (self.cutoff - cutoff).abs() < 0.01 {
            return;
        }
        self.cutoff = cutoff;
        self.table.clear();
        for phase in 0..=PHASES {
            let shift = phase as f64 / PHASES as f64;
            let row = self.table.len();
            for tap in 0..TAPS {
                let x = tap as f64 - (HALF as f64 - 1.) - shift;
                let angle = std::f64::consts::PI * x * f64::from(cutoff);
                let sinc = if angle.abs() < 1e-9 {
                    1.
                } else {
                    angle.sin() / angle
                };
                // Blackman: poco rizado y buen rechazo con pocas muestras.
                let w = std::f64::consts::PI * (x / HALF as f64).clamp(-1., 1.);
                let window = 0.42 + 0.5 * w.cos() + 0.08 * (2. * w).cos();
                self.table.push((sinc * window * f64::from(cutoff)) as f32);
            }
            // Suma 1 en cada posición: sin zumbido en los tonos graves.
            let sum: f32 = self.table[row..].iter().sum();
            self.table[row..].iter_mut().for_each(|t| *t /= sum);
        }
    }
}

/// Pasa un flujo entero de una frecuencia a otra, trozo a trozo.
pub struct Converter {
    from: u32,
    to: u32,
    /// Bajar mucho de una vez apagaría los agudos: se baja por mitades.
    stages: Vec<Stage>,
}

struct Stage {
    step: f64,
    resampler: Resampler,
    /// Entrada que aún no da para otra muestra.
    left: Vec<f32>,
}

impl Converter {
    pub fn new(from: u32, to: u32) -> Self {
        let mut this = Self {
            from,
            to,
            stages: Vec::new(),
        };
        this.reset(from);
        this
    }

    pub fn from(&self) -> u32 {
        self.from
    }

    /// Lo que venga ahora no sigue a lo anterior.
    pub fn reset(&mut self, from: u32) {
        self.from = from;
        self.stages.clear();
        let mut step = f64::from(from) / f64::from(self.to);
        while step != 1. {
            let now = if step > 2. { 2. } else { step };
            self.stages.push(Stage {
                step: now,
                resampler: Resampler::new(),
                left: Vec::new(),
            });
            step /= now;
        }
    }

    /// Cambia `audio` por lo mismo en la otra frecuencia.
    pub fn run(&mut self, audio: &mut Vec<f32>) {
        for stage in &mut self.stages {
            stage.left.append(audio);
            let have = stage.left.len() / 2;
            let frames = ((have as f64 - stage.resampler.at).max(0.) / stage.step) as usize;
            let need = stage.resampler.needs(frames, stage.step).min(have);
            audio.resize(frames * 2, 0.);
            stage
                .resampler
                .mix(&stage.left[..need * 2], stage.step, frames, audio, || 1.);
            stage.left.drain(..need * 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, rate: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| [(std::f32::consts::TAU * hz * i as f32 / rate).sin() * 0.5; 2])
            .collect()
    }

    fn run(input: &[f32], step: f64, blocks: &[usize]) -> Vec<f32> {
        let (mut r, mut used, mut out) = (Resampler::new(), 0, Vec::new());
        for frames in blocks.iter().cycle() {
            let need = r.needs(*frames, step) * 2;
            if used + need > input.len() {
                break;
            }
            let from = out.len();
            out.resize(from + frames * 2, 0.);
            r.mix(
                &input[used..used + need],
                step,
                *frames,
                &mut out[from..],
                || 1.,
            );
            used += need;
        }
        out
    }

    fn rms(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
    }

    #[test]
    fn a_tone_keeps_its_pitch_and_level() {
        let input = tone(1000., 44_100., 44_100);
        let out = run(&input, 44_100. / 48_000., &[480, 37, 1024]);
        // Compara con el tono ideal a 48 kHz, con el retardo del filtro.
        let delay = (HALF + 1) as f32 * 48_000. / 44_100.;
        let best = (0..200)
            .map(|k| {
                let shift = delay - 1. + k as f32 * 0.01;
                let error: Vec<f32> = (4000..40_000)
                    .map(|i| {
                        let t = (i as f32 - shift) / 48_000.;
                        out[i * 2] - (std::f32::consts::TAU * 1000. * t).sin() * 0.5
                    })
                    .collect();
                rms(&error)
            })
            .fold(f32::MAX, f32::min);
        assert!(best < 0.002, "{best}");
    }

    #[test]
    fn what_does_not_fit_is_removed_instead_of_folding() {
        // 30 kHz no cabe a 48 kHz: no puede quedar un pitido.
        let out = run(&tone(30_000., 96_000., 96_000), 2., &[480]);
        assert!(rms(&out[2000..]) < 0.01, "{}", rms(&out[2000..]));
        let out = run(&tone(5_000., 96_000., 96_000), 2., &[480]);
        assert!((rms(&out[2000..]) - 0.3535).abs() < 0.01);
    }

    #[test]
    fn same_rate_is_exact_and_blocks_do_not_matter() {
        let input = tone(440., 48_000., 9600);
        let out = run(&input, 1., &[480]);
        let delay = (HALF + 1) * 2;
        assert_eq!(out[delay..4000], input[..4000 - delay]);
        let step = 1.37;
        let (a, b) = (run(&input, step, &[480]), run(&input, step, &[13, 700, 1]));
        let n = a.len().min(b.len());
        let worst = a[..n]
            .iter()
            .zip(&b[..n])
            .map(|(a, b)| (a - b).abs())
            .fold(0., f32::max);
        assert!(worst < 1e-4, "{worst}");
    }
}
