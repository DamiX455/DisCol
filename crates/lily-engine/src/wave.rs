//! La onda de una canción: [`PEAKS`] picos sacados de su sonido, nunca
//! inventados. La de un archivo del disco sale de leerlo entero una vez; la de
//! una canción de la red se apunta según suena, y solo vale si sonó entera.

use std::path::Path;

use lily_proto::{Code, Fault, PEAKS};

use crate::decode::Decoder;
use crate::net::Result;

/// Trozos en que se apunta el sonido; al final quedan [`PEAKS`].
const BINS: usize = PEAKS * 8;
/// Si dura más, en vez de leerlo entero se mira en [`PEAKS`] sitios.
const LONG: u64 = 20 * 60_000;

/// La fuerza de cada trozo de una canción, apuntada según se descodifica.
pub struct Shape {
    /// La suma de sus cuadrados, y cuántas muestras estéreo lleva.
    bins: Vec<(f32, u32)>,
    /// Muestras de cada trozo. Cuando la canción no cabe, se dobla.
    step: u64,
}

impl Shape {
    pub fn new(rate: u32) -> Self {
        Self {
            bins: vec![(0., 0); BINS],
            step: u64::from(rate / 256).max(1),
        }
    }

    /// Apunta `audio`, en estéreo, que empieza en la muestra `at`.
    pub fn push(&mut self, mut at: u64, mut audio: &[f32]) {
        while audio.len() >= 2 {
            while at / self.step >= BINS as u64 {
                self.halve();
            }
            let left = self.step - at % self.step;
            let n = left.min(audio.len() as u64 / 2);
            let (part, rest) = audio.split_at(n as usize * 2);
            let (sum, count) = &mut self.bins[(at / self.step) as usize];
            *sum += part.iter().map(|s| s * s).sum::<f32>();
            *count = count.saturating_add(n as u32);
            (at, audio) = (at + n, rest);
        }
    }

    /// Junta los trozos de dos en dos: queda libre la mitad.
    fn halve(&mut self) {
        for i in 0..BINS / 2 {
            let (a, b) = (self.bins[i * 2], self.bins[i * 2 + 1]);
            self.bins[i] = (a.0 + b.0, a.1.saturating_add(b.1));
        }
        self.bins[BINS / 2..].fill((0., 0));
        self.step *= 2;
    }

    /// Los picos, de 0 a 255, si se apuntó la canción entera, que mide `total`
    /// muestras.
    pub fn peaks(&self, total: u64) -> Option<Vec<u8>> {
        let used = total.div_ceil(self.step).min(BINS as u64) as usize;
        let half = |(_, count): &(f32, u32)| u64::from(*count) * 2 >= self.step;
        // Del último trozo puede haber cuatro muestras.
        if used < PEAKS || !self.bins[..used - 1].iter().all(half) {
            return None;
        }
        let level = |i: usize| {
            let part = &self.bins[i * used / PEAKS..(i + 1) * used / PEAKS];
            let sum: f32 = part.iter().map(|(sum, _)| sum).sum();
            let count: f32 = part.iter().map(|(_, count)| *count as f32).sum();
            (sum / count.max(1.)).sqrt()
        };
        Some(scale((0..PEAKS).map(level).collect()))
    }
}

/// De 0 a 255, con el más alto en 255.
fn scale(levels: Vec<f32>) -> Vec<u8> {
    let most = levels.iter().copied().fold(f32::MIN_POSITIVE, f32::max);
    let scaled = levels.iter().map(|l| (l / most * 255.).round() as u8);
    scaled.collect()
}

/// La de un archivo del disco. Tarda uno o dos segundos.
pub fn of(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)
        .map_err(|_| Fault::new(Code::NotFound, "El archivo ya no está."))?;
    let kind = path.extension().and_then(|e| e.to_str());
    let mut decoder = Decoder::open(Box::new(file), kind.unwrap_or_default(), false)?;
    let mut audio = Vec::new();
    if decoder.dur_ms > LONG {
        let mut levels = Vec::with_capacity(PEAKS);
        for i in 0..PEAKS as u64 {
            decoder.seek(decoder.dur_ms * i / PEAKS as u64)?;
            audio.clear();
            // Un cuarto de segundo de cada sitio.
            while audio.len() < decoder.rate as usize / 2 && decoder.next(&mut audio)? {}
            let sum: f32 = audio.iter().map(|s| s * s).sum();
            levels.push((sum / audio.len().max(1) as f32).sqrt());
        }
        return Ok(scale(levels));
    }
    let (mut shape, mut at) = (Shape::new(decoder.rate), 0);
    while decoder.next(&mut audio)? {
        shape.push(at, &audio);
        at += audio.len() as u64 / 2;
        audio.clear();
    }
    shape
        .peaks(at)
        .ok_or_else(|| Fault::new(Code::Unsupported, "Es demasiado corta para verle la onda."))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Una canción de `seconds` que sube de volumen poco a poco y calla al final.
    fn song(rate: u32, seconds: u32) -> Vec<f32> {
        let total = rate * seconds;
        (0..total)
            .flat_map(|i| {
                let part = i as f32 / total as f32;
                let loud = if part < 0.75 { part } else { 0. };
                [(i as f32 * 0.3).sin() * loud; 2]
            })
            .collect()
    }

    #[test]
    fn the_peaks_follow_the_sound() {
        for seconds in [2, 30, 400] {
            let audio = song(8_000, seconds);
            let mut shape = Shape::new(8_000);
            let mut at = 0;
            // Llega en trozos de cualquier tamaño.
            for part in audio.chunks(2 * 777) {
                shape.push(at, part);
                at += part.len() as u64 / 2;
            }
            let peaks = shape.peaks(at).unwrap();
            assert_eq!(peaks.len(), PEAKS);
            assert_eq!(peaks.iter().max(), Some(&255));
            assert!(peaks[119] > 245 && peaks[125..].iter().all(|p| *p == 0));
            // Sube recta: a mitad de la subida, la mitad.
            assert!(peaks[60].abs_diff(128) < 6, "{seconds}: {}", peaks[60]);
            assert!(
                peaks[..118]
                    .windows(4)
                    .all(|w| w[0] <= w[3].saturating_add(3))
            );
        }
    }

    #[test]
    fn only_a_song_heard_whole_has_a_wave() {
        let audio = song(8_000, 60);
        let (half, total) = (audio.len() / 2, audio.len() as u64 / 2);
        let mut shape = Shape::new(8_000);
        shape.push(0, &audio[..half]);
        // Se saltó un trozo del medio.
        let later = half + 8_000 * 2 * 5;
        shape.push(later as u64 / 2, &audio[later..]);
        assert_eq!(shape.peaks(total), None);
        // Vuelve atrás y lo oye: ya está entera.
        shape.push(half as u64 / 2, &audio[half..later + 8_000]);
        assert!(shape.peaks(total).is_some());
        // Un pitido no tiene onda, y un silencio sí, plana.
        assert_eq!(Shape::new(8_000).peaks(40), None);
        let mut quiet = Shape::new(8_000);
        quiet.push(0, &[0.; 32_000]);
        assert_eq!(quiet.peaks(16_000), Some(vec![0; PEAKS]));
    }

    #[test]
    fn a_file_gives_always_the_same_wave() {
        let dir = std::env::temp_dir().join(format!("lily-onda-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tono.mp3");
        std::fs::write(&path, include_bytes!("../pruebas/tono.mp3")).unwrap();
        let wave = of(&path).unwrap();
        assert_eq!(wave.len(), PEAKS);
        assert!(wave[20..140].iter().all(|p| *p > 230), "{wave:?}");
        assert_eq!(of(&path).unwrap(), wave);
        std::fs::write(&path, b"no es musica").unwrap();
        assert!(of(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(of(&path).unwrap_err().code, Code::NotFound);
    }
}
