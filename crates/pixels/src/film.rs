//! Un vídeo en bucle, fotograma a fotograma: lo que se pinta detrás de la app.

use crate::h264::{Decoder, Result};
use crate::mp4::{Cursor, Track, nals};
use crate::yuv;

/// Filas de cada franja de `paint`: la imagen se entrega en trozos anchos y
/// pocos, que es lo que menos cuesta llevar a la pantalla.
pub const BAND: usize = 48;

/// Píxeles de cada fila de una franja de una imagen de ese ancho.
pub const fn pitch(width: usize) -> usize {
    width.next_multiple_of(16)
}

/// Un trozo de la imagen. En su franja empieza en la columna `x` de la
/// primera fila.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Area {
    /// Sus filas dentro de la franja.
    pub fn rows(self, band: &[u32], pitch: usize) -> impl Iterator<Item = &[u32]> {
        band.chunks_exact(pitch)
            .take(self.h)
            .map(move |row| &row[self.x..self.x + self.w])
    }
}

pub struct Film<D> {
    data: D,
    track: Track,
    at: Cursor,
    decoder: Decoder,
}

impl<D: AsRef<[u8]>> Film<D> {
    pub fn open(data: D) -> Result<Film<D>> {
        let d = data.as_ref();
        let track = Track::open(d)?;
        let decoder = Decoder::new(&d[track.sps.clone()], &d[track.pps.clone()])?;
        Ok(Film {
            data,
            track,
            at: Cursor::default(),
            decoder,
        })
    }

    pub fn size(&self) -> (usize, usize) {
        self.decoder.size()
    }

    pub fn frames(&self) -> usize {
        self.track.frames
    }

    /// Lo que dura cada fotograma, en microsegundos.
    pub fn every(&self) -> u64 {
        self.track.every
    }

    /// El fotograma que se ve (1 es el primero; 0, ninguno todavía).
    pub fn frame(&self) -> usize {
        self.at.frame()
    }

    /// Descodifica el siguiente; tras el último, el primero otra vez.
    pub fn advance(&mut self) -> Result<()> {
        let d = self.data.as_ref();
        let sample = self.track.next(d, &mut self.at)?;
        let mut seen = false;
        for nal in nals(&d[sample]) {
            seen |= self.decoder.decode(nal)?;
        }
        if seen {
            Ok(())
        } else {
            Err("muestra sin fotograma")
        }
    }

    /// Vuelve al principio: el siguiente será el primero.
    pub fn rewind(&mut self) {
        self.at = Cursor::default();
    }

    /// La próxima vez se entrega la imagen entera.
    pub fn touch(&mut self) {
        self.decoder.touch();
    }

    /// Entrega lo que ha cambiado desde la última vez en franjas de hasta
    /// `BAND` filas: se escribe en `band`, que tiene el ancho de `pitch`, y se
    /// avisa de qué trozo es.
    pub fn paint(&mut self, band: &mut [u32], mut out: impl FnMut(Area, &[u32])) {
        const EACH: usize = BAND / 16;
        let (width, height) = self.size();
        let pitch = pitch(width);
        for first in (0..self.decoder.strips()).step_by(EACH) {
            let rows = first..(first + EACH).min(self.decoder.strips());
            let mut changed = [0; 4];
            for i in rows.clone() {
                for (all, one) in changed.iter_mut().zip(self.decoder.take_changed(i)) {
                    *all |= one;
                }
            }
            let bit = |x: &usize| changed[x / 64] >> (x % 64) & 1 == 1;
            let count = pitch / 16;
            let Some(from) = (0..count).find(bit) else {
                continue;
            };
            let to = (0..count).rfind(bit).unwrap_or(from) + 1;
            // Uno más por la izquierda: su última columna mezcla la croma del
            // siguiente.
            let (x, to) = (from.saturating_sub(1) * 16, to * 16);
            for i in rows {
                let strip = self.decoder.strip(i);
                let half = strip.stride / 2;
                for (y, luma) in strip
                    .luma
                    .chunks_exact(strip.stride)
                    .take(strip.rows)
                    .enumerate()
                {
                    let c = y / 2 * half;
                    yuv::row(
                        &luma[x..],
                        &strip.chroma[0][c + x / 2..c + half],
                        &strip.chroma[1][c + x / 2..c + half],
                        &mut band[((i - first) * 16 + y) * pitch..][x..to],
                    );
                }
            }
            let h = BAND.min(height - first * 16);
            out(
                Area {
                    x,
                    y: first * 16,
                    w: to.min(width) - x,
                    h,
                },
                band,
            );
        }
    }

    /// El fotograma en I420, sin recortes: para comprobar el descodificador.
    pub fn planes(&self) -> [Vec<u8>; 3] {
        let (w, h) = self.size();
        let mut out = [Vec::new(), Vec::new(), Vec::new()];
        for i in 0..self.decoder.strips() {
            let s = self.decoder.strip(i);
            for y in 0..s.rows {
                out[0].extend(&s.luma[y * s.stride..][..w]);
            }
            for y in 0..(h.div_ceil(2) - i * 8).min(8) {
                for p in 0..2 {
                    out[p + 1].extend(&s.chroma[p][y * s.stride / 2..][..w.div_ceil(2)]);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
