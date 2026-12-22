//! Un fotograma de vídeo (RGB) ampliado a la ventana con un filtro bilineal,
//! con decimales: sin píxeles gordos ni escalones.

use crate::still::{Cover, ceiling, tone};
use crate::tiles::{Block, Source, TH, TW};

pub struct Video {
    size: (usize, usize),
    pub rgb: Vec<u8>,
    tone: Box<[u16; 256]>,
    /// Por columna de la ventana: píxel de la imagen y peso (0–63) del
    /// siguiente.
    xs: Vec<(u16, u8)>,
    cover: Cover,
    /// El fotograma cambió: hay que pintarlo en toda la ventana.
    pub fresh: bool,
}

impl Video {
    pub fn new(size: (usize, usize), dim: u8) -> Video {
        let top = ceiling(dim);
        Video {
            size,
            rgb: vec![0; size.0 * size.1 * 3],
            tone: Box::new(std::array::from_fn(|v| (tone(v as f32, top) * 64.) as u16)),
            xs: Vec::new(),
            cover: Cover::new((1, 1), (1, 1)),
            fresh: true,
        }
    }

    pub fn resize(&mut self, width: usize, height: usize) {
        self.resize_framed(width, height, crate::still::Framing::default());
    }

    pub fn resize_framed(&mut self, width: usize, height: usize, framing: crate::still::Framing) {
        self.cover = Cover::framed(self.size, (width, height), framing);
        self.xs = (0..width.next_multiple_of(TW))
            .map(|x| {
                let (i, f) = place(x, self.cover.scale, self.cover.x, self.size.0);
                (i as u16, f)
            })
            .collect();
    }
}

/// De qué píxel (y cuánto del siguiente) sale el píxel `at` de la ventana.
fn place(at: usize, scale: f32, offset: f32, len: usize) -> (usize, u8) {
    let v = ((at as f32 + 0.5 - offset) / scale - 0.5).clamp(0., (len - 1) as f32);
    let i = (v as usize).min(len.saturating_sub(2));
    (i, ((v - i as f32) * 64.) as u8)
}

impl Source for Video {
    fn every(&self, _: usize, _: usize) -> u32 {
        self.fresh.into()
    }

    fn tile(&mut self, col: usize, row: usize, out: &mut Block) {
        let (w, h) = self.size;
        let px = self.rgb.as_chunks::<3>().0;
        let xs = &self.xs[col * TW..][..TW];
        for (j, line) in out.0.iter_mut().enumerate() {
            let (y, fy) = place(row * TH + j, self.cover.scale, self.cover.y, h);
            let a = &px[y * w..][..w];
            let b = &px[(y + 1).min(h - 1) * w..][..w];
            let fy = u32::from(fy);
            for (x, &(i, fx)) in xs.iter().enumerate() {
                let (i, fx) = (usize::from(i), u32::from(fx));
                let k = (i + 1).min(w - 1);
                for c in 0..3 {
                    let t = |v: u8| u32::from(self.tone[usize::from(v)]);
                    let up = t(a[i][c]) * (64 - fx) + t(a[k][c]) * fx;
                    let down = t(b[i][c]) * (64 - fx) + t(b[k][c]) * fx;
                    line[c][x] = ((up * (64 - fy) + down * fy) >> 12) as u16;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enlarges_smoothly_and_covers_any_window() {
        // Un degradado de 4 columnas, ampliado 32 veces: sin saltos.
        let mut v = Video::new((4, 2), 0);
        for (i, p) in v.rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            *p = [(i % 4 * 60) as u8; 3];
        }
        v.resize(128, 64);
        let mut out = Block::default();
        let mut row = Vec::new();
        for col in 0..2 {
            v.tile(col, 1, &mut out);
            row.extend(out.0[3][1]);
        }
        assert!(row.windows(2).all(|p| p[1] >= p[0] && p[1] - p[0] < 3 * 64));
        assert!(row[0] == 0 && row[127] >= 179 * 64);
        // Un solo píxel, y una ventana que no es múltiplo de la baldosa.
        let mut one = Video::new((1, 1), 70);
        one.rgb.fill(255);
        one.resize(70, 10);
        one.tile(1, 0, &mut out);
        assert!(out.0.iter().flatten().flatten().all(|p| *p == 76 * 64));
    }
}
