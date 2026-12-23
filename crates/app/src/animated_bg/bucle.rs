//! Los `.bucle` de las versiones anteriores, que siguen siendo del usuario:
//! un vídeo como JPEG sueltos y una imagen por tiras. De los fondos con
//! efectos solo queda su imagen. Lo que se importa ahora es un MP4
//! (`import.rs`); las imágenes siguen usando el segundo formato, que se pinta
//! por tiras y nunca está entero en memoria.
//!
//! Enteros en little endian. Vídeo: «DCBUCLE1» · u16 ancho · u16 alto · u16
//! fotogramas · u8 fps · u8 0 · (fotogramas + 1) × u32 con el inicio de cada
//! JPEG RGB (el último es el tamaño del archivo) · los JPEG.
//!
//! Imagen: «DCBUCLE2» · u16 ancho · u16 alto · u16 filas por tira · u8 sin
//! color · u8 mapas · u8 efectos · u8 0 · u16 y u16 de los mapas · u32 bytes
//! de los mapas · un u32 por tira con sus bytes · los efectos (68 bytes cada
//! uno) · los mapas · las tiras, cada una un JPEG RGB o gris.
//!
//! El archivo puede ser de cualquiera: todo se comprueba contra los topes de
//! abajo antes de pedir memoria.

use super::reel::Sink;
use image::ImageDecoder;
use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

pub const LOOP: &[u8; 8] = b"DCBUCLE1";
pub const STILL: &[u8; 8] = b"DCBUCLE2";
/// 2560×1440, o la misma cantidad de píxeles con otra forma.
pub const MAX_PIXELS: usize = 2560 * 1440;
pub const MAX_SIDE: usize = 4096;
/// Filas de cada tira de las imágenes que guarda la app.
const STRIP: u32 = 64;

pub fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn read(mut file: &File, at: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut out = vec![0; len];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut out)?;
    Ok(out)
}

/// Los primeros 8 bytes, que dicen el formato.
pub fn magic(file: &File) -> io::Result<[u8; 8]> {
    read(file, 0, 8)?.try_into().map_err(|_| bad())
}

fn word(head: &[u8], i: usize) -> usize {
    usize::from(u16::from_le_bytes([head[i], head[i + 1]]))
}

fn words(raw: &[u8]) -> Vec<u32> {
    raw.as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect()
}

/// Descomprime un JPEG que tiene que medir `size`. Un fallo con un archivo
/// ajeno es un error: no cierra la app.
fn jpeg(
    packed: &[u8],
    size: (usize, usize),
    color: image::ColorType,
    out: &mut [u8],
) -> io::Result<()> {
    crate::images::catch_decode(|| {
        let jpeg = image::codecs::jpeg::JpegDecoder::new(Cursor::new(packed)).map_err(|_| bad())?;
        let (w, h) = jpeg.dimensions();
        if (w as usize, h as usize) != size
            || jpeg.color_type() != color
            || out.len() as u64 != jpeg.total_bytes()
        {
            return Err(bad());
        }
        jpeg.read_image(out).map_err(|_| bad())
    })
    .unwrap_or_else(|_| Err(bad()))
}

pub struct Bucle {
    file: File,
    index: Vec<u32>,
    pub size: (usize, usize),
    pub fps: u8,
}

impl Bucle {
    pub fn open(file: File) -> io::Result<Bucle> {
        let len = file.metadata()?.len();
        let head = read(&file, 0, 16)?;
        let size = (word(&head, 8), word(&head, 10));
        let (frames, fps) = (word(&head, 12), head[14]);
        if &head[..8] != LOOP
            || size.0.min(size.1) == 0
            || size.0.max(size.1) > 1280
            || size.0 * size.1 > 1280 * 720
            || !(1..=1800).contains(&frames)
            || !(1..=60).contains(&fps)
        {
            return Err(bad());
        }
        let index = words(&read(&file, 16, (frames + 1) * 4)?);
        let sizes = index
            .windows(2)
            .all(|w| w[1] > w[0] && w[1] - w[0] <= 512 << 10);
        if !sizes || index[0] as usize != 16 + index.len() * 4 || u64::from(index[frames]) != len {
            return Err(bad());
        }
        Ok(Bucle {
            file,
            index,
            size,
            fps,
        })
    }

    pub fn frames(&self) -> usize {
        self.index.len() - 1
    }

    /// Descomprime el fotograma `i` en `out` (ancho × alto × 3 bytes).
    pub fn frame(&mut self, i: usize, out: &mut [u8]) -> io::Result<()> {
        let (a, b) = (self.index[i], self.index[i + 1]);
        let packed = read(&self.file, a.into(), (b - a) as usize)?;
        jpeg(&packed, self.size, image::ColorType::Rgb8, out)
    }
}

pub struct Still {
    file: File,
    pub size: (usize, usize),
    strip: usize,
    gray: bool,
    /// Dónde está cada tira: inicio y bytes.
    strips: Vec<(u64, u32)>,
}

impl Still {
    pub fn open(file: File) -> io::Result<Still> {
        let head = read(&file, 0, 26)?;
        let (size, strip) = ((word(&head, 8), word(&head, 10)), word(&head, 12));
        let effects = usize::from(head[16]);
        let maps = u32::from_le_bytes([head[22], head[23], head[24], head[25]]);
        if &head[..8] != STILL
            || size.0.min(size.1) < 2
            || size.0.max(size.1) > MAX_SIDE
            || size.0 * size.1 > MAX_PIXELS
            || !(8..=256).contains(&strip)
        {
            return Err(bad());
        }
        let sizes = words(&read(&file, 26, size.1.div_ceil(strip) * 4)?);
        let mut at = 26 + sizes.len() as u64 * 4 + effects as u64 * 68 + u64::from(maps);
        let strips: Vec<(u64, u32)> = sizes
            .iter()
            .map(|&n| {
                at += u64::from(n);
                (at - u64::from(n), n)
            })
            .collect();
        if at != file.metadata()?.len() || sizes.iter().any(|n| !(1..=1 << 20).contains(n)) {
            return Err(bad());
        }
        Ok(Still {
            file,
            size,
            strip,
            gray: head[14] != 0,
            strips,
        })
    }

    pub fn paint(&self, sink: &mut Sink) -> io::Result<()> {
        let (w, h) = self.size;
        let mut rgb = Vec::new();
        for (i, &(at, len)) in self.strips.iter().enumerate() {
            let rows = self.strip.min(h - i * self.strip);
            let packed = read(&self.file, at, len as usize)?;
            if self.gray {
                let mut gray = vec![0; w * rows];
                jpeg(&packed, (w, rows), image::ColorType::L8, &mut gray)?;
                rgb.clear();
                rgb.extend(gray.iter().flat_map(|v| [*v; 3]));
            } else {
                rgb.resize(w * rows * 3, 0);
                jpeg(&packed, (w, rows), image::ColorType::Rgb8, &mut rgb)?;
            }
            sink.rgb(&rgb, w, i * self.strip);
        }
        Ok(())
    }
}

/// Guarda una imagen del usuario en el segundo formato, sin efectos.
pub fn write_still(mut out: impl Write, image: &image::RgbImage) -> io::Result<()> {
    let (w, h) = image.dimensions();
    let mut strips = Vec::new();
    for y in (0..h).step_by(STRIP as usize) {
        let rows = STRIP.min(h - y);
        let part = image::imageops::crop_imm(image, 0, y, w, rows).to_image();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 92)
            .encode_image(&part)
            .map_err(|_| bad())?;
        strips.push(jpeg);
    }
    out.write_all(STILL)?;
    for n in [w as u16, h as u16, STRIP as u16] {
        out.write_all(&n.to_le_bytes())?;
    }
    out.write_all(&[0; 12])?;
    for s in &strips {
        out.write_all(&(s.len() as u32).to_le_bytes())?;
    }
    strips.iter().try_for_each(|s| out.write_all(s))?;
    out.flush()
}

#[cfg(test)]
pub mod tests {
    use super::super::reel::band;
    use super::*;
    use dl_pixels::film::Area;

    /// Un bucle pequeño con un fotograma liso por cada gris.
    pub fn sample(w: u32, h: u32, grays: &[u8]) -> Vec<u8> {
        let frames: Vec<Vec<u8>> = grays
            .iter()
            .map(|&g| {
                let mut one = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut one, 90)
                    .encode_image(&image::RgbImage::from_pixel(w, h, image::Rgb([g; 3])))
                    .unwrap();
                one
            })
            .collect();
        let mut out = LOOP.to_vec();
        for n in [w as u16, h as u16, grays.len() as u16] {
            out.extend(n.to_le_bytes());
        }
        out.extend([15, 0]);
        let mut at = 16 + 4 * (frames.len() as u32 + 1);
        for f in &frames {
            out.extend(at.to_le_bytes());
            at += f.len() as u32;
        }
        out.extend(at.to_le_bytes());
        frames.iter().for_each(|f| out.extend(f));
        out
    }

    fn file(name: &str, data: &[u8]) -> File {
        let path = std::env::temp_dir().join(format!("discol-{name}-{}", std::process::id()));
        std::fs::write(&path, data).unwrap();
        File::open(path).unwrap()
    }

    #[test]
    fn old_loops_and_stills_still_open() {
        let mut b = Bucle::open(file("bucle", &sample(8, 6, &[20, 200]))).unwrap();
        assert_eq!((b.size, b.fps, b.frames()), ((8, 6), 15, 2));
        let mut rgb = vec![0; 8 * 6 * 3];
        b.frame(1, &mut rgb).unwrap();
        assert!(rgb.iter().all(|v| v.abs_diff(200) < 4));

        let mut data = Vec::new();
        let picture = image::RgbImage::from_fn(30, 150, |_, y| image::Rgb([y as u8, 0, 0]));
        write_still(&mut data, &picture).unwrap();
        let still = Still::open(file("imagen", &data)).unwrap();
        assert_eq!(still.size, (30, 150));
        let mut rows = 0;
        let mut out = |a: Area, px: &[u32]| {
            assert_eq!((a.x, a.y, a.w), (0, rows, 30));
            assert!((px[0] >> 16 & 255).abs_diff(a.y as u32) < 12);
            rows += a.h;
        };
        still
            .paint(&mut Sink {
                band: &mut band(30),
                out: &mut out,
            })
            .unwrap();
        assert_eq!(rows, 150);
    }

    #[test]
    fn whatever_is_broken_is_an_error() {
        let good = sample(8, 6, &[20, 200]);
        let mut still = Vec::new();
        write_still(&mut still, &image::RgbImage::new(20, 90)).unwrap();
        for (i, data) in [&good, &still].into_iter().enumerate() {
            for cut in [0, 7, 15, 25, 40, data.len() - 1] {
                let f = file(&format!("roto{i}-{cut}"), &data[..cut]);
                assert!(Bucle::open(f.try_clone().unwrap()).is_err() && Still::open(f).is_err());
            }
            let mut huge = data.clone();
            huge[8..12].fill(255);
            let f = file(&format!("grande{i}"), &huge);
            assert!(Bucle::open(f.try_clone().unwrap()).is_err() && Still::open(f).is_err());
        }
    }
}
