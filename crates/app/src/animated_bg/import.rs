//! Lo que el usuario pone de su parte: una imagen, un GIF, un vídeo o un
//! `.bucle`. Todo se guarda ya listo para enseñarlo, sin tocar el original.
//! El vídeo lo convierte `dl-video-helper.exe`, que se cierra al terminar
//! (`crates/video-helper/src/background.rs`); los GIF pasan a un bucle de
//! JPEG aquí mismo, en un hilo de trabajo.

use super::bucle::{self, MAX_PIXELS, MAX_SIDE, bad};
use super::reel::Source;
use image::{AnimationDecoder, ImageDecoder};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

/// Los archivos de la app junto a `ventana.ini`.
pub const IMAGE: &str = "propia.bucle";
pub const CLIP: &str = "clip.bucle";
pub const VIDEO: &str = "propio.mp4";

/// Lo recién convertido, hasta que `install` lo pone.
const READY: &str = "clip.tmp";

/// Lo que puede pesar un vídeo elegido.
const MAX_SOURCE: u64 = 512 << 20;
/// Lo que puede pesar ya convertido.
const MAX_VIDEO: usize = 60 << 20;
/// De un GIF: fotogramas por segundo y cuántos.
const FPS: u32 = 15;
const FRAMES: usize = 12 * FPS as usize;
/// Archivos de la carpeta que se listan.
const MAX_LISTED: usize = 64;

/// El vídeo del usuario: el último que puso, venga de un vídeo o de un GIF.
pub fn newest(dir: &Path) -> &'static str {
    let time = |name| fs::metadata(dir.join(name)).and_then(|m| m.modified()).ok();
    if time(CLIP) > time(VIDEO) {
        CLIP
    } else {
        VIDEO
    }
}

/// Solo un nombre de archivo `.bucle`: nunca una ruta.
pub fn safe_name(s: &str) -> bool {
    s.len() <= 120
        && s.len() > ".bucle".len()
        && s.ends_with(".bucle")
        && !s.contains(['/', '\\', ':'])
        && !s.contains(char::is_control)
}

/// Los `.bucle` de la carpeta `fondos` del usuario.
pub fn list(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir.join("fondos"))
        .into_iter()
        .flatten()
        .flatten()
        .take(1000)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| safe_name(n))
        .collect();
    names.sort_unstable();
    names.truncate(MAX_LISTED);
    names
}

/// «mar-de-noche.bucle» se lee «Mar de noche».
pub fn title(name: &str) -> String {
    let stem = name
        .strip_suffix(".bucle")
        .unwrap_or(name)
        .replace(['-', '_'], " ");
    let mut chars = stem.chars();
    chars.next().map_or(String::new(), |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

pub fn is_video(path: &Path) -> bool {
    let ends = |e: &str| path.extension().is_some_and(|x| x.eq_ignore_ascii_case(e));
    ["mp4", "m4v", "mov", "gif"].into_iter().any(ends)
}

// ------------------------------------------------------------- imágenes

/// La reduce a 2560×1440 (o esos píxeles con otra forma), con su proporción.
fn shrink(image: image::DynamicImage) -> image::RgbImage {
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let scale = (MAX_PIXELS as f64 / (w * h))
        .sqrt()
        .min(MAX_SIDE as f64 / w.max(h));
    if scale >= 1. && w.min(h) >= 2. {
        return image.into_rgb8();
    }
    let side = |n: f64| ((n * scale.min(1.)) as u32).max(2);
    image.thumbnail_exact(side(w), side(h)).into_rgb8()
}

pub fn save_image(dir: &Path, rgb: image::RgbImage) -> io::Result<()> {
    let rgb = shrink(rgb.into());
    let tmp = dir.join("propia.tmp");
    bucle::write_still(io::BufWriter::new(File::create(&tmp)?), &rgb)?;
    fs::rename(tmp, dir.join(IMAGE))
}

fn read_image(source: &Path) -> io::Result<image::RgbImage> {
    let file = File::open(source)?;
    if file.metadata()?.len() > 20 << 20 {
        return Err(bad());
    }
    let mut reader = image::ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    Ok(shrink(reader.decode().map_err(|_| bad())?))
}

/// Una imagen pasa a ser la del usuario (`None`) y un `.bucle` entra en su
/// carpeta (su nombre).
pub fn still(source: &Path, dir: &Path) -> io::Result<Option<String>> {
    let name = source.file_name().and_then(|n| n.to_str()).unwrap_or("");
    fs::create_dir_all(dir)?;
    if !safe_name(name) {
        save_image(dir, read_image(source)?)?;
        return Ok(None);
    }
    check(source)?;
    let folder = dir.join("fondos");
    fs::create_dir_all(&folder)?;
    if source.parent().map(fs::canonicalize).transpose()? == Some(fs::canonicalize(&folder)?) {
        return Ok(Some(name.into()));
    }
    add(source, &folder, name).map(Some)
}

/// Copia un `.bucle` a la carpeta sin pisar otro con su nombre: si ya está el
/// mismo archivo, vale ese; si es otro, el nuevo lleva un número. Devuelve
/// cómo se llama.
fn add(source: &Path, folder: &Path, name: &str) -> io::Result<String> {
    let stem = name.strip_suffix(".bucle").ok_or_else(bad)?;
    for n in 0..100 {
        let name = match n {
            0 => name.to_string(),
            n => format!("{stem}-{n}.bucle"),
        };
        let path = folder.join(&name);
        match File::options().write(true).create_new(true).open(&path) {
            Ok(mut to) => {
                let copied = File::open(source).and_then(|mut from| io::copy(&mut from, &mut to));
                if let Err(e) = copied {
                    drop(to);
                    _ = fs::remove_file(path);
                    return Err(e);
                }
                return Ok(name);
            }
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) if same(source, &path).unwrap_or(false) => return Ok(name),
            Err(_) => {}
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn same(a: &Path, b: &Path) -> io::Result<bool> {
    let (a, b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let bytes = |f| {
        BufReader::with_capacity(1 << 16, f)
            .bytes()
            .map_while(Result::ok)
    };
    Ok(bytes(a).eq(bytes(b)))
}

fn check(path: &Path) -> io::Result<()> {
    Source::File(path.into()).open()?.check()
}

// ------------------------------------------------------------------ GIF

/// Escribe un vídeo de JPEG sueltos (`bucle.rs`).
struct Clip {
    file: File,
    size: (u32, u32),
    offsets: Vec<u32>,
    jpeg: Vec<u8>,
}

impl Clip {
    fn new(file: File, size: (u32, u32)) -> io::Result<Self> {
        let (w, h) = size;
        if w.min(h) < 2 || w.max(h) > 1280 || w * h > 1280 * 720 {
            return Err(bad());
        }
        Ok(Self {
            file,
            size,
            offsets: vec![0],
            jpeg: Vec::new(),
        })
    }

    fn put(&mut self, rgb: &[u8]) -> io::Result<()> {
        self.jpeg.clear();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut self.jpeg, 90)
            .encode(
                rgb,
                self.size.0,
                self.size.1,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|_| bad())
    }

    /// Repite el último hasta tener `end` fotogramas.
    fn fill(&mut self, end: usize) -> io::Result<()> {
        while self.offsets.len() <= end.min(FRAMES) {
            if self.jpeg.is_empty() || self.jpeg.len() > 512 << 10 {
                return Err(bad());
            }
            let n = self.offsets.last().copied().unwrap_or(0) + self.jpeg.len() as u32;
            if n > 64 << 20 {
                return Err(bad());
            }
            self.file.write_all(&self.jpeg)?;
            self.offsets.push(n);
        }
        Ok(())
    }

    fn finish(mut self, mut out: File) -> io::Result<()> {
        use std::io::Seek;
        let count = self.offsets.len() - 1;
        if count == 0 {
            return Err(bad());
        }
        out.write_all(bucle::LOOP)?;
        for n in [self.size.0 as u16, self.size.1 as u16, count as u16] {
            out.write_all(&n.to_le_bytes())?;
        }
        out.write_all(&[FPS as u8, 0])?;
        let header = 16 + 4 * self.offsets.len() as u32;
        for offset in self.offsets {
            out.write_all(&(header + offset).to_le_bytes())?;
        }
        self.file.rewind()?;
        io::copy(&mut self.file, &mut out)?;
        out.flush()
    }
}

fn gif(path: &Path, file: File) -> io::Result<Clip> {
    let mut decoder = image::codecs::gif::GifDecoder::new(BufReader::new(File::open(path)?))
        .map_err(|_| bad())?;
    let mut clip = Clip::new(file, decoder.dimensions())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(12 << 20);
    limits.max_image_height = Some(1280);
    limits.max_image_width = Some(1280);
    decoder.set_limits(limits).map_err(|_| bad())?;
    let mut ms = 0u64;
    for frame in decoder.into_frames().take(600) {
        let frame = frame.map_err(|_| bad())?;
        let (num, den) = frame.delay().numer_denom_ms();
        ms += u64::from((num / den.max(1)).max(20));
        let end = (ms * u64::from(FPS)).div_ceil(1000) as usize;
        if end >= clip.offsets.len() {
            let rgba = frame.into_buffer();
            if rgba.dimensions() != clip.size {
                return Err(bad());
            }
            clip.put(image::DynamicImage::ImageRgba8(rgba).into_rgb8().as_raw())?;
            clip.fill(end)?;
        }
        if end >= FRAMES {
            break;
        }
    }
    Ok(clip)
}

// ---------------------------------------------------------------- vídeo

/// Lo que devuelve el ayudante: el vídeo ya en H.264, fotograma a fotograma.
#[cfg(windows)]
async fn encoded(path: &Path) -> io::Result<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_job, mut pipe) = crate::share::open_helper(&["--source", "background"]).await?;
    let path = path.to_str().ok_or_else(bad)?.as_bytes();
    pipe.write_u16_le(path.len().try_into().map_err(|_| bad())?)
        .await?;
    pipe.write_all(path).await?;
    let mut video = dl_pixels::mp4::Writer::default();
    let mut frame = Vec::new();
    loop {
        // Cero cierra bien el vídeo; si el ayudante falla, se corta antes.
        let len = pipe.read_u32_le().await? as usize;
        if len == 0 {
            return video.finish(30).map_err(|_| bad());
        }
        if len > 4 << 20 || video.len() + len > MAX_VIDEO {
            return Err(bad());
        }
        frame.resize(len, 0);
        pipe.read_exact(&mut frame).await?;
        video.push(&frame);
    }
}

/// Convierte un vídeo o un GIF y lo deja listo en `dir`, aparte del que esté
/// puesto. Devuelve el nombre que le toca (`install`).
#[cfg(windows)]
pub fn clip(path: &Path, dir: &Path) -> io::Result<&'static str> {
    use std::time::Duration;
    if !path.is_file() || path.metadata()?.len() > MAX_SOURCE {
        return Err(bad());
    }
    fs::create_dir_all(dir)?;
    let (raw, tmp) = (dir.join("clip.part"), dir.join(READY));
    let convert = || {
        let is_gif = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gif"));
        if is_gif {
            let file = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&raw)?;
            gif(path, file)?.finish(File::create(&tmp)?)?;
        } else {
            let video = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(300), encoded(path))
                        .await
                        .map_err(|_| io::ErrorKind::TimedOut)?
                })?;
            fs::write(&tmp, video)?;
        }
        check(&tmp)?;
        Ok(if is_gif { CLIP } else { VIDEO })
    };
    let result = crate::images::catch_decode(convert).unwrap_or_else(|_| Err(bad()));
    _ = fs::remove_file(raw);
    if result.is_err() {
        _ = fs::remove_file(tmp);
    }
    result
}

/// Pone en su sitio lo que dejó `clip`. El del otro formato se conserva: se ve
/// el último (`newest`). Nadie puede tener abierto el que se cambia.
pub fn install(dir: &Path, name: &str) -> io::Result<()> {
    let ready = dir.join(READY);
    let done = fs::rename(&ready, dir.join(name));
    if done.is_err() {
        _ = fs::remove_file(ready);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::super::tests::temp;
    use super::*;

    #[test]
    fn a_gif_keeps_its_own_times() {
        let dir = temp("gif");
        let source = dir.join("a.gif");
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(File::create(&source).unwrap());
            for gray in [20, 180] {
                let rgba = image::RgbaImage::from_pixel(4, 4, image::Rgba([gray, gray, gray, 255]));
                let delay = image::Delay::from_numer_denom_ms(100, 1);
                encoder
                    .encode_frame(image::Frame::from_parts(rgba, 0, 0, delay))
                    .unwrap();
            }
        }
        // El vídeo que ya tenía se queda, y se ve el último.
        fs::write(dir.join(VIDEO), "el de antes").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let name = clip(&source, &dir).unwrap();
        assert_eq!(newest(&dir), VIDEO);
        install(&dir, name).unwrap();
        assert_eq!((name, newest(&dir)), (CLIP, CLIP));
        assert_eq!(fs::read(dir.join(VIDEO)).unwrap(), b"el de antes");
        // 100 ms cada uno, a 15 por segundo: dos del primero y uno del segundo.
        let mut b = bucle::Bucle::open(File::open(dir.join(CLIP)).unwrap()).unwrap();
        assert_eq!((b.fps, b.frames()), (15, 3));
        let mut rgb = [0; 4 * 4 * 3];
        b.frame(1, &mut rgb).unwrap();
        assert!(rgb[0] < 50);
        b.frame(2, &mut rgb).unwrap();
        assert!(rgb[0] > 150);
        // No queda nada a medias, tampoco si falla.
        fs::write(&source, "GIF89a roto").unwrap();
        assert!(clip(&source, &dir).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        drop(b);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sizes_and_times_have_a_limit() {
        let dir = temp("topes");
        let file = |n: &str| {
            File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(dir.join(n))
                .unwrap()
        };
        for size in [(1280, 721), (1, 9), (u32::MAX, u32::MAX)] {
            assert!(Clip::new(file("x"), size).is_err());
        }
        let mut c = Clip::new(file("x"), (2, 2)).unwrap();
        assert!(c.fill(1).is_err());
        c.put(&[200; 12]).unwrap();
        c.fill(FRAMES + 50).unwrap();
        c.finish(file("y")).unwrap();
        assert_eq!(
            bucle::Bucle::open(File::open(dir.join("y")).unwrap())
                .unwrap()
                .frames(),
            180
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn loops_go_to_the_folder_and_images_shrink() {
        let (from, dir) = (temp("origen"), temp("datos"));
        assert!(list(&dir).is_empty());
        let source = from.join("mar-de_noche.bucle");
        fs::write(&source, bucle::tests::sample(8, 8, &[1, 2])).unwrap();
        let name = Some("mar-de_noche.bucle".to_string());
        assert_eq!(still(&source, &dir).unwrap(), name);
        // Otra vez, ya desde la carpeta: no se vacía.
        let inside = dir.join("fondos/mar-de_noche.bucle");
        assert_eq!(still(&inside, &dir).unwrap(), name);
        check(&inside).unwrap();
        fs::write(dir.join("fondos/nota.txt"), "x").unwrap();
        assert_eq!(list(&dir), ["mar-de_noche.bucle"]);
        assert_eq!(title("mar-de_noche.bucle"), "Mar de noche");
        // El mismo no se repite; otro con ese nombre no lo pisa.
        assert_eq!(still(&source, &dir).unwrap(), name);
        let before = fs::read(&inside).unwrap();
        fs::write(&source, bucle::tests::sample(8, 8, &[3, 4])).unwrap();
        let second = Some("mar-de_noche-1.bucle".to_string());
        assert_eq!(still(&source, &dir).unwrap(), second);
        assert_eq!(still(&source, &dir).unwrap(), second);
        assert_eq!(fs::read(&inside).unwrap(), before);
        assert_eq!(list(&dir).len(), 2);
        // Uno roto no entra, tampoco si solo falla un fotograma de en medio.
        let broken = from.join("roto.bucle");
        fs::write(&broken, "DCBUCLE1").unwrap();
        assert!(still(&broken, &dir).is_err());
        let mut bytes = bucle::tests::sample(8, 8, &[1, 2, 3]);
        let at = |i: usize| u32::from_le_bytes(bytes[16 + i * 4..][..4].try_into().unwrap());
        let (from_byte, to_byte) = (at(1) as usize, at(2) as usize);
        bytes[from_byte..to_byte].fill(0);
        fs::write(&broken, bytes).unwrap();
        assert!(still(&broken, &dir).is_err() && list(&dir).len() == 2);
        // Una imagen grande se reduce al tope.
        let photo = from.join("foto.png");
        image::RgbImage::new(2000, 3900).save(&photo).unwrap();
        assert_eq!(still(&photo, &dir).unwrap(), None);
        let own = bucle::Still::open(File::open(dir.join(IMAGE)).unwrap()).unwrap();
        assert!(own.size.0 * own.size.1 > 3_000_000 && own.size.1 > own.size.0);
        drop(own);
        fs::remove_dir_all(from).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
