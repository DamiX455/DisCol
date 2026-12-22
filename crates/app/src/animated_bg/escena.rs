//! El segundo formato de los `.bucle`: una imagen nítida y cómo se mueve
//! (`dl_pixels::scene`). Lo crea `tools/escenas.py`.
//!
//! Enteros en little endian: «DCBUCLE2» · u16 ancho · u16 alto · u16 filas
//! por tira · u8 sin color · u8 mapas · u8 efectos · u8 0 · u16 ancho y u16
//! alto de los mapas · u32 bytes de los mapas · un u32 por tira con sus bytes
//! · los efectos (u8 tipo, a, b, p y 16 × f32) · los mapas en un PNG gris,
//! uno debajo de otro · las tiras, cada una un JPEG RGB o gris.
//!
//! El archivo puede ser de cualquiera: todo se comprueba contra los topes de
//! abajo antes de pedir memoria.
use super::bucle::{Source, bad};
use super::pages::Pages;
use dl_pixels::scene::{Effect, MAX_EFFECTS, MAX_MAPS, Maps, PARAMS, Scene};
use dl_pixels::still;
use image::ImageDecoder;
use std::io::{self, Cursor, Write};

const MAGIC: &[u8; 8] = b"DCBUCLE2";
const HEAD: usize = 26;
const EFFECT: usize = 4 + PARAMS * 4;
/// 2560×1440, o la misma cantidad de píxeles con otra forma.
pub const MAX_PIXELS: u32 = 2560 * 1440;
pub const MAX_SIDE: u32 = 4096;
const MAX_MAP: u32 = 384;
const MAX_STRIP: u32 = 1 << 20;
const MAX_MAPS_BYTES: u32 = 2 << 20;
/// Filas de cada tira de las imágenes que guarda la app.
const STRIP: u32 = 64;

pub struct Escena {
    source: Source,
    pub width: u32,
    pub height: u32,
    strip: u32,
    gray: bool,
    map: (u32, u32, u32),
    /// Dónde están los mapas y cada tira: inicio y bytes.
    maps_at: (u64, u32),
    strips: Vec<(u64, u32)>,
    effects: Vec<Effect>,
}

impl Escena {
    pub fn open(source: Source) -> io::Result<Escena> {
        let len = source.len()?;
        let mut buffer = Vec::new();
        let head: [u8; HEAD] = source
            .read(0, HEAD, &mut buffer)?
            .try_into()
            .map_err(|_| bad())?;
        let word = |i: usize| u32::from(u16::from_le_bytes([head[i], head[i + 1]]));
        let (width, height, strip) = (word(8), word(10), word(12));
        let (count, effects) = (u32::from(head[15]), usize::from(head[16]));
        let map = (word(18), word(20), count);
        let maps_len = u32::from_le_bytes([head[22], head[23], head[24], head[25]]);
        if &head[..8] != MAGIC
            || width < 2
            || height < 2
            || width.max(height) > MAX_SIDE
            || width * height > MAX_PIXELS
            || !(8..=256).contains(&strip)
            || count as usize > MAX_MAPS
            || effects > MAX_EFFECTS
            || map.0.max(map.1) > MAX_MAP
            || (count > 0 && map.0 * map.1 == 0)
            || maps_len > MAX_MAPS_BYTES
        {
            return Err(bad());
        }
        let strips = height.div_ceil(strip) as usize;
        let raw = source.read(HEAD as u64, strips * 4 + effects * EFFECT, &mut buffer)?;
        let (sizes, raw_effects) = raw.split_at(strips * 4);
        let mut at = (HEAD + raw.len()) as u64;
        let mut next = |size: u32| {
            at += u64::from(size);
            (at - u64::from(size), size)
        };
        let maps_at = next(maps_len);
        let strips: Vec<(u64, u32)> = sizes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| next(u32::from_le_bytes(*b)))
            .collect();
        let effects: Vec<Effect> = raw_effects
            .as_chunks::<EFFECT>()
            .0
            .iter()
            .map(|b| {
                let v = b[4..].as_chunks::<4>().0;
                Effect {
                    kind: b[0],
                    a: b[1],
                    b: b[2],
                    p: b[3],
                    v: std::array::from_fn(|i| f32::from_le_bytes(v[i])),
                }
            })
            .collect();
        if at != len
            || strips
                .iter()
                .any(|(_, size)| *size == 0 || *size > MAX_STRIP)
            || !effects.iter().all(|e| e.valid(count as usize))
        {
            return Err(bad());
        }
        Ok(Escena {
            source,
            width,
            height,
            strip,
            gray: head[14] != 0,
            map,
            maps_at,
            strips,
            effects,
        })
    }

    fn size(&self) -> (usize, usize) {
        (self.width as usize, self.height as usize)
    }

    /// El movimiento, aún sin imagen.
    pub fn scene(&self) -> io::Result<Scene> {
        let (width, height, count) = self.map;
        let mut data = Vec::new();
        if count > 0 {
            let mut buffer = Vec::new();
            let packed = self
                .source
                .read(self.maps_at.0, self.maps_at.1 as usize, &mut buffer)?;
            data = vec![0; (width * height * count) as usize];
            let png = image::codecs::png::PngDecoder::new(Cursor::new(packed));
            decode(
                png,
                (width, height * count),
                image::ColorType::L8,
                &mut data,
            )?;
        }
        let maps = Maps {
            width: width as usize,
            height: height as usize,
            data,
        };
        Ok(Scene::new(
            self.size(),
            self.gray,
            maps,
            self.effects.clone(),
        ))
    }

    /// La imagen al tamaño de la ventana y oscurecida. Tarda decenas de
    /// milisegundos: se llama desde otro hilo.
    pub fn still(&self, size: (usize, usize), dim: u8) -> io::Result<Pages> {
        self.framed(size, dim, still::Framing::default())
    }
    pub fn framed(
        &self,
        size: (usize, usize),
        dim: u8,
        framing: still::Framing,
    ) -> io::Result<Pages> {
        let mut pages = Pages::new(still::planes_len(size.0, size.1));
        let (mut i, mut packed, mut gray) = (0, Vec::new(), Vec::new());
        let more = |out: &mut Vec<u8>| {
            let Some(&(at, len)) = self.strips.get(i) else {
                return false;
            };
            let rows = self.strip.min(self.height - i as u32 * self.strip);
            i += 1;
            let size = (self.width, rows);
            let n = (self.width * rows) as usize;
            let mut read = || {
                let packed = self.source.read(at, len as usize, &mut packed)?;
                let jpeg = image::codecs::jpeg::JpegDecoder::new(Cursor::new(packed));
                let from = out.len();
                if self.gray {
                    gray.resize(n, 0);
                    decode(jpeg, size, image::ColorType::L8, &mut gray)?;
                    out.extend(gray.iter().flat_map(|v| [*v; 3]));
                    return Ok(());
                }
                out.resize(from + n * 3, 0);
                decode(jpeg, size, image::ColorType::Rgb8, &mut out[from..])
            };
            let done: io::Result<()> = read();
            done.is_ok()
        };
        if still::build_framed(self.size(), size, dim, pages.bytes(), more, framing) {
            if framing.blur > 0 {
                let (w, h) = size;
                let (y, uv) = pages.bytes().split_at_mut(w * h);
                let radius = usize::from(framing.blur);
                soften(y, w, h, 1, radius);
                soften(uv, w.div_ceil(2), h.div_ceil(2), 2, radius.div_ceil(2));
            }
            Ok(pages)
        } else {
            Err(bad())
        }
    }
}

/// Dos pasadas de media móvil con una sola línea auxiliar. U y V se
/// tratan por separado. Se ejecuta al preparar los planos, nunca al pintar.
fn soften(data: &mut [u8], w: usize, h: usize, channels: usize, radius: usize) {
    let mut scratch = vec![0; w.max(h)];
    let mut line = |start: usize, step: usize, n: usize| {
        let mut sum = 0;
        let mut left = 0;
        let mut right = 0;
        for (i, out) in scratch[..n].iter_mut().enumerate() {
            while right < n.min(i + radius + 1) {
                sum += usize::from(data[start + right * step]);
                right += 1;
            }
            while left < i.saturating_sub(radius) {
                sum -= usize::from(data[start + left * step]);
                left += 1;
            }
            *out = (sum / (right - left)) as u8;
        }
        for (i, v) in scratch[..n].iter().enumerate() {
            data[start + i * step] = *v;
        }
    };
    for y in 0..h {
        for c in 0..channels {
            line(y * w * channels + c, channels, w);
        }
    }
    for x in 0..w * channels {
        line(x, w * channels, h);
    }
}

#[test]
fn blur_keeps_chroma_channels_separate() {
    let mut data = [0, 220, 120, 220, 0, 220];
    soften(&mut data, 3, 1, 2, 1);
    assert_eq!(data, [60, 220, 40, 220, 60, 220]);
}

/// Un fallo del descompresor con un archivo ajeno no cierra la app.
fn decode<D: ImageDecoder>(
    decoder: image::ImageResult<D>,
    size: (u32, u32),
    color: image::ColorType,
    out: &mut [u8],
) -> io::Result<()> {
    let decoder = decoder.map_err(|_| bad())?;
    if decoder.dimensions() != size
        || decoder.color_type() != color
        || decoder.total_bytes() != out.len() as u64
    {
        return Err(bad());
    }
    crate::images::catch_decode(|| decoder.read_image(out).map_err(|_| bad()))
        .unwrap_or_else(|_| Err(bad()))
}

/// Una imagen fija: una escena sin movimiento.
pub fn write_still(mut out: impl Write, rgb: &image::RgbImage) -> io::Result<()> {
    let (width, height) = rgb.dimensions();
    let row = width as usize * 3;
    let mut strips = Vec::new();
    for lines in rgb.as_raw().chunks(row * STRIP as usize) {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 92)
            .encode(
                lines,
                width,
                (lines.len() / row) as u32,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|_| bad())?;
        strips.push(jpeg);
    }
    out.write_all(MAGIC)?;
    for n in [width as u16, height as u16, STRIP as u16] {
        out.write_all(&n.to_le_bytes())?;
    }
    out.write_all(&[0; HEAD - 14])?;
    for s in &strips {
        out.write_all(&(s.len() as u32).to_le_bytes())?;
    }
    out.write_all(&strips.concat())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Una imagen lisa con una luz que late en toda ella.
    pub fn sample(w: u32, h: u32, gray: u8) -> Vec<u8> {
        let mut out = Vec::new();
        write_still(
            &mut out,
            &image::RgbImage::from_pixel(w, h, image::Rgb([gray; 3])),
        )
        .unwrap();
        let mut png = Vec::new();
        image::ImageEncoder::write_image(
            image::codecs::png::PngEncoder::new(&mut png),
            &[255; 4],
            2,
            2,
            image::ExtendedColorType::L8,
        )
        .unwrap();
        out[15] = 1;
        out[16] = 1;
        out[18] = 2;
        out[20] = 2;
        out[22..26].copy_from_slice(&(png.len() as u32).to_le_bytes());
        let mut extra = vec![dl_pixels::scene::PULSE, 1, 0, 0];
        for i in 0..PARAMS {
            let v: f32 = [0.5, 0., 1.].get(i).copied().unwrap_or(0.);
            extra.extend(v.to_le_bytes());
        }
        extra.extend(png);
        let at = HEAD + 4 * h.div_ceil(STRIP) as usize;
        out.splice(at..at, extra);
        out
    }

    fn open(data: Vec<u8>) -> io::Result<Escena> {
        Escena::open(Source::Built(data.leak()))
    }

    #[test]
    fn reads_the_picture_and_its_motion() {
        let e = open(sample(100, 150, 200)).unwrap();
        assert_eq!((e.width, e.height, e.strips.len()), (100, 150, 3));
        let scene = e.scene().unwrap();
        assert!(scene.moves());
        let pages = e.still((64, 48), 0).unwrap();
        let luma = &pages.as_ref()[..64 * 48];
        assert!(luma.iter().all(|v| v.abs_diff(200) <= 2));
        // Una imagen guardada por la app no se mueve.
        let mut still = Vec::new();
        write_still(&mut still, &image::RgbImage::new(30, 20)).unwrap();
        assert!(!open(still).unwrap().scene().unwrap().moves());
    }

    #[test]
    fn broken_or_foreign_files_are_errors() {
        let good = sample(16, 70, 90);
        for n in 0..good.len() {
            assert!(open(good[..n].to_vec()).is_err(), "{n}");
        }
        let with = |at: usize, bytes: &[u8]| {
            let mut v = good.clone();
            v[at..at + bytes.len()].copy_from_slice(bytes);
            v
        };
        for (at, bytes) in [
            (0, &b"RIFF"[..]),
            (8, &[0, 0]),
            (8, &[255, 255]),
            (10, &[255, 255]),
            (12, &[1, 0]),
            (15, &[255]),
            (16, &[255]),
            (18, &[255, 255]),
            (18, &[0, 0]),
            (22, &[255; 4]),
            (26, &[255; 4]),
            // El tipo del efecto, su mapa y un número que no lo es.
            (34, &[77]),
            (35, &[9]),
            (38, &[0, 0, 192, 127]),
        ] {
            assert!(open(with(at, bytes)).is_err(), "{at} {bytes:?}");
        }
        // Basura en cualquier byte: error o imagen rara, nunca un pánico.
        for at in HEAD..good.len() {
            for v in [0, 0x55, 0xff] {
                if let Ok(e) = open(with(at, &[v])) {
                    let _ = e.scene();
                    let _ = e.still((40, 30), 70);
                }
            }
        }
    }
}
