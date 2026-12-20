//! Conversión continua de PCM f32 intercalado. Se conserva tanto la fase
//! fraccionaria como cualquier promedio parcial entre callbacks.

use crate::{FRAME_SAMPLES, MonoFrame, SAMPLE_RATE};

/// Anillo de captura de 40 ms. El remuestreador escribe directamente en las
/// dos tramas que se prestan al VAD y al codificador.
pub struct CaptureBuffer {
    resampler: Resampler,
    frames: [MonoFrame; 2],
    head: usize,
    filled: usize,
}

impl CaptureBuffer {
    pub fn new(rate: u32, channels: u16) -> Option<Self> {
        Some(Self {
            resampler: Resampler::input(rate, channels)?,
            frames: [[0.; FRAME_SAMPLES]; 2],
            head: 0,
            filled: 0,
        })
    }

    /// Devuelve las muestras de dispositivo consumidas. Si el anillo se
    /// llena, extraer una trama y volver a pasar el resto de la entrada.
    pub fn push(&mut self, input: &[f32]) -> usize {
        let mut consumed = 0;
        while self.filled < self.frames.len() * FRAME_SAMPLES {
            let tail = (self.head + self.filled / FRAME_SAMPLES) % self.frames.len();
            let out = &mut self.frames[tail][self.filled % FRAME_SAMPLES..];
            let (read, written) = self.resampler.process(&input[consumed..], out);
            consumed += read;
            self.filled += written;
            if written < out.len() {
                break;
            }
        }
        consumed
    }

    pub fn pop(&mut self) -> Option<&MonoFrame> {
        self.filled = self.filled.checked_sub(FRAME_SAMPLES)?;
        let frame = &self.frames[self.head];
        self.head = (self.head + 1) % self.frames.len();
        Some(frame)
    }
}

type Pair = [f32; 2];

pub struct Resampler {
    input_channels: usize,
    output_channels: usize,
    method: Method,
}

enum Method {
    Average {
        factor: u32,
        count: u32,
        sum: Pair,
    },
    Linear {
        from: u64,
        to: u64,
        phase: u64,
        previous: Pair,
        current: Option<Pair>,
    },
}

impl Resampler {
    /// Dispositivo mono o estéreo a 48 kHz mono.
    pub fn input(rate: u32, channels: u16) -> Option<Self> {
        Self::new(rate, channels, SAMPLE_RATE, 1)
    }

    /// Mezcla estéreo de 48 kHz al formato mono o estéreo del dispositivo.
    pub fn output(rate: u32, channels: u16) -> Option<Self> {
        Self::new(SAMPLE_RATE, 2, rate, channels)
    }

    /// Estéreo a cualquier frecuencia (un archivo) a 48 kHz estéreo.
    pub fn file(rate: u32) -> Option<Self> {
        Self::new(rate, 2, SAMPLE_RATE, 2)
    }

    fn new(from: u32, input_channels: u16, to: u32, output_channels: u16) -> Option<Self> {
        if from == 0
            || to == 0
            || !(1..=2).contains(&input_channels)
            || !(1..=2).contains(&output_channels)
        {
            return None;
        }
        let method = if from.is_multiple_of(to) {
            Method::Average {
                factor: from / to,
                count: 0,
                sum: [0.; 2],
            }
        } else {
            Method::Linear {
                from: from.into(),
                to: to.into(),
                phase: 0,
                previous: [0.; 2],
                current: None,
            }
        };
        Some(Self {
            input_channels: input_channels.into(),
            output_channels: output_channels.into(),
            method,
        })
    }

    /// Devuelve (muestras leídas, muestras escritas), contando cada canal.
    /// Si se llena la salida, reenviar el resto de la entrada en la siguiente
    /// llamada. También se puede drenar con entrada vacía. No divide pares L/R.
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) -> (usize, usize) {
        let mut source = input
            .chunks_exact(self.input_channels)
            .map(|frame| match *frame {
                [l, r] if self.output_channels == 1 => [(l + r) * 0.5, 0.],
                [l, r] => [l, r],
                _ => [frame[0], 0.],
            });
        let available = source.len();
        let mut written = 0;
        for dst in output.chunks_exact_mut(self.output_channels) {
            let Some(pair) = self.method.next(&mut source) else {
                break;
            };
            dst.copy_from_slice(&pair[..self.output_channels]);
            written += self.output_channels;
        }
        ((available - source.len()) * self.input_channels, written)
    }
}

impl Method {
    fn next(&mut self, source: &mut impl Iterator<Item = Pair>) -> Option<Pair> {
        match self {
            Self::Average { factor, count, sum } => {
                while *count < *factor {
                    let [l, r] = source.next()?;
                    sum[0] += l;
                    sum[1] += r;
                    *count += 1;
                }
                *count = 0;
                let total = std::mem::take(sum);
                Some(total.map(|x| x / *factor as f32))
            }
            Self::Linear {
                from,
                to,
                phase,
                previous,
                current,
            } => {
                // Cada entrada suma «to» unidades de tiempo, cada salida resta
                // «from». La fase entera evita deriva a 44,1 kHz.
                while *phase < *from {
                    let sample = source.next()?;
                    *previous = current.replace(sample).unwrap_or(sample);
                    *phase += *to;
                }
                *phase -= *from;
                let t = 1. - *phase as f32 / *to as f32;
                let end = (*current)?;
                Some(std::array::from_fn(|i| {
                    previous[i] + (end[i] - previous[i]) * t
                }))
            }
        }
    }
}
