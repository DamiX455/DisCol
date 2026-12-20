//! El formato `.bucle`: un fondo vivo con cada fotograma comprimido aparte
//! y un índice, para tener en memoria uno solo. Lo crea `tools/bucles.py`.
//!
//! Enteros en little endian: «DCBUCLE1» · u16 ancho · u16 alto · u16
//! fotogramas · u8 fps · u8 0 · (fotogramas + 1) × u32 con el inicio de cada
//! JPEG RGB (el último es el tamaño del archivo) · los JPEG.
//!
//! El archivo puede ser de cualquiera: todo se comprueba contra los topes de
//! abajo antes de pedir memoria.
use image::ImageDecoder;
use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

const MAGIC: &[u8; 8] = b"DCBUCLE1";
const HEAD: usize = 16;
/// Con 3 bytes por píxel, el búfer no pasa de 1,5 MB.
pub const MAX_PIXELS: u32 = 960 * 540;
pub const MAX_SIDE: u32 = 960;
const MAX_FRAMES: usize = 600;
const MAX_FPS: u8 = 15;
const MAX_JPEG: u32 = 512 << 10;

enum Source {
    Built(&'static [u8]),
    File(File),
}

pub struct Bucle {
    source: Source,
    index: Vec<u32>,
    /// Los bytes comprimidos del fotograma; se reutiliza.
    packed: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub fps: u8,
}

fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl Bucle {
    pub fn built(data: &'static [u8]) -> io::Result<Bucle> {
        Bucle::parse(
            &mut Cursor::new(data),
            data.len() as u64,
            Source::Built(data),
        )
    }

    pub fn file(file: File) -> io::Result<Bucle> {
        let len = file.metadata()?.len();
        Bucle::parse(&mut &file.try_clone()?, len, Source::File(file))
    }

    fn parse(input: &mut impl Read, len: u64, source: Source) -> io::Result<Bucle> {
        let mut head = [0; HEAD];
        input.read_exact(&mut head)?;
        let word = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]);
        let (width, height) = (u32::from(word(8)), u32::from(word(10)));
        let (frames, fps) = (usize::from(word(12)), head[14]);
        if &head[..8] != MAGIC
            || width == 0
            || height == 0
            || width.max(height) > MAX_SIDE
            || width * height > MAX_PIXELS
            || !(1..=MAX_FRAMES).contains(&frames)
            || !(1..=MAX_FPS).contains(&fps)
        {
            return Err(bad());
        }
        let mut raw = vec![0; (frames + 1) * 4];
        input.read_exact(&mut raw)?;
        let index: Vec<u32> = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        let sizes = index
            .windows(2)
            .all(|w| w[1] > w[0] && w[1] - w[0] <= MAX_JPEG);
        if !sizes || index[0] as usize != HEAD + raw.len() || u64::from(index[frames]) != len {
            return Err(bad());
        }
        Ok(Bucle {
            source,
            index,
            packed: Vec::new(),
            width,
            height,
            fps,
        })
    }

    pub fn frames(&self) -> usize {
        self.index.len() - 1
    }

    /// Descomprime el fotograma `i` en `out` (ancho × alto × 3 bytes).
    pub fn frame(&mut self, i: usize, out: &mut [u8]) -> io::Result<()> {
        let (a, b) = (self.index[i], self.index[i + 1]);
        let packed = match &mut self.source {
            Source::Built(data) => &data[a as usize..b as usize],
            Source::File(file) => {
                file.seek(SeekFrom::Start(a.into()))?;
                self.packed.resize((b - a) as usize, 0);
                file.read_exact(&mut self.packed)?;
                &self.packed
            }
        };
        let size = (self.width, self.height);
        // Un fallo del descompresor con un archivo ajeno no cierra la app.
        crate::images::catch_decode(|| {
            let jpeg =
                image::codecs::jpeg::JpegDecoder::new(Cursor::new(packed)).map_err(|_| bad())?;
            if jpeg.dimensions() != size
                || jpeg.color_type() != image::ColorType::Rgb8
                || out.len() as u64 != jpeg.total_bytes()
            {
                return Err(bad());
            }
            jpeg.read_image(out).map_err(|_| bad())
        })
        .unwrap_or_else(|_| Err(bad()))
    }
}

/// Una imagen fija, como bucle de un solo fotograma.
pub fn write_still(mut out: impl Write, rgb: &image::RgbImage) -> io::Result<()> {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 88)
        .encode_image(rgb)
        .map_err(|_| bad())?;
    let start = HEAD as u32 + 8;
    out.write_all(MAGIC)?;
    for n in [rgb.width() as u16, rgb.height() as u16, 1] {
        out.write_all(&n.to_le_bytes())?;
    }
    out.write_all(&[1, 0])?;
    out.write_all(&start.to_le_bytes())?;
    out.write_all(&(start + jpeg.len() as u32).to_le_bytes())?;
    out.write_all(&jpeg)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Un bucle pequeño con un fotograma liso por cada gris.
    pub fn sample(w: u32, h: u32, grays: &[u8]) -> Vec<u8> {
        let jpegs: Vec<Vec<u8>> = grays
            .iter()
            .map(|&g| {
                let mut one = Vec::new();
                let rgb = image::RgbImage::from_pixel(w, h, image::Rgb([g; 3]));
                write_still(&mut one, &rgb).unwrap();
                one.split_off(HEAD + 8)
            })
            .collect();
        let mut out = MAGIC.to_vec();
        for n in [w as u16, h as u16, grays.len() as u16] {
            out.extend(n.to_le_bytes());
        }
        out.extend([10, 0]);
        let mut at = (HEAD + 4 * (grays.len() + 1)) as u32;
        out.extend(at.to_le_bytes());
        for j in &jpegs {
            at += j.len() as u32;
            out.extend(at.to_le_bytes());
        }
        out.extend(jpegs.concat());
        out
    }

    fn open(data: Vec<u8>) -> io::Result<Bucle> {
        Bucle::built(data.leak())
    }

    #[test]
    fn reads_frames_one_by_one_from_disk() {
        let path = std::env::temp_dir().join(format!("discol-bucle-{}", std::process::id()));
        std::fs::write(&path, sample(16, 8, &[10, 120, 240])).unwrap();
        let mut b = Bucle::file(File::open(&path).unwrap()).unwrap();
        assert_eq!((b.frames(), b.width, b.height, b.fps), (3, 16, 8, 10));
        let mut out = vec![0; 16 * 8 * 3];
        for (i, gray) in [(2, 240u8), (0, 10), (1, 120)] {
            b.frame(i, &mut out).unwrap();
            assert!(out.iter().all(|v| v.abs_diff(gray) <= 2), "{i}");
        }
        // Solo guarda el fotograma comprimido que acaba de leer.
        assert!(b.packed.len() < 2048);
        drop(b);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn broken_or_foreign_files_are_refused() {
        let good = sample(16, 8, &[10, 120]);
        assert!(open(good.clone()).is_ok());
        // Cortado en cualquier punto.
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
            (12, &[0, 0]),
            (12, &[255, 255]),
            (14, &[0]),
            (14, &[60]),
            // Índice que retrocede, se sale o no empieza donde debe.
            (16, &[0, 0, 0, 0]),
            (20, &[1, 0, 0, 0]),
            (20, &[255; 4]),
            (24, &[255; 4]),
        ] {
            assert!(open(with(at, bytes)).is_err(), "{at} {bytes:?}");
        }
    }

    #[test]
    fn a_bad_frame_is_an_error_not_a_crash() {
        let mut out = vec![0; 16 * 8 * 3];
        let good = sample(16, 8, &[10]);
        // El tamaño declarado no es el del JPEG.
        let mut other = good.clone();
        other[8] = 8;
        let half = &mut out[..8 * 8 * 3];
        assert!(open(other).unwrap().frame(0, half).is_err());
        assert!(open(good.clone()).unwrap().frame(0, &mut [0; 9]).is_err());
        // Basura en cada byte: nunca entra en pánico.
        for at in HEAD + 8..good.len() {
            for v in [0, 0x55, 0xff] {
                let mut data = good.clone();
                data[at] = v;
                let _ = open(data).unwrap().frame(0, &mut out);
            }
        }
        let mut junk = good;
        junk[HEAD + 8..].fill(0x41);
        assert!(open(junk).unwrap().frame(0, &mut out).is_err());
    }
}
