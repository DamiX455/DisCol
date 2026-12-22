//! Conversión en un hilo de trabajo. El reproductor solo vuelve a abrir
//! el .bucle, con sus pausas y su límite de memoria habituales.
use super::bucle::{MAGIC, bad};
use image::{AnimationDecoder, ImageDecoder};
use std::{
    fs::{self, File},
    io::{self, BufReader, Write},
    path::Path,
};

const FPS: u32 = 15;
const FRAMES: usize = 12 * FPS as usize;

struct Clip {
    file: File,
    size: (u32, u32),
    offsets: Vec<u32>,
    jpeg: Vec<u8>,
}
fn valid_size((w, h): (u32, u32)) -> bool {
    w.min(h) >= 2 && w.max(h) <= 1280 && w * h <= 1280 * 720
}

impl Clip {
    fn new(file: File, size: (u32, u32)) -> io::Result<Self> {
        if !valid_size(size) {
            return Err(bad());
        }
        Ok(Self {
            file,
            size,
            offsets: vec![0],
            jpeg: Vec::new(),
        })
    }
    fn put(&mut self, slot: usize, rgb: &[u8]) -> io::Result<()> {
        if slot >= FRAMES || slot + 1 < self.offsets.len() {
            return Err(bad());
        }
        self.repeat(slot)?;
        self.jpeg.clear();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut self.jpeg, 80)
            .encode(
                rgb,
                self.size.0,
                self.size.1,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|_| bad())?;
        self.repeat(slot + 1)
    }
    fn repeat(&mut self, end: usize) -> io::Result<()> {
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
        out.write_all(MAGIC)?;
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
        let slot = clip.offsets.len() - 1;
        if end > slot {
            let rgba = frame.into_buffer();
            if rgba.dimensions() != clip.size {
                return Err(bad());
            }
            let rgb = image::DynamicImage::ImageRgba8(rgba).into_rgb8();
            clip.put(slot, rgb.as_raw())?;
            clip.repeat(end)?;
        }
        if end >= FRAMES {
            break;
        }
    }
    Ok(clip)
}

#[cfg(windows)]
async fn mp4(path: &Path, file: File) -> io::Result<Clip> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_job, mut pipe) = crate::share::open_helper(&["--source", "background"]).await?;
    let path = path.to_str().ok_or_else(bad)?.as_bytes();
    pipe.write_u16_le(path.len().try_into().map_err(|_| bad())?)
        .await?;
    pipe.write_all(path).await?;
    let size = (
        u32::from(pipe.read_u16_le().await?),
        u32::from(pipe.read_u16_le().await?),
    );
    let mut clip = Clip::new(file, size)?;
    let mut rgb = vec![0; (size.0 * size.1 * 3) as usize];
    loop {
        let slot = pipe.read_u16_le().await?;
        if slot == u16::MAX {
            return Ok(clip);
        }
        pipe.read_exact(&mut rgb).await?;
        clip.put(usize::from(slot), &rgb)?;
    }
}

#[cfg(windows)]
pub fn import(path: &Path, dir: &Path) -> io::Result<()> {
    use std::time::Duration;
    if !path.is_file() || path.metadata()?.len() > 64 << 20 {
        return Err(bad());
    }
    fs::create_dir_all(dir)?;
    let raw = dir.join("clip.part");
    let tmp = dir.join("clip.tmp");
    let convert = || {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&raw)?;
        let clip = if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
        {
            gif(path, file)?
        } else {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(90), mp4(path, file))
                        .await
                        .map_err(|_| io::ErrorKind::TimedOut)?
                })?
        };
        clip.finish(File::create(&tmp)?)?;
        super::engine::check(super::Source::File(File::open(&tmp)?))?;
        fs::rename(&tmp, dir.join("clip.bucle"))
    };
    let result = crate::images::catch_decode(convert).unwrap_or_else(|_| Err(bad()));
    let _ = fs::remove_file(raw);
    let _ = fs::remove_file(tmp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animated_bg::wallpaper::bucle::{Bucle, Source};

    #[test]
    fn gif_durations_are_sampled_without_loading_the_whole_loop() {
        let dir = std::env::temp_dir().join(format!("discol-gif-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("test.gif");
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(File::create(&source).unwrap());
            for gray in [20, 180] {
                let rgba = image::RgbaImage::from_pixel(4, 4, image::Rgba([gray, gray, gray, 255]));
                encoder
                    .encode_frame(image::Frame::from_parts(
                        rgba,
                        0,
                        0,
                        image::Delay::from_numer_denom_ms(100, 1),
                    ))
                    .unwrap();
            }
        }
        let clip = gif(&source, File::create(dir.join("tmp")).unwrap()).unwrap();
        assert_eq!(clip.offsets.len() - 1, 3);
        drop(clip);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn limits_and_round_trip() {
        assert!(!valid_size((1280, 721)));
        assert!(!valid_size((u32::MAX, u32::MAX)));
        let dir = std::env::temp_dir().join(format!("discol-clip-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(dir.join("tmp"))
            .unwrap();
        let mut clip = Clip::new(file, (2, 2)).unwrap();
        assert!(clip.put(1, &[200; 12]).is_err());
        clip.put(0, &[200; 12]).unwrap();
        clip.put(2, &[15; 12]).unwrap();
        clip.repeat(FRAMES + 1).unwrap();
        let path = dir.join("video");
        clip.finish(File::create(&path).unwrap()).unwrap();
        let mut video = Bucle::open(Source::File(File::open(&path).unwrap())).unwrap();
        assert_eq!((video.fps, video.frames()), (15, 180));
        let mut rgb = [0; 12];
        video.frame(1, &mut rgb).unwrap();
        assert!(rgb[0] > 150);
        video.frame(2, &mut rgb).unwrap();
        assert!(rgb[0] < 50);
        drop(video);
        fs::remove_dir_all(dir).unwrap();
    }
}
