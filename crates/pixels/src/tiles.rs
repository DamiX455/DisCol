//! Compone el fondo de la ventana con la interfaz, por baldosas de 64×16.
//!
//! Slint pinta la interfaz sobre transparente; aquí se guarda comprimida
//! (los paneles son colores lisos y el texto, tramos cortos) y cada paso del
//! fondo solo mezcla las baldosas que se mueven, sin volver a pintar textos.
//! Una baldosa opaca (una foto, un vídeo) ya está en la ventana: no se guarda
//! ni se vuelve a pintar.

pub const TW: usize = 64;
pub const TH: usize = 16;
/// Tope de la interfaz guardada, en palabras de 4 bytes (3 MB). Lo que no
/// cabe se queda con el fondo quieto.
const MAX_WORDS: usize = 750_000;
/// Baldosas quietas que se repintan para no partir una copia a la ventana.
const GAP: usize = 2;

/// Filas de baldosas que se entregan juntas a la ventana.
const BAND: usize = 4;
/// Baldosas de más que compensan ahorrarse una copia.
const SPARE: usize = 8;

/// Tramos `(desde, hasta)` de una fila de baldosas.
#[derive(Clone, Copy, Default)]
struct Runs {
    at: [(usize, usize); 24],
    len: usize,
}

impl Runs {
    fn last(&self) -> Option<&(usize, usize)> {
        self.at[..self.len].last()
    }
}

/// Los colores del fondo en una baldosa: 0–255 con 6 bits de decimales.
#[repr(align(32))]
pub struct Block(pub [[[u16; TW]; 3]; TH]);

impl Default for Block {
    fn default() -> Self {
        Block([[[0; TW]; 3]; TH])
    }
}

/// Lo que se ve detrás de la interfaz.
pub trait Source {
    /// Cada cuántos pasos (a 60 por segundo) cambia la baldosa; 0, nunca.
    fn every(&self, col: usize, row: usize) -> u32;
    fn tile(&mut self, col: usize, row: usize, out: &mut Block);
}

enum Tile {
    /// Opaca, sin guardar o aún sin pintar: el fondo no la toca.
    Frozen,
    /// Un solo color (ARGB premultiplicado).
    Flat(u32),
    Runs(Box<[u32]>),
}

const UNIFORM: u32 = 1 << 31;
/// La fila es igual que la anterior.
const SAME: u32 = 0;

/// Guarda una baldosa por filas: `SAME`, o tramos que suman 64 píxeles, cada
/// uno con su largo (y `UNIFORM` si sigue un solo color).
fn encode(rows: &[[u32; TW]; TH], words: &mut Vec<u32>) -> Tile {
    let first = rows[0][0];
    if rows.iter().flatten().all(|p| *p == first) {
        return if first >> 24 == 255 {
            Tile::Frozen
        } else {
            Tile::Flat(first)
        };
    }
    if rows.iter().flatten().all(|p| p >> 24 == 255) {
        return Tile::Frozen;
    }
    words.clear();
    for (y, row) in rows.iter().enumerate() {
        if y > 0 && *row == rows[y - 1] {
            words.push(SAME);
            continue;
        }
        let mut x = 0;
        let mut literal = 0;
        let flush = |from: usize, to: usize, words: &mut Vec<u32>| {
            if to > from {
                words.push((to - from) as u32);
                words.extend(&row[from..to]);
            }
        };
        while x < TW {
            let n = row[x..].iter().take_while(|p| **p == row[x]).count();
            if n >= 4 {
                flush(literal, x, words);
                words.extend([UNIFORM | n as u32, row[x]]);
                literal = x + n;
            }
            x += n;
        }
        flush(literal, TW, words);
    }
    Tile::Runs(words.as_slice().into())
}

/// Una fila de la interfaz lista para mezclar: color en 8.8 y lo que deja
/// pasar (65535 = todo).
#[repr(align(32))]
struct Over {
    rgb: [[u16; TW]; 3],
    through: [u16; TW],
}

impl Over {
    fn new(color: u32) -> Over {
        let mut o = Over {
            rgb: [[0; TW]; 3],
            through: [0; TW],
        };
        o.fill(0, TW, color);
        o
    }

    #[inline(always)]
    fn fill(&mut self, from: usize, to: usize, p: u32) {
        for (c, shift) in self.rgb.iter_mut().zip([8, 0]) {
            c[from..to].fill(((p >> shift) & 0xff00) as u16);
        }
        self.rgb[2][from..to].fill(((p & 0xff) << 8) as u16);
        self.through[from..to].fill(((255 - (p >> 24)) * 257) as u16);
    }

    #[inline(always)]
    fn literal(&mut self, from: usize, pixels: &[u32]) {
        for (i, &p) in pixels.iter().enumerate() {
            let x = from + i;
            self.rgb[0][x] = ((p >> 8) & 0xff00) as u16;
            self.rgb[1][x] = (p & 0xff00) as u16;
            self.rgb[2][x] = ((p & 0xff) << 8) as u16;
            self.through[x] = ((255 - (p >> 24)) * 257) as u16;
        }
    }
}

#[inline(always)]
fn blend_row(bg: &[[u16; TW]; 3], over: &Over, noise: &[u8; TW], out: &mut [u32; TW]) {
    let mut rgb = [[0u16; TW]; 3];
    for c in 0..3 {
        for x in 0..TW {
            let light = (u32::from(bg[c][x] << 2) * u32::from(over.through[x])) >> 16;
            rgb[c][x] = (light as u16)
                .saturating_add(over.rgb[c][x])
                .saturating_add(u16::from(noise[x]));
        }
    }
    for x in 0..TW {
        out[x] = 0xff00_0000
            | (u32::from(rgb[0][x] >> 8) << 16)
            | u32::from(rgb[1][x] & 0xff00)
            | u32::from(rgb[2][x] >> 8);
    }
}

/// Lo mismo, de 16 en 16 píxeles.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn blend_row_avx2(bg: &[[u16; TW]; 3], over: &Over, noise: &[u8; TW], out: &mut [u32; TW]) {
    use std::arch::x86_64::*;
    for x in (0..TW).step_by(16) {
        // SAFETY: `x + 16 <= TW`, el largo de todos los arreglos.
        unsafe {
            let words = |v: &[u16; TW]| _mm256_loadu_si256(v.as_ptr().add(x).cast());
            let grain = _mm256_cvtepu8_epi16(_mm_loadu_si128(noise.as_ptr().add(x).cast()));
            let through = words(&over.through);
            let light = |c: usize| {
                let v = _mm256_mulhi_epu16(_mm256_slli_epi16::<2>(words(&bg[c])), through);
                _mm256_adds_epu16(_mm256_adds_epu16(v, words(&over.rgb[c])), grain)
            };
            let high = _mm256_set1_epi16(0xff00_u16 as i16);
            let ar = _mm256_or_si256(high, _mm256_srli_epi16::<8>(light(0)));
            let gb = _mm256_or_si256(
                _mm256_and_si256(high, light(1)),
                _mm256_srli_epi16::<8>(light(2)),
            );
            let (a, b) = (_mm256_unpacklo_epi16(gb, ar), _mm256_unpackhi_epi16(gb, ar));
            let to = out.as_mut_ptr().add(x).cast::<__m256i>();
            _mm256_storeu_si256(to, _mm256_permute2x128_si256::<0x20>(a, b));
            _mm256_storeu_si256(to.add(1), _mm256_permute2x128_si256::<0x31>(a, b));
        }
    }
}

#[inline(always)]
fn blend_impl(
    bg: &Block,
    tile: &Tile,
    noise: &Noise,
    out: &mut [[u32; TW]; TH],
    blend_row: impl Fn(&[[u16; TW]; 3], &Over, &[u8; TW], &mut [u32; TW]),
) {
    match tile {
        Tile::Frozen => {}
        Tile::Flat(color) => {
            let over = Over::new(*color);
            for y in 0..TH {
                blend_row(&bg.0[y], &over, &noise.0[y], &mut out[y]);
            }
        }
        Tile::Runs(words) => {
            let mut over = Over::new(0);
            let mut words = &words[..];
            for y in 0..TH {
                let mut x = 0;
                while x < TW {
                    let head = words[0];
                    words = &words[1..];
                    if head == SAME {
                        break;
                    }
                    let n = (head & 0xff) as usize;
                    if head & UNIFORM != 0 {
                        over.fill(x, x + n, words[0]);
                        words = &words[1..];
                    } else {
                        over.literal(x, &words[..n]);
                        words = &words[n..];
                    }
                    x += n;
                }
                blend_row(&bg.0[y], &over, &noise.0[y], &mut out[y]);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn blend_avx2(bg: &Block, tile: &Tile, noise: &Noise, out: &mut [[u32; TW]; TH]) {
    blend_impl(bg, tile, noise, out, |a, b, c, d| {
        blend_row_avx2(a, b, c, d)
    });
}

fn blend(bg: &Block, tile: &Tile, noise: &Noise, out: &mut [[u32; TW]; TH]) {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        // SAFETY: acaba de comprobarse que la CPU tiene AVX2.
        return unsafe { blend_avx2(bg, tile, noise, out) };
    }
    blend_impl(bg, tile, noise, out, blend_row);
}

/// Tramado fijo (ruido de gradiente intercalado): reparte los decimales entre
/// píxeles vecinos, siempre igual, para que un degradado oscuro no haga
/// escalones ni parpadee.
struct Noise([[u8; TW]; TH]);

pub(crate) fn grain(x: usize, y: usize) -> f32 {
    let v = 0.067_110_56 * x as f32 + 0.005_837_15 * y as f32;
    (52.982_918 * v.fract()).fract()
}

/// Lo que costó y pintó un paso.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    pub tiles: usize,
    pub copies: usize,
}

pub struct Painter {
    width: usize,
    height: usize,
    cols: usize,
    rows: usize,
    tiles: Vec<Tile>,
    words: usize,
    /// Guardar la interfaz (solo hace falta si el fondo se mueve).
    keep: bool,
    step: u32,
    /// Baldosas que pintó Slint desde el último paso.
    touched: usize,
    scratch: Vec<u32>,
    block: Box<Block>,
    noise: Box<Noise>,
}

impl Default for Painter {
    fn default() -> Self {
        Painter {
            width: 0,
            height: 0,
            cols: 0,
            rows: 0,
            tiles: Vec::new(),
            words: 0,
            keep: false,
            step: 0,
            touched: 0,
            scratch: Vec::new(),
            block: Box::default(),
            noise: Box::new(Noise(std::array::from_fn(|y| {
                std::array::from_fn(|x| (grain(x, y) * 255.99) as u8)
            }))),
        }
    }
}

impl Painter {
    /// La ventana mide esto. Con otro tamaño hay que volver a pintarla entera.
    pub fn resize(&mut self, width: usize, height: usize) {
        if (self.width, self.height) != (width, height) {
            (self.width, self.height) = (width, height);
            (self.cols, self.rows) = (width.div_ceil(TW), height.div_ceil(TH));
            self.forget();
        }
    }

    /// Guarda o no la interfaz. Al empezar a guardarla, la ventana entera
    /// tiene que volver a pasar por `compose`. Devuelve si cambió.
    pub fn set_keep(&mut self, keep: bool) -> bool {
        if self.keep == keep {
            return false;
        }
        self.keep = keep;
        self.forget();
        true
    }

    fn forget(&mut self) {
        self.tiles = Vec::new();
        self.scratch = Vec::new();
        self.words = 0;
        if self.keep {
            self.tiles
                .resize_with(self.cols * self.rows, || Tile::Frozen);
        }
    }

    /// Bytes de la interfaz guardada.
    pub fn bytes(&self) -> usize {
        self.words * 4 + self.tiles.capacity() * size_of::<Tile>()
    }

    /// Qué parte de la ventana repintó Slint desde el último paso (0 a 1).
    pub fn take_touched(&mut self) -> f32 {
        let n = std::mem::take(&mut self.touched);
        n as f32 / (self.cols * self.rows).max(1) as f32
    }

    /// `pixels` (filas de `stride`) es la interfaz en un rectángulo de
    /// baldosas enteras, sobre transparente. Sale con el fondo debajo.
    pub fn compose(
        &mut self,
        source: &mut dyn Source,
        pixels: &mut [u32],
        stride: usize,
        (x, y, w, h): (usize, usize, usize, usize),
    ) {
        debug_assert!(x.is_multiple_of(TW) && y.is_multiple_of(TH));
        let mut ui = [[0u32; TW]; TH];
        for row in y / TH..(y + h).div_ceil(TH) {
            for col in x / TW..(x + w).div_ceil(TW) {
                let (x0, y0) = (col * TW - x, row * TH - y);
                let (tw, th) = (TW.min(w - x0), TH.min(h - y0));
                for (j, line) in ui.iter_mut().enumerate() {
                    // Fuera de la ventana se repite el último píxel.
                    let from = (y0 + j.min(th - 1)) * stride + x0;
                    let src = &pixels[from..from + tw];
                    line[..tw].copy_from_slice(src);
                    line[tw..].fill(src[tw - 1]);
                }
                self.touched += 1;
                let mut tile = encode(&ui, &mut self.scratch);
                if !matches!(tile, Tile::Frozen) {
                    source.tile(col, row, &mut self.block);
                    blend(&self.block, &tile, &self.noise, &mut ui);
                    for (j, line) in ui[..th].iter().enumerate() {
                        let to = (y0 + j) * stride + x0;
                        pixels[to..to + tw].copy_from_slice(&line[..tw]);
                    }
                }
                if let Some(slot) = self.tiles.get_mut(row * self.cols + col) {
                    let size = |t: &Tile| match t {
                        Tile::Runs(words) => words.len(),
                        _ => 0,
                    };
                    self.words -= size(slot);
                    if self.words + size(&tile) > MAX_WORDS {
                        tile = Tile::Frozen;
                    }
                    self.words += size(&tile);
                    *slot = tile;
                }
            }
        }
    }

    /// Los tramos de una fila de baldosas que toca pintar en este paso.
    fn due(&self, source: &dyn Source, row: usize, fps: u32) -> Runs {
        let tiles = &self.tiles[row * self.cols..][..self.cols];
        let mut runs = Runs::default();
        for (col, tile) in tiles.iter().enumerate() {
            let every = source.every(col, row);
            // Las bandas se turnan: ningún paso las junta todas.
            let turn = self.step.wrapping_add((row / BAND) as u32);
            if every == 0
                || matches!(tile, Tile::Frozen)
                || !turn.is_multiple_of((every * fps / 60).max(1))
            {
                continue;
            }
            let end = runs.last().map_or(0, |r| r.1);
            let full = runs.len == runs.at.len();
            let joins = runs.len > 0
                && (col - end <= GAP || full)
                && !tiles[end..col].iter().any(|t| matches!(t, Tile::Frozen));
            if joins {
                runs.at[runs.len - 1].1 = col + 1;
            } else if !full {
                runs.at[runs.len] = (col, col + 1);
                runs.len += 1;
            }
        }
        runs
    }

    /// Un paso del fondo, a `fps`: pinta en `band` lo que cambió y lo entrega
    /// a `present` (píxeles, ancho de sus filas, x, y, ancho, alto).
    #[allow(clippy::type_complexity)]
    pub fn frame(
        &mut self,
        source: &mut dyn Source,
        fps: u32,
        band: &mut Vec<u32>,
        present: &mut dyn FnMut(&[u32], usize, usize, usize, usize, usize),
    ) -> Work {
        let mut work = Work::default();
        if self.tiles.is_empty() {
            return work;
        }
        band.resize(self.width * TH * BAND, 0);
        self.step = self.step.wrapping_add(1);
        for top in (0..self.rows).step_by(BAND) {
            let rows = top..(top + BAND).min(self.rows);
            let mut runs: [Runs; BAND] = Default::default();
            for row in rows.clone() {
                runs[row - top] = self.due(source, row, fps);
            }
            let each = || runs.iter().flat_map(|r| &r.at[..r.len]);
            let copies = each().count();
            let from = each().map(|r| r.0).min().unwrap_or(0);
            let to = each().map(|r| r.1).max().unwrap_or(0);
            let spare = (to - from) * rows.len() - each().map(|r| r.1 - r.0).sum::<usize>();
            // Una copia grande a la ventana cuesta menos que varias pequeñas,
            // aunque haya que pintar alguna baldosa de más.
            let whole = copies > 1
                && spare <= SPARE * (copies - 1)
                && !rows.clone().any(|row| {
                    let tiles = &self.tiles[row * self.cols..][from..to];
                    tiles.iter().any(|t| matches!(t, Tile::Frozen))
                });
            let y = top * TH;
            if whole {
                for row in rows.clone() {
                    self.paint(source, row, (from, to), (row - top) * TH, band);
                }
                work.tiles += (to - from) * rows.len();
                work.copies += 1;
                let (x, h) = (from * TW, (rows.end * TH).min(self.height) - y);
                let w = (to * TW).min(self.width) - x;
                present(band, self.width, x, y, w, h);
                continue;
            }
            for row in rows {
                let list = &runs[row - top];
                for &(from, to) in &list.at[..list.len] {
                    self.paint(source, row, (from, to), 0, band);
                    let (x, y) = (from * TW, row * TH);
                    let w = (to * TW).min(self.width) - x;
                    present(band, self.width, x, y, w, TH.min(self.height - y));
                    work.tiles += to - from;
                    work.copies += 1;
                }
            }
        }
        work
    }

    /// Pinta unas baldosas seguidas en `band`, desde su línea `line`.
    fn paint(
        &mut self,
        source: &mut dyn Source,
        row: usize,
        (from, to): (usize, usize),
        line: usize,
        band: &mut [u32],
    ) {
        let mut out = [[0u32; TW]; TH];
        for col in from..to {
            source.tile(col, row, &mut self.block);
            let tile = &self.tiles[row * self.cols + col];
            blend(&self.block, tile, &self.noise, &mut out);
            let x = col * TW;
            let w = TW.min(self.width - x);
            for (j, px) in out.iter().enumerate() {
                band[(line + j) * self.width + x..][..w].copy_from_slice(&px[..w]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un gris que se puede cambiar.
    struct Gray(u16, u32);
    impl Source for Gray {
        fn every(&self, _: usize, _: usize) -> u32 {
            self.1
        }
        fn tile(&mut self, _: usize, _: usize, out: &mut Block) {
            out.0 = [[[self.0 << 6; TW]; 3]; TH];
        }
    }

    /// Interfaz de 150×40: panel, texto, foto opaca y hueco transparente.
    fn ui() -> Vec<u32> {
        let mut v = vec![0x4c00_0000; 150 * 40];
        for y in 0..40 {
            for x in 0..150 {
                let p = &mut v[y * 150 + x];
                if x < 10 {
                    *p = 0;
                } else if (70..80).contains(&x) && (3..12).contains(&y) {
                    *p = 0x0101_0101 * ((x * 7 + y * 3) % 200) as u32;
                } else if x >= 128 && y < 16 {
                    *p = 0xff10_2030 + x as u32;
                }
            }
        }
        v
    }

    #[test]
    fn frames_repaint_only_what_moves_and_match_a_full_repaint() {
        let mut p = Painter::default();
        p.resize(150, 40);
        assert!(p.set_keep(true) && !p.set_keep(true));
        let all = (0, 0, 150, 40);
        let mut window = ui();
        p.compose(&mut Gray(100, 1), &mut window, 150, all);
        assert_eq!(p.take_touched(), 1.);
        assert_eq!(p.take_touched(), 0.);
        // Transparente: el gris; panel al 30 %: 70; foto: intacta.
        let gray = |p: u32| (p & 0xff) as i32;
        assert!((99..=100).contains(&gray(window[0])));
        assert!((69..=70).contains(&gray(window[30])), "{}", window[30]);
        assert_eq!(window[140], 0xff10_2030 + 140);
        let step = |p: &mut Painter, src: &mut Gray, window: &mut Vec<u32>| {
            p.frame(src, 60, &mut Vec::new(), &mut |px, stride, x, y, w, h| {
                for j in 0..h {
                    window[(y + j) * 150 + x..][..w].copy_from_slice(&px[j * stride + x..][..w]);
                }
            })
        };
        let work = step(&mut p, &mut Gray(200, 1), &mut window);
        // 3×3 baldosas menos la foto, que obliga a una copia por fila.
        assert_eq!((work.tiles, work.copies), (8, 3));
        // Sin ella, la banda entera va en una.
        let mut plain = Painter::default();
        plain.resize(150, 70);
        plain.set_keep(true);
        let mut px = vec![0; 150 * 70];
        plain.compose(&mut Gray(1, 1), &mut px, 150, (0, 0, 150, 70));
        let mut rects = Vec::new();
        plain.frame(
            &mut Gray(7, 1),
            60,
            &mut Vec::new(),
            &mut |px, w, x, y, rw, h| {
                assert!(px[..w * h].iter().all(|p| p & 0xff == 7 || p & 0xff == 6));
                rects.push((x, y, rw, h));
            },
        );
        assert_eq!(rects, [(0, 0, 150, 64), (0, 64, 150, 6)]);
        let mut fresh = ui();
        let mut q = Painter::default();
        q.resize(150, 40);
        q.compose(&mut Gray(200, 1), &mut fresh, 150, all);
        assert!(window == fresh);
        // Sin guardar no hay nada que mover, y no ocupa.
        assert_eq!(step(&mut q, &mut Gray(9, 1), &mut fresh), Work::default());
        assert_eq!(q.bytes(), 0);
        // Quieto o a un paso de cada cuatro.
        assert_eq!(step(&mut p, &mut Gray(1, 0), &mut window).tiles, 0);
        let slow: usize = (0..4)
            .map(|_| step(&mut p, &mut Gray(1, 4), &mut window).tiles)
            .sum();
        assert_eq!(slow, 8);
        // Otro tamaño: nada hasta volver a pintar.
        p.resize(200, 40);
        assert_eq!(step(&mut p, &mut Gray(1, 1), &mut window).tiles, 0);
    }

    #[test]
    fn tiles_survive_the_encoding() {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 16
        };
        for round in 0..200 {
            let mut rows = [[0x1111_1111u32; TW]; TH];
            for row in &mut rows {
                if next() % 3 > 0 {
                    let (a, b) = (next() as usize % TW, next() as usize % TW);
                    for p in &mut row[a.min(b)..=a.max(b)] {
                        *p = (next() % [2, 9000][round % 2]) * 0x0001_0101;
                    }
                }
            }
            let tile = encode(&rows, &mut Vec::new());
            // Sobre negro y sin tramado sale el mismo color.
            let mut out = [[0; TW]; TH];
            let noise = Noise([[0; TW]; TH]);
            blend(&Block::default(), &tile, &noise, &mut out);
            let mut slow = out;
            blend_impl(&Block::default(), &tile, &noise, &mut slow, blend_row);
            assert!(out == slow);
            for (a, b) in rows.iter().flatten().zip(out.iter().flatten()) {
                assert_eq!(a | 0xff00_0000, *b);
            }
        }
    }

    #[test]
    fn dither_hides_the_steps_of_a_dark_gradient() {
        // 10,25 de 255: una cuarta parte de los píxeles sube a 11.
        let bg = Block([[[(10 << 6) + 16; TW]; 3]; TH]);
        let mut out = [[0; TW]; TH];
        let p = Painter::default();
        blend(&bg, &Tile::Flat(0), &p.noise, &mut out);
        let up = out.iter().flatten().filter(|p| *p & 0xff == 11).count();
        let all = out
            .iter()
            .flatten()
            .all(|p| (10..=11).contains(&(p & 0xff)));
        assert!(all && (200..320).contains(&up), "{up}");
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn the_fast_blend_matches_the_plain_one() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let mut n = 1u32;
        let mut rand = || {
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            n >> 8
        };
        for _ in 0..50 {
            let bg: [[u16; TW]; 3] =
                std::array::from_fn(|_| std::array::from_fn(|_| (rand() % 16321) as u16));
            let mut over = Over::new(0);
            let pixels: [u32; TW] = std::array::from_fn(|_| {
                let a = rand() % 256;
                (a << 24)
                    | ((rand() % (a + 1)) << 16)
                    | ((rand() % (a + 1)) << 8)
                    | (rand() % (a + 1))
            });
            over.literal(0, &pixels);
            let noise: [u8; TW] = std::array::from_fn(|_| rand() as u8);
            let (mut a, mut b) = ([0; TW], [1; TW]);
            blend_row(&bg, &over, &noise, &mut a);
            // SAFETY: acaba de comprobarse que la CPU tiene AVX2.
            unsafe { blend_row_avx2(&bg, &over, &noise, &mut b) };
            assert_eq!(a, b);
        }
    }
}
