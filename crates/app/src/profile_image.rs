//! Avatar y banner elegidos en el disco: se recortan y se escalan antes
//! de quedar en memoria. Solo se guardan la vista previa (al tamaño en
//! pantalla) y el data URI ya pequeño que se envía a Discord; la imagen
//! original se suelta en cuanto se recorta.
//!
//! Bloqueante: nunca en el hilo de Slint.

use std::io::{Cursor, Read};
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// Un archivo mayor no se lee (Discord acepta hasta 10 MiB; aquí se
/// vuelve a codificar mucho más pequeño).
pub const MAX_FILE: u64 = 16 * 1024 * 1024;
/// Lado máximo de la imagen de origen y memoria máxima al decodificar.
const MAX_SIDE: u32 = 8192;
const MAX_ALLOC: u64 = 192 * 1024 * 1024;

pub const TOO_LARGE: &str = "La imagen supera 16 MiB.";
pub const UNREADABLE: &str = "No se pudo leer la imagen (usa PNG, JPG, WEBP o GIF).";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Cuadrado de 256 px, PNG (conserva la transparencia).
    Avatar,
    /// 680×240 (la proporción del banner de Discord), JPEG.
    Banner,
}

impl Kind {
    /// Tamaño que se envía a Discord.
    pub fn upload_size(self) -> (u32, u32) {
        match self {
            Kind::Avatar => (256, 256),
            Kind::Banner => (680, 240),
        }
    }
}

/// Lo que queda en memoria de una imagen elegida.
pub struct Prepared {
    pub data_uri: String,
    pub preview: SharedPixelBuffer<Rgba8Pixel>,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Prepared({} bytes, {}×{})",
            self.data_uri.len(),
            self.preview.width(),
            self.preview.height()
        )
    }
}

/// Recorte centrado con la proporción `w`:`h`.
fn crop_to(img: &DynamicImage, w: u32, h: u32) -> DynamicImage {
    let (iw, ih) = (img.width().max(1), img.height().max(1));
    // ¿Sobra ancho o alto?
    let (cw, ch) = if u64::from(iw) * u64::from(h) > u64::from(ih) * u64::from(w) {
        (
            (u64::from(ih) * u64::from(w) / u64::from(h)).max(1) as u32,
            ih,
        )
    } else {
        (
            iw,
            (u64::from(iw) * u64::from(h) / u64::from(w)).max(1) as u32,
        )
    };
    img.crop_imm((iw - cw) / 2, (ih - ch) / 2, cw, ch)
}

/// Decodifica `bytes`, recorta y escala. `preview`: tamaño en píxeles de
/// la vista previa.
pub fn prepare_bytes(
    bytes: &[u8],
    kind: Kind,
    preview: (u32, u32),
) -> Result<Prepared, &'static str> {
    prepare_sized(bytes, kind.upload_size(), kind == Kind::Avatar, preview)
}

/// Icono de servidor: cuadrado de `guild_ops::ICON_SIDE` px en PNG.
pub fn prepare_icon(path: &Path, preview: u32) -> Result<Prepared, &'static str> {
    let side = dl_core::guild_ops::ICON_SIDE;
    prepare_sized(&read_file(path)?, (side, side), true, (preview, preview))
}

/// Recorta al tamaño `upload` y codifica en PNG (`png`) o JPEG.
fn prepare_sized(
    bytes: &[u8],
    (uw, uh): (u32, u32),
    png: bool,
    preview: (u32, u32),
) -> Result<Prepared, &'static str> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| t!(UNREADABLE))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    // Un GIF animado se queda en su primer fotograma.
    let img = crate::images::catch_decode(|| reader.decode())
        .map_err(|_| t!(UNREADABLE))?
        .map_err(|_| t!(UNREADABLE))?;
    let cropped = crop_to(&img, uw, uh);
    drop(img);
    let upload = cropped.resize_exact(uw, uh, FilterType::Triangle);
    let (pw, ph) = (preview.0.clamp(1, uw), preview.1.clamp(1, uh));
    let small = upload.resize_exact(pw, ph, FilterType::Triangle).to_rgba8();
    drop(cropped);
    let mut encoded = Vec::new();
    let mime = if png {
        upload
            .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
            .map_err(|_| t!(UNREADABLE))?;
        "image/png"
    } else {
        // JPEG no lleva canal alfa.
        DynamicImage::ImageRgb8(upload.to_rgb8())
            .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Jpeg)
            .map_err(|_| t!(UNREADABLE))?;
        "image/jpeg"
    };
    let data_uri = format!("data:{mime};base64,{}", STANDARD.encode(&encoded));
    let preview = SharedPixelBuffer::clone_from_slice(small.as_raw(), pw, ph);
    Ok(Prepared { data_uri, preview })
}

/// Lee `path` (comprobando antes el tamaño) y prepara la imagen.
pub fn prepare(path: &Path, kind: Kind, preview: (u32, u32)) -> Result<Prepared, &'static str> {
    prepare_bytes(&read_file(path)?, kind, preview)
}

/// Lee el archivo entero si no pasa de [`MAX_FILE`].
fn read_file(path: &Path) -> Result<Vec<u8>, &'static str> {
    let meta = std::fs::metadata(path).map_err(|_| t!(UNREADABLE))?;
    if !meta.is_file() {
        return Err(t!(UNREADABLE));
    }
    if meta.len() > MAX_FILE {
        return Err(t!(TOO_LARGE));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .map_err(|_| t!(UNREADABLE))?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| t!(UNREADABLE))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(t!(TOO_LARGE));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
        });
        let mut out = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    fn decoded(uri: &str, prefix: &str) -> DynamicImage {
        let b64 = uri.strip_prefix(prefix).unwrap();
        image::load_from_memory(&STANDARD.decode(b64).unwrap()).unwrap()
    }

    #[test]
    fn avatar_is_a_small_square_png() {
        let p = prepare_bytes(&png(900, 300), Kind::Avatar, (80, 80)).unwrap();
        let img = decoded(&p.data_uri, "data:image/png;base64,");
        assert_eq!((img.width(), img.height()), (256, 256));
        assert_eq!((p.preview.width(), p.preview.height()), (80, 80));
        // Recorte centrado: el píxel central viene del centro del original.
        let c = img.to_rgba8().get_pixel(128, 128).0;
        assert!((i32::from(c[0]) - 450 % 256).abs() < 12, "{c:?}");
    }

    #[test]
    fn banner_is_jpeg_with_discord_ratio() {
        let p = prepare_bytes(&png(400, 400), Kind::Banner, (300, 106)).unwrap();
        let img = decoded(&p.data_uri, "data:image/jpeg;base64,");
        assert_eq!((img.width(), img.height()), (680, 240));
        assert_eq!(p.preview.width(), 300);
        // Mucho más pequeño que la imagen decodificada.
        assert!(p.data_uri.len() < 680 * 240 * 4 / 4);
    }

    #[test]
    fn preview_never_larger_than_upload() {
        let p = prepare_bytes(&png(50, 50), Kind::Avatar, (4000, 4000)).unwrap();
        assert_eq!(p.preview.width(), 256);
    }

    #[test]
    fn refuses_junk_and_big_files() {
        assert_eq!(
            prepare_bytes(b"no soy una imagen", Kind::Avatar, (8, 8)).unwrap_err(),
            UNREADABLE
        );
        let dir = std::env::temp_dir().join(format!("dl-profile-img-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("grande.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_FILE + 1)
            .unwrap();
        assert_eq!(prepare(&big, Kind::Avatar, (8, 8)).unwrap_err(), TOO_LARGE);
        assert_eq!(prepare(&dir, Kind::Avatar, (8, 8)).unwrap_err(), UNREADABLE);
        let ok = dir.join("ok.png");
        std::fs::write(&ok, png(10, 10)).unwrap();
        assert!(prepare(&ok, Kind::Avatar, (8, 8)).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn guild_icon_is_a_128_px_png() {
        let dir = std::env::temp_dir().join(format!("dl-guild-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("icono.png");
        std::fs::write(&path, png(300, 500)).unwrap();
        let p = prepare_icon(&path, 64).unwrap();
        let img = decoded(&p.data_uri, "data:image/png;base64,");
        assert_eq!((img.width(), img.height()), (128, 128));
        assert_eq!((p.preview.width(), p.preview.height()), (64, 64));
        // La vista previa nunca supera el icono que se sube.
        assert_eq!(prepare_icon(&path, 999).unwrap().preview.width(), 128);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn debug_hides_the_data() {
        let p = prepare_bytes(&png(10, 10), Kind::Avatar, (8, 8)).unwrap();
        assert!(!format!("{p:?}").contains("base64"));
    }
}
