//! Pegar con Ctrl+V en el editor: archivos copiados en el Explorador
//! (`CF_HDROP`) o una imagen (el formato registrado «PNG», `CF_BITMAP`,
//! `CF_DIBV5` o `CF_DIB`, el que pusiera el programa de origen). La imagen se guarda en un archivo de la carpeta temporal de
//! este proceso y se adjunta como un archivo elegido: el mapa de bits solo
//! existe mientras se codifica, en un hilo aparte, y luego se suelta.
//!
//! Memoria en reposo: nada (la miniatura del chip vive en `Picked`, 16 KiB
//! como mucho por archivo). Disco: los archivos pegados se borran al
//! quitarlos, al enviarlos y al salir; al pegar por primera vez se borran
//! los que dejó una sesión anterior.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::files::{self, Picked, Thumb};

pub const UNREADABLE: &str = "No se pudo leer el portapapeles.";
pub const TOO_BIG: &str = "La imagen del portapapeles es demasiado grande.";

/// Más píxeles que esto (un 8K) no se convierten.
const MAX_PIXELS: u64 = 40_000_000;
/// Un PNG más pesado que esto se manda como JPEG, para que quepa en el
/// límite de 10 MiB por mensaje.
const JPEG_OVER: u64 = 8 * 1024 * 1024;
const JPEG_QUALITY: u8 = 88;
/// Prefijo de la carpeta temporal (lleva el id del proceso detrás).
pub const DIR_PREFIX: &str = "discol-pegado-";

/// Lo que se puede adjuntar del portapapeles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Files,
    Image,
}

/// Qué formatos hay, en el orden en que se miran.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Formats {
    pub files: bool,
    pub text: bool,
    pub image: bool,
}

/// Archivos ganan a todo; el texto gana a una imagen (Word o Excel copian
/// ambos y se espera el texto); si no, la imagen. `None`: que el editor
/// pegue texto como siempre.
pub fn choose(f: Formats) -> Option<Kind> {
    if f.files {
        Some(Kind::Files)
    } else if f.text {
        None
    } else if f.image {
        Some(Kind::Image)
    } else {
        None
    }
}

/// Carpeta de las imágenes pegadas de este proceso.
pub fn paste_dir() -> PathBuf {
    std::env::temp_dir().join(format!("{DIR_PREFIX}{}", std::process::id()))
}

/// El archivo lo creó un pegado de este proceso.
pub fn is_pasted(path: &Path) -> bool {
    path.parent() == Some(paste_dir().as_path())
}

/// Borra `path` si es una imagen pegada (al quitar su chip o enviarla).
pub fn forget(path: &Path) {
    if is_pasted(path) {
        let _ = std::fs::remove_file(path);
    }
}

/// Borra la carpeta de este proceso (al salir).
pub fn clean_up() {
    let _ = std::fs::remove_dir_all(paste_dir());
}

/// Borra las carpetas que dejaron sesiones anteriores (la app es de una
/// sola instancia). Una vez por proceso.
fn sweep_stale() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let own = paste_dir();
        let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            let ours = e.file_name().to_string_lossy().starts_with(DIR_PREFIX);
            if ours && path != own {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    });
}

/// Siguiente nombre: «captura-1.png», «captura-2.png»…
fn next_name(ext: &str) -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!("captura-{}.{ext}", N.fetch_add(1, Ordering::Relaxed) + 1)
}

// ------------------------------------------------------------ DIB a RGBA

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// El canal de `px` que marca `mask`, llevado a 8 bits.
fn channel(px: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max = mask >> shift;
    let v = (px & mask) >> shift;
    u8::try_from(u64::from(v) * 255 / u64::from(max)).unwrap_or(u8::MAX)
}

/// Un `CF_DIB` o `CF_DIBV5` (cabecera, máscaras y píxeles) a RGBA de arriba
/// abajo. Admite 24 y 32 bits (BI_RGB, BI_BITFIELDS y BI_ALPHABITFIELDS);
/// lo demás (paletas, 16 bits, compresión) devuelve `None`. Si el canal
/// alfa viene entero a 0 (lo habitual en 32 bits sin alfa), la imagen es
/// opaca.
pub fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let header = usize::try_from(u32_at(dib, 0)?).ok()?;
    if header < 40 || header > dib.len() {
        return None;
    }
    let width = i32::from_le_bytes(dib.get(4..8)?.try_into().ok()?);
    let height = i32::from_le_bytes(dib.get(8..12)?.try_into().ok()?);
    let bits = u16_at(dib, 14)?;
    let compression = u32_at(dib, 16)?;
    let colors = usize::try_from(u32_at(dib, 32)?).ok()?;
    if width <= 0 || height == 0 || !matches!(bits, 24 | 32) {
        return None;
    }
    let (w, h) = (width.unsigned_abs(), height.unsigned_abs());
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let top_down = height < 0;
    // Máscaras: tras la cabecera de 40 bytes (BITFIELDS: 3, ALPHA: 4) o
    // dentro de las cabeceras V2 a V5.
    let (masks, extra) = match (compression, bits) {
        (0, _) => {
            let alpha = if header >= 56 { u32_at(dib, 52)? } else { 0 };
            ([0x00ff_0000, 0x0000_ff00, 0x0000_00ff, alpha], 0)
        }
        (3 | 6, 32) => {
            let alpha = if compression == 6 || header >= 56 {
                u32_at(dib, 52)?
            } else {
                0
            };
            let extra = match (header, compression) {
                (40, 6) => 16,
                (40, _) => 12,
                _ => 0,
            };
            (
                [u32_at(dib, 40)?, u32_at(dib, 44)?, u32_at(dib, 48)?, alpha],
                extra,
            )
        }
        _ => return None,
    };
    let start = header
        .checked_add(extra)?
        .checked_add(colors.checked_mul(4)?)?;
    let stride = usize::try_from((u64::from(w) * u64::from(bits)).div_ceil(32) * 4).ok()?;
    let (wu, hu) = (usize::try_from(w).ok()?, usize::try_from(h).ok()?);
    let end = start.checked_add(stride.checked_mul(hu)?)?;
    let pixels = dib.get(start..end)?;
    let mut out = Vec::with_capacity(wu * hu * 4);
    let mut any_alpha = false;
    for y in 0..hu {
        let row = if top_down { y } else { hu - 1 - y };
        let line = &pixels[row * stride..row * stride + stride];
        if bits == 24 {
            for px in line.as_chunks::<3>().0.iter().take(wu) {
                out.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        } else {
            for px in line.as_chunks::<4>().0.iter().take(wu) {
                let v = u32::from_le_bytes(*px);
                let a = if masks[3] == 0 {
                    255
                } else {
                    channel(v, masks[3])
                };
                any_alpha |= a != 0;
                out.extend_from_slice(&[
                    channel(v, masks[0]),
                    channel(v, masks[1]),
                    channel(v, masks[2]),
                    a,
                ]);
            }
        }
    }
    if bits == 32 && masks[3] != 0 && !any_alpha {
        for px in out.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Some((w, h, out))
}

// ------------------------------------------------------------ guardar

/// Guarda `rgba` como PNG (o JPEG si el PNG pasa de [`JPEG_OVER`]) en
/// `dir`, con su miniatura. Bloquea.
pub fn save_rgba(dir: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<Picked, &'static str> {
    use image::ImageEncoder;
    std::fs::create_dir_all(dir).map_err(|_| t!(UNREADABLE))?;
    let thumb = Thumb::of(width, height, rgba);
    let name = next_name("png");
    let path = dir.join(&name);
    let write_png = || -> Option<()> {
        let mut out = BufWriter::new(std::fs::File::create(&path).ok()?);
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
            .ok()?;
        out.flush().ok()
    };
    if write_png().is_none() {
        let _ = std::fs::remove_file(&path);
        return Err(t!(UNREADABLE));
    }
    let size = std::fs::metadata(&path).map_err(|_| t!(UNREADABLE))?.len();
    if size <= JPEG_OVER {
        return Ok(Picked {
            path,
            name,
            size,
            thumb,
        });
    }
    // Demasiado pesado: JPEG sin alfa.
    let _ = std::fs::remove_file(&path);
    let name = name.replace(".png", ".jpg");
    let path = dir.join(&name);
    let write_jpeg = || -> Option<()> {
        let rgb: Vec<u8> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        let mut out = BufWriter::new(std::fs::File::create(&path).ok()?);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
            .write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)
            .ok()?;
        out.flush().ok()
    };
    if write_jpeg().is_none() {
        let _ = std::fs::remove_file(&path);
        return Err(t!(UNREADABLE));
    }
    let size = std::fs::metadata(&path).map_err(|_| t!(UNREADABLE))?.len();
    Ok(Picked {
        path,
        name,
        size,
        thumb,
    })
}

/// Un PNG ya codificado (formato «PNG» del portapapeles): se guarda tal
/// cual si cabe; si pesa demasiado, se recodifica como JPEG. Bloquea.
pub fn save_png(dir: &Path, png: &[u8]) -> Result<Picked, &'static str> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|_| t!(UNREADABLE))?;
    if u64::from(img.width()) * u64::from(img.height()) > MAX_PIXELS {
        return Err(t!(TOO_BIG));
    }
    let img = img.into_rgba8();
    if png.len() as u64 > JPEG_OVER {
        return save_rgba(dir, img.width(), img.height(), img.as_raw());
    }
    let thumb = Thumb::of(img.width(), img.height(), img.as_raw());
    drop(img);
    std::fs::create_dir_all(dir).map_err(|_| t!(UNREADABLE))?;
    let name = next_name("png");
    let path = dir.join(&name);
    if std::fs::write(&path, png).is_err() {
        let _ = std::fs::remove_file(&path);
        return Err(t!(UNREADABLE));
    }
    Ok(Picked {
        path,
        name,
        size: png.len() as u64,
        thumb,
    })
}

// ------------------------------------------------------------ Windows

#[cfg(windows)]
mod win {
    use std::path::PathBuf;

    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EnumClipboardFormats, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, RegisterClipboardFormatW,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::UI::Shell::DragQueryFileW;

    const CF_UNICODETEXT: u32 = 13;
    const CF_BITMAP: u32 = 2;
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;
    /// Un portapapeles más grande que esto no se lee.
    const MAX_BYTES: usize = 256 * 1024 * 1024;

    pub fn png_format() -> u32 {
        let name: Vec<u16> = "PNG\0".encode_utf16().collect();
        // SAFETY: cadena UTF-16 terminada en cero que vive durante la llamada.
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    }

    fn has(format: u32) -> bool {
        // SAFETY: solo pregunta; no hace falta abrir el portapapeles.
        format != 0 && unsafe { IsClipboardFormatAvailable(format) } != 0
    }

    pub fn formats() -> super::Formats {
        super::Formats {
            files: has(CF_HDROP),
            text: has(CF_UNICODETEXT),
            image: has(png_format()) || has(CF_DIBV5) || has(CF_DIB) || has(CF_BITMAP),
        }
    }

    /// El portapapeles abierto; se cierra al soltarlo.
    pub struct Open(());

    impl Open {
        /// Otro programa puede tenerlo abierto un instante: unos
        /// reintentos cortos (este hilo no es el de la interfaz).
        pub fn new() -> Option<Open> {
            for _ in 0..10 {
                // SAFETY: sin ventana dueña; se cierra en `drop`.
                if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                    return Some(Open(()));
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            None
        }

        /// Las rutas de un `CF_HDROP`.
        pub fn files(&self) -> Option<Vec<PathBuf>> {
            // SAFETY: el portapapeles está abierto (self); el manejador es
            // suyo y no se libera.
            let drop = unsafe { GetClipboardData(CF_HDROP) };
            if drop.is_null() {
                return None;
            }
            // SAFETY: 0xFFFFFFFF pide el número de archivos.
            let n = unsafe { DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0) };
            let mut out = Vec::new();
            for i in 0..n.min(64) {
                // SAFETY: con búfer nulo devuelve la longitud sin el cero.
                let len = unsafe { DragQueryFileW(drop, i, std::ptr::null_mut(), 0) };
                let mut buf = vec![0u16; len as usize + 1];
                // SAFETY: `buf` tiene sitio para `len` caracteres y el cero.
                let got = unsafe { DragQueryFileW(drop, i, buf.as_mut_ptr(), len + 1) };
                buf.truncate(got as usize);
                use std::os::windows::ffi::OsStringExt;
                out.push(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
            }
            Some(out)
        }

        /// Llama a `f` con los bytes de `format` mientras siguen
        /// bloqueados (sin copiarlos).
        pub fn with_bytes<T>(&self, format: u32, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
            // SAFETY: el portapapeles está abierto (self).
            let handle = unsafe { GetClipboardData(format) };
            if handle.is_null() {
                return None;
            }
            // SAFETY: los datos del portapapeles son memoria global; se
            // bloquea, se lee dentro de su tamaño y se desbloquea.
            unsafe {
                let size = GlobalSize(handle);
                if size == 0 || size > MAX_BYTES {
                    return None;
                }
                let ptr = GlobalLock(handle);
                if ptr.is_null() {
                    return None;
                }
                let out = f(std::slice::from_raw_parts(ptr.cast::<u8>(), size));
                GlobalUnlock(handle);
                Some(out)
            }
        }

        /// El formato de imagen que se lee: «PNG» si está; si no, el
        /// primero que pusiera el programa de origen (`EnumClipboardFormats`
        /// da los originales antes que los sintetizados). Pedir un formato
        /// sintetizado (un DIB a partir de un `CF_BITMAP`) deja una copia
        /// de la imagen en este proceso que Windows no suelta.
        pub fn image_format(&self) -> Option<u32> {
            let png = png_format();
            if has(png) {
                return Some(png);
            }
            let mut f = 0;
            loop {
                // SAFETY: el portapapeles está abierto (self).
                f = unsafe { EnumClipboardFormats(f) };
                if f == 0 {
                    return None;
                }
                if matches!(f, CF_BITMAP | CF_DIB | CF_DIBV5) {
                    return Some(f);
                }
            }
        }

        /// Un `CF_BITMAP` a RGBA con `GetDIBits`, en un búfer propio que se
        /// suelta al terminar.
        pub fn bitmap_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
            use windows_sys::Win32::Graphics::Gdi::{
                BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits,
                GetObjectW, ReleaseDC,
            };
            // SAFETY: el portapapeles está abierto (self); el mapa de bits
            // es suyo y solo se lee.
            let hbm = unsafe { GetClipboardData(CF_BITMAP) };
            if hbm.is_null() {
                return None;
            }
            let mut bm = BITMAP::default();
            let size = i32::try_from(std::mem::size_of::<BITMAP>()).ok()?;
            // SAFETY: `bm` tiene el tamaño que se indica.
            if unsafe { GetObjectW(hbm, size, (&raw mut bm).cast()) } == 0 {
                return None;
            }
            if bm.bmWidth <= 0 || bm.bmHeight <= 0 {
                return None;
            }
            let (w, h) = (bm.bmWidth.unsigned_abs(), bm.bmHeight.unsigned_abs());
            if u64::from(w) * u64::from(h) > super::MAX_PIXELS {
                return None;
            }
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: 40,
                    biWidth: bm.bmWidth,
                    // Negativo: de arriba abajo.
                    biHeight: -bm.bmHeight,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; usize::try_from(u64::from(w) * u64::from(h) * 4).ok()?];
            // SAFETY: `px` tiene sitio para `h` filas de `w` píxeles de 32
            // bits; el DC de pantalla se devuelve enseguida.
            let lines = unsafe {
                let dc = GetDC(std::ptr::null_mut());
                let n = GetDIBits(
                    dc,
                    hbm,
                    0,
                    h,
                    px.as_mut_ptr().cast(),
                    &raw mut info,
                    DIB_RGB_COLORS,
                );
                ReleaseDC(std::ptr::null_mut(), dc);
                n
            };
            if u32::try_from(lines).ok()? != h {
                return None;
            }
            // BGRX a RGBA opaco.
            for p in px.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
                p[3] = 255;
            }
            Some((w, h, px))
        }

        pub fn is_bitmap(&self, format: u32) -> bool {
            format == CF_BITMAP
        }

        pub fn is_png(&self, format: u32) -> bool {
            format == png_format()
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: lo abrió `Open::new`.
            unsafe { CloseClipboard() };
        }
    }
}

/// Lo que hay en el portapapeles, sin abrirlo: rápido, vale en el hilo de
/// la interfaz.
#[cfg(windows)]
pub fn peek() -> Option<Kind> {
    choose(win::formats())
}

#[cfg(not(windows))]
pub fn peek() -> Option<Kind> {
    None
}

/// Lee el portapapeles y deja listo lo que se pega, con miniaturas.
/// Bloquea: nunca en el hilo de la interfaz.
#[cfg(windows)]
pub fn take() -> Result<Vec<Picked>, &'static str> {
    sweep_stale();
    let clip = win::Open::new().ok_or(t!(UNREADABLE))?;
    if let Some(paths) = clip.files() {
        drop(clip);
        return files::describe(paths).map(files::with_thumbs);
    }
    let format = clip.image_format().ok_or(t!(UNREADABLE))?;
    let dir = paste_dir();
    if clip.is_png(format) {
        // Una copia corta: el portapapeles no se queda bloqueado mientras
        // se decodifica.
        let png = clip
            .with_bytes(format, <[u8]>::to_vec)
            .ok_or(t!(UNREADABLE))?;
        drop(clip);
        return save_png(&dir, &png).map(|p| vec![p]);
    }
    let pixels = if clip.is_bitmap(format) {
        clip.bitmap_rgba()
    } else {
        clip.with_bytes(format, dib_to_rgba).flatten()
    };
    let (w, h, rgba) = pixels.ok_or(t!(UNREADABLE))?;
    drop(clip);
    save_rgba(&dir, w, h, &rgba).map(|p| vec![p])
}

#[cfg(not(windows))]
pub fn take() -> Result<Vec<Picked>, &'static str> {
    Err(t!(UNREADABLE))
}

// DIBV5 de arriba abajo, BGRA con máscara de alfa y espacio sRGB.
#[cfg(any(windows, test))]
fn write_dib(out: &mut [u8], width: u32, height: u32, pixels: &[u8], channels: usize) {
    let header = &mut out[..124];
    header.fill(0);
    for (offset, value) in [
        (0, 124),
        (4, width),
        (8, height.wrapping_neg()),
        (12, (32 << 16) | 1),
        (16, 3),
        (20, width * height * 4),
        (40, 0xff0000),
        (44, 0xff00),
        (48, 0xff),
        (52, 0xff000000),
        (56, 0x73524742),
    ] {
        header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (dst, src) in out[124..]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(pixels.chunks_exact(channels))
    {
        dst.copy_from_slice(&[src[2], src[1], src[0], src.get(3).copied().unwrap_or(255)]);
    }
}

#[cfg(windows)]
pub fn put_picture(owner: isize, pixels: &crate::bridge::Pixels) -> bool {
    let channels = match pixels {
        crate::bridge::Pixels::Rgb(_) => 3,
        crate::bridge::Pixels::Rgba(_) => 4,
    };
    let (w, h) = (pixels.width(), pixels.height());
    put(owner, 17, 124 + w as usize * h as usize * 4, |out| {
        write_dib(out, w, h, pixels.as_bytes(), channels);
    })
}

#[cfg(windows)]
pub fn put_text(owner: isize, text: &str) -> bool {
    put(owner, 13, (text.encode_utf16().count() + 1) * 2, |out| {
        for (dest, value) in out
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(text.encode_utf16().chain([0]))
        {
            dest.copy_from_slice(&value.to_le_bytes());
        }
    })
}

#[cfg(windows)]
fn put(owner: isize, format: u32, len: usize, fill: impl FnOnce(&mut [u8])) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };

    // SAFETY: el bloque es nuestro hasta el éxito de SetClipboardData. La vista
    // solo vive bajo GlobalLock, con la longitud de la reserva.
    unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, len);
        if block.is_null() {
            return false;
        }
        let base = GlobalLock(block);
        if base.is_null() {
            GlobalFree(block);
            return false;
        }
        fill(std::slice::from_raw_parts_mut(base.cast(), len));
        GlobalUnlock(block);
        if OpenClipboard(owner as _) != 0 {
            let sent = EmptyClipboard() != 0 && !SetClipboardData(format, block).is_null();
            CloseClipboard();
            if sent {
                return true;
            }
        }
        GlobalFree(block);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un DIB de 2×2 con cabecera de 40 bytes.
    fn dib(bits: u16, compression: u32, height: i32, masks: &[u32], pixels: &[u8]) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&40u32.to_le_bytes());
        d.extend_from_slice(&2i32.to_le_bytes());
        d.extend_from_slice(&height.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&bits.to_le_bytes());
        d.extend_from_slice(&compression.to_le_bytes());
        d.extend_from_slice(&[0; 20]);
        for m in masks {
            d.extend_from_slice(&m.to_le_bytes());
        }
        d.extend_from_slice(pixels);
        d
    }

    #[test]
    fn dib_24_bits_bottom_up_with_padding() {
        // Fila de abajo primero; 2 px × 3 bytes = 6, relleno hasta 8.
        let px = [
            0, 0, 255, 0, 255, 0, 0, 0, // abajo: rojo, verde
            255, 0, 0, 255, 255, 255, 0, 0, // arriba: azul, blanco
        ];
        let (w, h, rgba) = dib_to_rgba(&dib(24, 0, 2, &[], &px)).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            rgba,
            [
                0, 0, 255, 255, 255, 255, 255, 255, 255, 0, 0, 255, 0, 255, 0, 255
            ]
        );
    }

    #[test]
    fn dib_32_bits_alpha_rules() {
        // BI_RGB de 40 bytes: el cuarto byte no cuenta.
        let px = [1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0];
        let (_, _, rgba) = dib_to_rgba(&dib(32, 0, -2, &[], &px)).unwrap();
        assert_eq!(&rgba[..8], &[3, 2, 1, 255, 6, 5, 4, 255]);
        // BI_ALPHABITFIELDS con alfa entero a 0: opaca.
        let masks = [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000];
        let (_, _, rgba) = dib_to_rgba(&dib(32, 6, -2, &masks, &px)).unwrap();
        assert!(rgba.chunks(4).all(|p| p[3] == 255));
        // Con alfa de verdad: se respeta.
        let mut px = px;
        px[3] = 128;
        let (_, _, rgba) = dib_to_rgba(&dib(32, 6, -2, &masks, &px)).unwrap();
        assert_eq!((rgba[3], rgba[7]), (128, 0));
        // BITFIELDS con otro orden (RGBA en memoria).
        let masks = [0x0000_00ff, 0x0000_ff00, 0x00ff_0000];
        let (_, _, rgba) = dib_to_rgba(&dib(32, 3, -2, &masks, &px)).unwrap();
        assert_eq!(&rgba[..4], &[1, 2, 3, 255]);
    }

    #[test]
    fn bad_dibs_are_refused() {
        let px = [0u8; 16];
        assert!(dib_to_rgba(&[]).is_none());
        assert!(dib_to_rgba(&dib(8, 0, 2, &[], &px)).is_none());
        assert!(dib_to_rgba(&dib(32, 1, 2, &[], &px)).is_none());
        // Faltan píxeles.
        assert!(dib_to_rgba(&dib(32, 0, 2, &[], &px[..10])).is_none());
        // Enorme: ni se intenta.
        let mut huge = dib(32, 0, 2, &[], &px);
        huge[4..8].copy_from_slice(&100_000i32.to_le_bytes());
        huge[8..12].copy_from_slice(&100_000i32.to_le_bytes());
        assert!(dib_to_rgba(&huge).is_none());
    }

    #[test]
    fn text_wins_over_an_image_and_files_over_all() {
        let f = |files, text, image| choose(Formats { files, text, image });
        assert_eq!(f(true, true, true), Some(Kind::Files));
        assert_eq!(f(false, true, true), None);
        assert_eq!(f(false, false, true), Some(Kind::Image));
        assert_eq!(f(false, false, false), None);
    }

    #[test]
    fn pasted_pictures_become_small_files() {
        let dir = std::env::temp_dir().join(format!("dl-pegar-{}", std::process::id()));
        let rgba = vec![90u8; 200 * 100 * 4];
        let p = save_rgba(&dir, 200, 100, &rgba).unwrap();
        assert!(p.name.starts_with("captura-") && p.name.ends_with(".png"));
        assert_eq!(p.size, std::fs::metadata(&p.path).unwrap().len());
        let t = p.thumb.unwrap();
        assert_eq!((t.width, t.height), (64, 32));
        // El PNG guardado tal cual.
        let png = std::fs::read(&p.path).unwrap();
        let q = save_png(&dir, &png).unwrap();
        assert_eq!(std::fs::read(&q.path).unwrap(), png);
        assert_ne!(p.path, q.path);
        assert!(save_png(&dir, b"no es png").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_our_pasted_files_are_deleted() {
        let dir = paste_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let ours = dir.join("captura-x.png");
        std::fs::write(&ours, b"x").unwrap();
        assert!(is_pasted(&ours));
        let other = std::env::temp_dir().join(format!("dl-otro-{}.png", std::process::id()));
        std::fs::write(&other, b"x").unwrap();
        assert!(!is_pasted(&other));
        forget(&other);
        assert!(other.exists());
        forget(&ours);
        assert!(!ours.exists());
        std::fs::remove_file(&other).unwrap();
    }

    #[test]
    fn clipboard_dib_roundtrip_keeps_orientation_and_alpha() {
        let pixels = [12, 23, 34, 80, 91, 102, 13, 255];
        let mut dib = [0; 132];
        write_dib(&mut dib, 1, 2, &pixels[..6], 3);
        assert_eq!(
            dib_to_rgba(&dib),
            Some((1, 2, vec![12, 23, 34, 255, 80, 91, 102, 255]))
        );
        write_dib(&mut dib, 1, 2, &pixels, 4);
        assert_eq!(dib_to_rgba(&dib), Some((1, 2, pixels.to_vec())));
    }
}
