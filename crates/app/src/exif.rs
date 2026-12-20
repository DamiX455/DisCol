//! Quita de una foto lo que no es la imagen (GPS, cámara, fechas, programa,
//! miniaturas…) antes de subirla, sin volver a comprimirla: se copian sus
//! trozos tal cual y se saltan los datos. La orientación se conserva en un
//! EXIF mínimo que solo lleva eso.
//!
//! Solo jpg, png y webp. Lo que no se puede limpiar (heic, avif, tiff o un
//! archivo roto) se avisa antes de enviarlo.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// Un EXIF mayor no es de una foto normal: no se busca su orientación.
const MAX_EXIF: u64 = 1024 * 1024;

/// Un trozo de la copia limpia.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    /// `(desde, cuántos)` del original.
    Copy(u64, u64),
    New(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Jpeg,
    Png,
    Webp,
    /// Puede llevar GPS y no se sabe limpiar.
    Unknown,
    /// No es una foto.
    Other,
}

fn kind(head: &[u8]) -> Kind {
    let brand = head.get(8..12).unwrap_or_default();
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Kind::Jpeg
    } else if head.starts_with(PNG) {
        Kind::Png
    } else if head.starts_with(b"RIFF") && brand == b"WEBP" {
        Kind::Webp
    } else if head.starts_with(b"II*\0")
        || head.starts_with(b"MM\0*")
        || (head.get(4..8) == Some(b"ftyp".as_slice())
            && [
                b"heic", b"heix", b"heim", b"heis", b"hevc", b"mif1", b"msf1", b"avif", b"avis",
            ]
            .iter()
            .any(|b| brand == b.as_slice()))
    {
        Kind::Unknown
    } else {
        Kind::Other
    }
}

fn broken() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// Añade `(at, len)` del original, junto a lo anterior si va seguido.
fn copy(out: &mut Vec<Piece>, at: u64, len: u64) {
    if let Some(Piece::Copy(from, n)) = out.last_mut()
        && *from + *n == at
    {
        *n += len;
    } else if len > 0 {
        out.push(Piece::Copy(at, len));
    }
}

/// Los trozos de la copia limpia; uno solo con todo: no había nada.
fn plan(r: &mut (impl Read + Seek), kind: Kind) -> io::Result<Vec<Piece>> {
    r.seek(SeekFrom::Start(0))?;
    match kind {
        Kind::Jpeg => jpeg(r),
        Kind::Png => png(r),
        Kind::Webp => webp(r),
        Kind::Unknown | Kind::Other => Err(broken()),
    }
}

// --------------------------------------------------------------- orientación

/// La orientación (2–8) de unos datos TIFF; 1 o rotos: `None`.
fn orientation(t: &[u8]) -> Option<u8> {
    let little = match t.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_at = |i: usize| {
        let b: [u8; 2] = t.get(i..i.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let b: [u8; 4] = t.get(4..8)?.try_into().ok()?;
    let ifd = if little {
        u32::from_le_bytes(b)
    } else {
        u32::from_be_bytes(b)
    } as usize;
    (0..usize::from(u16_at(ifd)?))
        .map(|i| ifd + 2 + i * 12)
        .find(|&e| u16_at(e) == Some(0x0112))
        .and_then(|e| u16_at(e + 8))
        .filter(|o| (2..=8).contains(o))
        .map(|o| o as u8)
}

/// Un TIFF que solo dice la orientación.
fn tiff(o: u8) -> Vec<u8> {
    let mut t = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
    t.extend_from_slice(&[o, 0, 0, 0, 0, 0, 0]);
    t
}

// ---------------------------------------------------------------------- jpeg

fn byte(r: &mut impl Read) -> io::Result<u8> {
    let mut b = [0];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn jpeg(r: &mut (impl Read + Seek)) -> io::Result<Vec<Piece>> {
    let mut out = Vec::new();
    copy(&mut out, 0, 2);
    let mut at = 2;
    r.seek(SeekFrom::Start(at))?;
    // Marca ya leída al salir de los datos comprimidos.
    let mut ahead = None;
    let mut turned = false;
    loop {
        let mark = match ahead.take() {
            Some(m) => m,
            None => {
                if byte(r)? != 0xFF {
                    return Err(broken());
                }
                let mut m = byte(r)?;
                while m == 0xFF {
                    // Relleno permitido entre segmentos.
                    at += 1;
                    m = byte(r)?;
                }
                m
            }
        };
        match mark {
            // Fin de la imagen: lo que siga (otra foto, un vídeo) no va.
            0xD9 => {
                copy(&mut out, at, 2);
                return Ok(out);
            }
            0x01 | 0xD0..=0xD7 => {
                copy(&mut out, at, 2);
                at += 2;
                continue;
            }
            0 | 0xD8 => return Err(broken()),
            _ => {}
        }
        let len = u64::from(u16::from_be_bytes([byte(r)?, byte(r)?]));
        if len < 2 {
            return Err(broken());
        }
        let mut body = vec![0; len as usize - 2];
        r.read_exact(&mut body)?;
        let keep = match mark {
            // JFIF, sin la miniatura de su extensión.
            0xE0 => body.starts_with(b"JFIF\0"),
            0xE2 => body.starts_with(b"ICC_PROFILE\0"),
            // Adobe: sin él cambian los colores.
            0xEE => body.starts_with(b"Adobe"),
            0xE1..=0xEF | 0xFE => false,
            _ => true,
        };
        if keep {
            copy(&mut out, at, 2 + len);
        } else if mark == 0xE1
            && !turned
            && let Some(o) = body.strip_prefix(b"Exif\0\0").and_then(orientation)
        {
            turned = true;
            let mut small = b"Exif\0\0".to_vec();
            small.extend(tiff(o));
            if small == body {
                copy(&mut out, at, 2 + len);
            } else {
                let mut seg = vec![0xFF, 0xE1];
                seg.extend_from_slice(&(small.len() as u16 + 2).to_be_bytes());
                seg.extend(small);
                out.push(Piece::New(seg));
            }
        }
        at += 2 + len;
        if mark == 0xDA {
            // Datos comprimidos, hasta una marca que no sea de ellos.
            let start = at;
            ahead = Some(loop {
                at += 1;
                if byte(r)? != 0xFF {
                    continue;
                }
                let mut m = byte(r)?;
                while m == 0xFF {
                    at += 1;
                    m = byte(r)?;
                }
                if m != 0 && !(0xD0..=0xD7).contains(&m) {
                    break m;
                }
                at += 1;
            });
            // `at` quedó detrás del 0xFF de la marca.
            at -= 1;
            copy(&mut out, start, at - start);
        }
    }
}

// ----------------------------------------------------------------------- png

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Trozos no obligatorios que cambian cómo se ve la imagen.
const PNG_KEEP: [&[u8; 4]; 16] = [
    b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT", b"bKGD", b"hIST", b"pHYs", b"sPLT",
    b"cICP", b"mDCV", b"cLLI", b"acTL", b"fcTL", b"fdAT",
];

fn crc32(parts: [&[u8]; 2]) -> u32 {
    let mut c = u32::MAX;
    for b in parts.into_iter().flatten() {
        c ^= u32::from(*b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}

fn u32_at(r: &mut impl Read, of: fn([u8; 4]) -> u32) -> io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(of(b))
}

fn fourcc(r: &mut impl Read) -> io::Result<[u8; 4]> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(b)
}

fn small_body(r: &mut impl Read, len: u64) -> io::Result<Vec<u8>> {
    if len > MAX_EXIF {
        return Ok(Vec::new());
    }
    let mut b = vec![0; len as usize];
    r.read_exact(&mut b)?;
    Ok(b)
}

fn png(r: &mut (impl Read + Seek)) -> io::Result<Vec<Piece>> {
    let mut out = Vec::new();
    copy(&mut out, 0, 8);
    let end = r.seek(SeekFrom::End(0))?;
    let mut at = 8;
    loop {
        r.seek(SeekFrom::Start(at))?;
        let len = u64::from(u32_at(r, u32::from_be_bytes)?);
        let name = fourcc(r)?;
        let whole = len + 12;
        if at + whole > end || !name.iter().all(u8::is_ascii_alphabetic) {
            return Err(broken());
        }
        if name[0].is_ascii_uppercase() || PNG_KEEP.contains(&&name) {
            copy(&mut out, at, whole);
        } else if name == *b"eXIf" {
            let body = small_body(r, len)?;
            if let Some(o) = orientation(&body) {
                let small = tiff(o);
                if small == body {
                    copy(&mut out, at, whole);
                } else {
                    let mut c = (small.len() as u32).to_be_bytes().to_vec();
                    c.extend_from_slice(&name);
                    c.extend_from_slice(&small);
                    c.extend_from_slice(&crc32([&name, &small]).to_be_bytes());
                    out.push(Piece::New(c));
                }
            }
        }
        if name == *b"IEND" {
            return Ok(out);
        }
        at += whole;
    }
}

// ---------------------------------------------------------------------- webp

fn webp(r: &mut (impl Read + Seek)) -> io::Result<Vec<Piece>> {
    let end = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(4))?;
    let size = u64::from(u32_at(r, u32::from_le_bytes)?) + 8;
    if size > end {
        return Err(broken());
    }
    let mut out = Vec::new();
    let (mut at, mut body_len, mut flags, mut turned) = (12, 4u64, None, false);
    while at + 8 <= size {
        r.seek(SeekFrom::Start(at))?;
        let name = fourcc(r)?;
        let len = u64::from(u32_at(r, u32::from_le_bytes)?);
        let whole = 8 + len + (len & 1);
        // Al último trozo le puede faltar el relleno.
        if at + 8 + len > size {
            return Err(broken());
        }
        let whole = whole.min(size - at);
        match &name {
            b"VP8X" if len >= 10 => {
                flags = Some((out.len(), at, byte(r)?));
                // Su sitio se decide al final.
                out.push(Piece::New(Vec::new()));
                copy(&mut out, at + 9, whole - 9);
                body_len += whole;
            }
            b"VP8 " | b"VP8L" | b"ALPH" | b"ANIM" | b"ANMF" | b"ICCP" => {
                copy(&mut out, at, whole);
                body_len += whole;
            }
            b"EXIF" if !turned => {
                let body = small_body(r, len)?;
                // Algunos programas repiten el prefijo del jpeg.
                let raw = body.strip_prefix(b"Exif\0\0").unwrap_or(&body);
                if let Some(o) = orientation(raw) {
                    turned = true;
                    let small = tiff(o);
                    if small == body {
                        copy(&mut out, at, whole);
                        body_len += whole;
                    } else {
                        let mut c = b"EXIF".to_vec();
                        c.extend_from_slice(&(small.len() as u32).to_le_bytes());
                        c.extend_from_slice(&small);
                        body_len += c.len() as u64;
                        out.push(Piece::New(c));
                    }
                }
            }
            _ => {}
        }
        at += whole;
    }
    if let Some((i, from, f)) = flags {
        // 0x08 hay EXIF, 0x04 hay XMP.
        let new = (f & !0x0C) | if turned { 0x08 } else { 0 };
        out[i] = if new == f {
            Piece::Copy(from, 9)
        } else {
            let mut c = b"VP8X".to_vec();
            c.extend_from_slice(&10u32.to_le_bytes());
            c.push(new);
            Piece::New(c)
        };
    }
    let total = u32::try_from(body_len).map_err(|_| broken())?;
    let head = if u64::from(total) + 8 == size {
        Piece::Copy(0, 12)
    } else {
        let mut h = b"RIFF".to_vec();
        h.extend_from_slice(&total.to_le_bytes());
        h.extend_from_slice(b"WEBP");
        Piece::New(h)
    };
    out.insert(0, head);
    // Junta lo que quedó seguido.
    let mut joined = Vec::new();
    for p in out {
        match p {
            Piece::Copy(a, n) => copy(&mut joined, a, n),
            new => joined.push(new),
        }
    }
    Ok(joined)
}

// --------------------------------------------------------------- el archivo

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No es una foto o no llevaba nada.
    Same,
    /// La copia limpia y su tamaño.
    Clean(PathBuf, u64),
    /// Es una foto y no se sabe limpiar.
    Cannot,
}

/// Limpia `path` en una copia dentro de `dir`. El original no se toca.
pub fn clean(path: &Path, dir: &Path) -> Outcome {
    let Ok(file) = File::open(path) else {
        // El que lo envíe dirá que no se puede leer.
        return Outcome::Same;
    };
    let mut r = BufReader::new(file);
    let mut head = Vec::new();
    if (&mut r).take(12).read_to_end(&mut head).is_err() {
        return Outcome::Same;
    }
    let kind = kind(&head);
    if kind == Kind::Other {
        return Outcome::Same;
    }
    let done = plan(&mut r, kind).and_then(|pieces| {
        let whole = r.seek(SeekFrom::End(0))?;
        if pieces == [Piece::Copy(0, whole)] {
            return Ok(Outcome::Same);
        }
        static N: AtomicU32 = AtomicU32::new(0);
        std::fs::create_dir_all(dir)?;
        let n = N.fetch_add(1, Ordering::Relaxed) + 1;
        let mut to = dir.join(format!("limpia-{n}"));
        if let Some(ext) = path.extension() {
            to.set_extension(ext);
        }
        match write(&mut r, &pieces, &to) {
            Ok(size) => Ok(Outcome::Clean(to, size)),
            Err(e) => {
                let _ = std::fs::remove_file(&to);
                Err(e)
            }
        }
    });
    done.unwrap_or(Outcome::Cannot)
}

fn write(r: &mut (impl Read + Seek), pieces: &[Piece], to: &Path) -> io::Result<u64> {
    let mut w = BufWriter::new(File::create(to)?);
    let mut size = 0;
    for p in pieces {
        size += match p {
            Piece::New(b) => {
                w.write_all(b)?;
                b.len() as u64
            }
            Piece::Copy(at, n) => {
                r.seek(SeekFrom::Start(*at))?;
                let got = io::copy(&mut r.by_ref().take(*n), &mut w)?;
                if got != *n {
                    return Err(broken());
                }
                got
            }
        };
    }
    w.flush()?;
    Ok(size)
}

// ----------------------------------------------------- las que no se pudieron

static CANNOT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// Con los chips del editor basta.
const MAX_CANNOT: usize = 32;

/// Limpia las fotos recién elegidas. Bloquea: en un hilo aparte.
pub fn clean_all(files: &mut [crate::files::Picked], dir: &Path) {
    for f in files {
        match clean(&f.path, dir) {
            Outcome::Same => {}
            Outcome::Clean(path, size) => {
                // Si el original era una imagen pegada, ya no hace falta.
                crate::clipboard::forget(&f.path);
                f.path = path;
                f.size = size;
            }
            Outcome::Cannot => {
                let mut c = CANNOT.lock().unwrap_or_else(|e| e.into_inner());
                if !c.contains(&f.path) {
                    if c.len() == MAX_CANNOT {
                        c.remove(0);
                    }
                    c.push(f.path.clone());
                }
            }
        }
    }
}

/// Alguna de estas fotos va a salir con sus datos.
pub fn any_dirty(files: &[crate::files::Picked]) -> bool {
    let c = CANNOT.lock().unwrap_or_else(|e| e.into_inner());
    files.iter().any(|f| c.contains(&f.path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Un TIFF con orientación y algo que hace de GPS.
    fn dirty_tiff(o: u8) -> Vec<u8> {
        let mut t = b"II*\0\x08\0\0\0\x02\0".to_vec();
        t.extend_from_slice(&[0x12, 1, 3, 0, 1, 0, 0, 0, o, 0, 0, 0]);
        t.extend_from_slice(&[0x25, 0x88, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0]);
        t.extend_from_slice(b"\0\0\0\0GPS 40.4168 N");
        t
    }

    fn run(bytes: &[u8]) -> io::Result<Vec<u8>> {
        let mut r = Cursor::new(bytes);
        let pieces = plan(&mut r, kind(bytes))?;
        let mut out = Vec::new();
        for p in pieces {
            match p {
                Piece::New(b) => out.extend(b),
                Piece::Copy(a, n) => {
                    out.extend_from_slice(&bytes[a as usize..(a + n) as usize]);
                }
            }
        }
        Ok(out)
    }

    fn has(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    fn picture() -> image::DynamicImage {
        image::RgbImage::from_fn(40, 24, |x, y| {
            image::Rgb([(x * 6) as u8, (y * 10) as u8, ((x * y) % 256) as u8])
        })
        .into()
    }

    fn encoded(f: image::ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        picture().write_to(&mut out, f).unwrap();
        out.into_inner()
    }

    fn segment(mark: u8, body: &[u8]) -> Vec<u8> {
        let mut s = vec![0xFF, mark];
        s.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
        s.extend_from_slice(body);
        s
    }

    #[test]
    fn orientation_is_read_and_written() {
        for o in 2..=8 {
            assert_eq!(orientation(&dirty_tiff(o)), Some(o));
            assert_eq!(orientation(&tiff(o)), Some(o));
        }
        assert_eq!(orientation(&dirty_tiff(1)), None);
        assert_eq!(orientation(&dirty_tiff(9)), None);
        assert_eq!(orientation(b"II*\0\xff\xff\xff\xff"), None);
        assert_eq!(orientation(b""), None);
    }

    #[test]
    fn jpeg_loses_the_gps_and_keeps_pixels_and_orientation() {
        let plain = encoded(image::ImageFormat::Jpeg);
        assert_eq!(run(&plain).unwrap(), plain, "nada que quitar");
        for o in [1, 6] {
            let mut exif = b"Exif\0\0".to_vec();
            exif.extend(dirty_tiff(o));
            let mut dirty = plain[..2].to_vec();
            dirty.extend(segment(0xE1, &exif));
            dirty.extend(segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x>GPS</x>"));
            dirty.extend(segment(0xED, b"Photoshop 3.0\0GPS"));
            dirty.extend(segment(0xFE, b"GPS en un comentario"));
            dirty.extend_from_slice(&plain[2..]);
            // Un móvil deja detrás otra foto o un vídeo, con sus datos.
            dirty.extend_from_slice(b"\xFF\xD8\xFF GPS detras");
            let got = run(&dirty).unwrap();
            assert!(!has(&got, b"GPS"));
            assert_eq!(run(&got).unwrap(), got, "una vez limpia, igual");
            let decoded = |b: &[u8]| image::load_from_memory(b).unwrap().into_rgb8();
            assert_eq!(decoded(&got), decoded(&plain));
            let kept = got
                .windows(6)
                .position(|w| w == b"Exif\0\0")
                .and_then(|i| orientation(&got[i + 6..]));
            assert_eq!(kept, (o == 6).then_some(6));
        }
    }

    /// Progresivo: varias pasadas con tablas en medio, y 0xFF00 y RST
    /// dentro de los datos.
    #[test]
    fn jpeg_with_several_scans() {
        let mut j = vec![0xFF, 0xD8];
        j.extend(segment(0xE2, b"MPF\0GPS"));
        j.extend(segment(0xE2, b"ICC_PROFILE\0\x01\x01color"));
        j.extend(segment(0xDA, &[1, 2, 3]));
        j.extend_from_slice(&[9, 0xFF, 0, 8, 0xFF, 0xD3, 7]);
        j.extend(segment(0xC4, &[5; 9]));
        j.extend(segment(0xE5, b"GPS"));
        j.extend(segment(0xDA, &[1]));
        j.extend_from_slice(&[6, 0xFF, 0, 0xFF, 0xD9]);
        let got = run(&j).unwrap();
        let mut want = vec![0xFF, 0xD8];
        want.extend(segment(0xE2, b"ICC_PROFILE\0\x01\x01color"));
        want.extend(segment(0xDA, &[1, 2, 3]));
        want.extend_from_slice(&[9, 0xFF, 0, 8, 0xFF, 0xD3, 7]);
        want.extend(segment(0xC4, &[5; 9]));
        want.extend(segment(0xDA, &[1]));
        want.extend_from_slice(&[6, 0xFF, 0, 0xFF, 0xD9]);
        assert_eq!(got, want);
    }

    fn chunk(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut c = (body.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(name);
        c.extend_from_slice(body);
        c.extend_from_slice(&crc32([name, body]).to_be_bytes());
        c
    }

    #[test]
    fn png_loses_text_and_exif() {
        let plain = encoded(image::ImageFormat::Png);
        assert_eq!(run(&plain).unwrap(), plain);
        // Detrás de IHDR (8 + 25 bytes).
        let mut dirty = plain[..33].to_vec();
        dirty.extend(chunk(b"gAMA", &45455u32.to_be_bytes()));
        dirty.extend(chunk(b"tEXt", b"Comment\0GPS"));
        dirty.extend(chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0GPS"));
        dirty.extend(chunk(b"eXIf", &dirty_tiff(3)));
        dirty.extend(chunk(b"caBX", b"GPS"));
        dirty.extend_from_slice(&plain[33..]);
        dirty.extend_from_slice(b"GPS al final");
        let got = run(&dirty).unwrap();
        assert!(!has(&got, b"GPS") && has(&got, b"gAMA"));
        assert_eq!(run(&got).unwrap(), got);
        assert_eq!(
            image::load_from_memory(&got).unwrap().into_rgb8(),
            picture().into_rgb8()
        );
        let i = got.windows(4).position(|w| w == b"eXIf").unwrap();
        assert_eq!(orientation(&got[i + 4..]), Some(3));
        // El de Windows calcula lo mismo: valor conocido.
        assert_eq!(crc32([b"IEND", b""]), 0xAE42_6082);
    }

    fn riff(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        for (name, b) in chunks {
            body.extend_from_slice(*name);
            body.extend_from_slice(&(b.len() as u32).to_le_bytes());
            body.extend_from_slice(b);
            if b.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }

    #[test]
    fn webp_loses_exif_and_xmp() {
        let x = |flags: u8| vec![flags, 0, 0, 0, 39, 0, 0, 23, 0, 0];
        let image = (b"VP8L", vec![7; 5]);
        let clean = riff(&[(b"VP8X", x(0x10)), image.clone()]);
        assert_eq!(run(&clean).unwrap(), clean);
        let dirty = riff(&[
            (b"VP8X", x(0x1C)),
            (b"ICCP", vec![1, 2]),
            image.clone(),
            (b"EXIF", dirty_tiff(1)),
            (b"XMP ", b"GPS".to_vec()),
        ]);
        let want = riff(&[(b"VP8X", x(0x10)), (b"ICCP", vec![1, 2]), image.clone()]);
        assert_eq!(run(&dirty).unwrap(), want);
        let mut prefixed = b"Exif\0\0".to_vec();
        prefixed.extend(dirty_tiff(8));
        let dirty = riff(&[(b"VP8X", x(0x08)), image.clone(), (b"EXIF", prefixed)]);
        let want = riff(&[(b"VP8X", x(0x08)), image, (b"EXIF", tiff(8))]);
        assert_eq!(run(&dirty).unwrap(), want);
        assert_eq!(run(&want).unwrap(), want);
        // Un webp de verdad se sigue abriendo.
        let real = encoded(image::ImageFormat::WebP);
        assert_eq!(run(&real).unwrap(), real);
    }

    #[test]
    fn what_cannot_be_cleaned_is_told() {
        let mut cut = encoded(image::ImageFormat::Jpeg);
        cut.truncate(cut.len() / 2);
        assert!(run(&cut).is_err());
        let mut cut = encoded(image::ImageFormat::Png);
        cut.truncate(40);
        assert!(run(&cut).is_err());
        assert_eq!(kind(b"\0\0\0\x18ftypheic"), Kind::Unknown);
        assert_eq!(kind(b"MM\0*\0\0\0\x08"), Kind::Unknown);
        assert_eq!(kind(b"GIF89a"), Kind::Other);
        assert_eq!(kind(b"\0\0\0\x18ftypmp42"), Kind::Other);
        assert_eq!(kind(b""), Kind::Other);
    }

    #[test]
    fn files_are_copied_and_the_original_stays() {
        let dir = std::env::temp_dir().join(format!("discol-exif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("foto.png");
        let plain = encoded(image::ImageFormat::Png);
        let mut dirty = plain[..33].to_vec();
        dirty.extend(chunk(b"tEXt", b"GPS"));
        dirty.extend_from_slice(&plain[33..]);
        std::fs::write(&from, &dirty).unwrap();
        let heic = dir.join("foto.heic");
        std::fs::write(&heic, b"\0\0\0\x18ftypheic....").unwrap();
        let text = dir.join("nota.txt");
        std::fs::write(&text, b"hola").unwrap();
        let mut files = crate::files::describe(vec![from.clone(), heic, text]).unwrap();
        clean_all(&mut files, &dir.join("limpias"));
        assert_eq!(std::fs::read(&from).unwrap(), dirty);
        assert_eq!(std::fs::read(&files[0].path).unwrap(), plain);
        assert_eq!(
            (files[0].name.as_str(), files[0].size),
            ("foto.png", plain.len() as u64)
        );
        assert!(!any_dirty(&files[..1]) && any_dirty(&files) && !any_dirty(&files[2..]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
