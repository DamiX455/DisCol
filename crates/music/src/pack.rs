//! Los fotogramas de Lily (`crates/app/res/lily`, ver `FORMATO.md`).
//!
//! Van dentro del programa y se leen de su propia imagen en disco: Windows
//! solo trae las páginas del fotograma que se pinta y las suelta cuando
//! hacen falta. Aquí nunca hay más de un fotograma sin comprimir.

use std::io::Cursor;

use image::{ImageDecoder, codecs::webp::WebPDecoder};

pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 384;
/// RGBA de un fotograma.
pub const BYTES: usize = WIDTH * HEIGHT * 4;
/// Lo que puede ocupar un fotograma comprimido.
const MAX_BLOCK: usize = 128 * 1024;
const HEAD: usize = 16;
const RECORD: usize = 48;

/// Los trajes, en el orden del armario.
pub const OUTFITS: [&str; 8] = [
    "base",
    "rock",
    "lofi",
    "electronica",
    "clasica",
    "navidad",
    "halloween",
    "verano",
];
/// Peinados y accesorios. Solo los lleva el traje `base`.
pub const EXTRAS: [&str; 6] = ["coleta", "trenzas", "gafas", "gorro", "auriculares", "lazo"];

/// Un atlas ya comprobado.
#[derive(Clone, Copy)]
pub struct Pack {
    data: &'static [u8],
    clips: usize,
    frames: usize,
}

/// Dónde está un clip dentro de su atlas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clip {
    pub first: u32,
    pub count: u16,
    pub beats: u16,
    /// Sentada en un banco: en la app se sienta sobre la carátula, así que
    /// el banco se borra al pintarla.
    pub seated: bool,
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        data.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

impl Pack {
    pub fn new(data: &'static [u8]) -> Option<Self> {
        let (width, height) = (u16_at(data, 6)?, u16_at(data, 8)?);
        if data.get(..4)? != b"LILY"
            || u16_at(data, 4)? != 1
            || (usize::from(width), usize::from(height)) != (WIDTH, HEIGHT)
        {
            return None;
        }
        let pack = Self {
            data,
            clips: usize::from(u16_at(data, 12)?),
            frames: usize::from(u16_at(data, 14)?),
        };
        (pack.blocks() <= data.len()).then_some(pack)
    }

    /// Donde empiezan las imágenes.
    fn blocks(&self) -> usize {
        HEAD + RECORD * self.clips + 8 * self.frames
    }

    pub fn clip(&self, name: &str) -> Option<Clip> {
        (0..self.clips).find_map(|i| {
            let at = HEAD + RECORD * i;
            let label = self.data.get(at..at + 40)?;
            let end = label.iter().position(|b| *b == 0).unwrap_or(40);
            (&label[..end] == name.as_bytes()).then_some(())?;
            let clip = Clip {
                first: u32_at(self.data, at + 40)?,
                count: u16_at(self.data, at + 44)?,
                beats: u16_at(self.data, at + 46)?,
                seated: name.ends_with("sentada") || name.ends_with("dormida"),
            };
            let last = u64::from(clip.first) + u64::from(clip.count);
            (clip.count > 0 && last <= self.frames as u64).then_some(clip)
        })
    }

    /// El WebP de un fotograma, sin copiarlo.
    pub fn block(&self, clip: Clip, frame: u16) -> Option<&'static [u8]> {
        if frame >= clip.count {
            return None;
        }
        let entry = HEAD
            + RECORD * self.clips
            + 8 * usize::try_from(clip.first)
                .ok()?
                .checked_add(frame.into())?;
        let at = usize::try_from(u32_at(self.data, entry)?).ok()?;
        let len = usize::try_from(u32_at(self.data, entry + 4)?).ok()?;
        if at < self.blocks() || len == 0 || len > MAX_BLOCK {
            return None;
        }
        self.data.get(at..at.checked_add(len)?)
    }

    /// Descomprime un fotograma en `out` ([`BYTES`] bytes), con el color ya
    /// multiplicado por su alfa: así se reduce y se mezcla sin bordes claros.
    pub fn paint(&self, clip: Clip, frame: u16, out: &mut [u8]) -> Option<()> {
        if out.len() != BYTES {
            return None;
        }
        let decoder = WebPDecoder::new(Cursor::new(self.block(clip, frame)?)).ok()?;
        if decoder.dimensions() != (WIDTH as u32, HEIGHT as u32)
            || decoder.color_type() != image::ColorType::Rgba8
        {
            return None;
        }
        decoder.read_image(out).ok()?;
        if clip.seated {
            unseat(out);
        }
        for p in out.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            if a < 255 {
                for c in &mut p[..3] {
                    *c = ((u32::from(*c) * a + 127) / 255) as u8;
                }
            }
        }
        Some(())
    }
}

/// Quita el banco: el asiento, que asoma a los lados donde no hay brazo, y
/// las patas, que se ven junto a las piernas bajo la falda.
fn unseat(out: &mut [u8]) {
    for x in 0..WIDTH {
        if out[(242 * WIDTH + x) * 4 + 3] < 40 {
            for y in 243..254 {
                out[(y * WIDTH + x) * 4..][..4].fill(0);
            }
        }
    }
    for (y, row) in out
        .as_chunks_mut::<{ WIDTH * 4 }>()
        .0
        .iter_mut()
        .enumerate()
        .skip(307)
    {
        // Los zapatos son más anchos que las piernas.
        let (left, right) = if y < 346 { (105, 151) } else { (102, 154) };
        row[..left * 4].fill(0);
        row[right * 4..].fill(0);
    }
}

/// Reduce `from` ([`WIDTH`]×[`HEIGHT`], alfa ya multiplicado) a `to`, de
/// `w`×`h`, promediando lo que cae en cada punto. El renderizador por
/// software elige un punto de cada dos y Lily saldría con dientes.
pub fn shrink(from: &[u8], to: &mut [u8], w: usize, h: usize) -> bool {
    if from.len() != BYTES || w == 0 || h == 0 || w > WIDTH || h > HEIGHT || to.len() != w * h * 4 {
        return false;
    }
    if (w, h) == (WIDTH, HEIGHT) {
        to.copy_from_slice(from);
        return true;
    }
    // Trozos en 8 bits de fracción: cada columna de salida cubre de `x0` a `x1`.
    let span = |i: usize, n: usize, full: usize| (i * full * 256 / n, (i + 1) * full * 256 / n);
    // Los pesos de una columna son los mismos en todas las filas.
    let columns: Vec<(usize, usize)> = (0..w).map(|x| span(x, w, WIDTH)).collect();
    let mut sums = vec![[0u64; 4]; w];
    for y in 0..h {
        let (y0, y1) = span(y, h, HEIGHT);
        sums.fill([0; 4]);
        for row in y0 / 256..y1.div_ceil(256).min(HEIGHT) {
            let weight = (y1.min((row + 1) * 256) - y0.max(row * 256)) as u64;
            let line = &from[row * WIDTH * 4..][..WIDTH * 4];
            for (sum, &(x0, x1)) in sums.iter_mut().zip(&columns) {
                for column in x0 / 256..x1.div_ceil(256).min(WIDTH) {
                    let part = weight * (x1.min((column + 1) * 256) - x0.max(column * 256)) as u64;
                    let p = &line[column * 4..][..4];
                    for (s, c) in sum.iter_mut().zip(p) {
                        *s += part * u64::from(*c);
                    }
                }
            }
        }
        for ((x, sum), &(x0, x1)) in sums.iter().enumerate().zip(&columns) {
            let area = ((x1 - x0) * (y1 - y0)) as u64;
            let p = &mut to[(y * w + x) * 4..][..4];
            for (c, s) in p.iter_mut().zip(sum) {
                *c = ((s + area / 2) / area) as u8;
            }
        }
    }
    true
}

/// Lee un clip de `outfit`; `extra` solo cuenta con el traje `base`.
/// Si falta algo, el traje normal.
pub fn find(outfit: &str, extra: &str, clip: &str) -> Option<(Pack, Clip)> {
    let own = || {
        let pack = pack(outfit)?;
        let named = (outfit == "base" && EXTRAS.contains(&extra))
            .then(|| pack.clip(&format!("{extra}/{clip}")))
            .flatten();
        Some((pack, named.or_else(|| pack.clip(clip))?))
    };
    own().or_else(|| {
        let pack = pack("base")?;
        Some((pack, pack.clip(clip)?))
    })
}

/// El atlas de un traje, dentro del programa.
pub fn pack(outfit: &str) -> Option<Pack> {
    macro_rules! packs {
        ($($name:literal),*) => {
            match outfit {
                $($name => &include_bytes!(concat!("../../app/res/lily/", $name, ".lily"))[..],)*
                _ => return None,
            }
        };
    }
    Pack::new(packs!(
        "base",
        "rock",
        "lofi",
        "electronica",
        "clasica",
        "navidad",
        "halloween",
        "verano"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lily::CLIPS;

    #[test]
    fn every_outfit_has_every_clip() {
        for outfit in OUTFITS {
            let pack = pack(outfit).unwrap();
            for (name, count) in CLIPS {
                let clip = pack.clip(name).unwrap_or_else(|| panic!("{outfit}/{name}"));
                assert_eq!(clip.count, count, "{outfit}/{name}");
                for frame in 0..clip.count {
                    assert!(pack.block(clip, frame).is_some());
                }
                assert!(pack.block(clip, clip.count).is_none());
            }
        }
        for extra in EXTRAS {
            for (name, count) in CLIPS {
                let (_, clip) = find("base", extra, name).unwrap();
                assert_eq!(clip.count, count, "{extra}/{name}");
                assert_ne!(Some(clip), pack("base").unwrap().clip(name));
            }
        }
        assert!(pack("otro").is_none());
        assert!(pack("rock").unwrap().clip("no-existe").is_none());
    }

    #[test]
    fn a_frame_is_painted_and_shrunk() {
        let (pack, clip) = find("rock", "gafas", "quieta").unwrap();
        let mut full = vec![0; BYTES];
        pack.paint(clip, 0, &mut full).unwrap();
        // Se ve algo, tiene partes transparentes y el color nunca pasa del alfa.
        assert!(full.as_chunks::<4>().0.iter().any(|p| p[3] == 255));
        assert!(full.as_chunks::<4>().0.iter().any(|p| p[3] == 0));
        assert!(
            full.as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|c| *c <= p[3]))
        );
        let mut small = vec![0; 80 * 120 * 4];
        assert!(shrink(&full, &mut small, 80, 120));
        let mean = |b: &[u8]| b.iter().map(|v| u64::from(*v)).sum::<u64>() / b.len() as u64;
        assert!(mean(&full).abs_diff(mean(&small)) <= 1);
        assert!(!shrink(&full, &mut small, 80, 119));
        assert!(!shrink(&full, &mut [], 0, 0));
    }

    /// Para mirarlo: `LILY_TARJETA=carpeta` guarda cómo queda sentada.
    #[test]
    fn she_sits_without_a_stool() {
        let mut out = vec![0; BYTES];
        for (i, outfit) in OUTFITS.iter().enumerate() {
            let (pack, clip) = find(outfit, "", ["sentada", "dormida"][i % 2]).unwrap();
            pack.paint(clip, 5, &mut out).unwrap();
            let solid = |x: usize, y: usize| out[(y * WIDTH + x) * 4 + 3];
            assert_eq!([solid(70, 249), solid(186, 249), solid(97, 340)], [0; 3]);
            // Las piernas y la falda siguen ahí.
            assert!(solid(110, 340) > 200 && solid(128, 280) > 200, "{outfit}");
            if let Some(dir) = std::env::var_os("LILY_TARJETA") {
                let path = std::path::Path::new(&dir).join(format!("sentada-{outfit}.png"));
                image::save_buffer(path, &out, 256, 384, image::ColorType::Rgba8).unwrap();
            }
        }
    }

    #[test]
    fn broken_packs_are_refused() {
        assert!(Pack::new(b"").is_none());
        assert!(Pack::new(b"LILY\x01\0\0\x01\x80\x01\x0c\0\xff\xff\xff\xff").is_none());
        let good: &'static [u8] = include_bytes!("../../app/res/lily/rock.lily");
        assert!(Pack::new(&good[..60]).is_none());
        // Un índice que apunta fuera no se sigue.
        let mut data = good[..64 * 1024].to_vec();
        let clips = usize::from(u16_at(&data, 12).unwrap());
        let entry = HEAD + RECORD * clips;
        data[entry..entry + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let pack = Pack::new(data.leak()).unwrap();
        let clip = Clip {
            first: 0,
            count: 1,
            beats: 0,
            seated: false,
        };
        assert!(pack.block(clip, 0).is_none());
        assert!(pack.paint(clip, 0, &mut vec![0; BYTES]).is_none());
        let far = Clip {
            first: u32::MAX,
            count: u16::MAX,
            beats: 0,
            seated: false,
        };
        assert!(pack.block(far, 9).is_none());
    }
}
