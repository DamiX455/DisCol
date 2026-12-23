//! Acciones de adjuntos y reconocimiento de la imagen ya abierta.
//! No se inicia ningún hilo hasta que se pulsa una acción.
use super::{AttachmentData, Controller};
use crate::{AppWindow, Viewer};
use dl_core::cdn;
use slint::ComponentHandle;
use slint::winit_030::winit::event::{TouchPhase, WindowEvent};
use std::rc::Rc;

pub(super) fn connect(c: &Rc<Controller>) {
    let g = c.window.global::<Viewer>();
    g.on_anchor(anchor);
    let weak = Rc::downgrade(c);
    g.on_action(move |kind, url, cached| {
        if let Some(c) = weak.upgrade() {
            action(&c, &kind, &url, cached);
        }
    });
    let weak = Rc::downgrade(c);
    g.on_read_image(move || {
        if let Some(c) = weak.upgrade() {
            read_image(&c);
        }
    });
}

pub(super) fn reset(c: &Controller) {
    let g = c.window.global::<Viewer>();
    g.set_generation(g.get_generation().wrapping_add(1));
    g.set_ocr_text(Default::default());
    g.set_reading(false);
}

/// La coordenada del píxel bajo el puntero se conserva al cambiar la escala.
fn anchor(pan: f32, pointer: f32, ratio: f32) -> f32 {
    pointer + (pan - pointer) * ratio
}

#[derive(Default)]
pub(super) struct Pinch {
    cursor: (f32, f32),
    fingers: [Option<(u64, f32, f32)>; 2],
}

impl Pinch {
    fn distance(&self) -> Option<(f32, f32, f32)> {
        let [Some((_, x, y)), Some((_, u, v))] = self.fingers else {
            return None;
        };
        Some(((x - u).hypot(y - v).max(1.), (x + u) / 2., (y + v) / 2.))
    }

    pub(super) fn input(&mut self, w: &AppWindow, event: &WindowEvent) -> bool {
        if !w.get_lightbox_open()
            || !w.global::<crate::AttachmentOptions>().get_enabled()
            || matches!(event, WindowEvent::Focused(false))
        {
            self.fingers = [None; 2];
            return false;
        }
        let scale = w.window().scale_factor();
        let (factor, x, y) = match event {
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x as f32 / scale, position.y as f32 / scale);
                return false;
            }
            WindowEvent::PinchGesture { delta, .. } if self.distance().is_none() => {
                (1. + *delta as f32, self.cursor.0, self.cursor.1)
            }
            WindowEvent::Touch(touch) => {
                let before = self.distance();
                let x = touch.location.x as f32 / scale;
                let y = touch.location.y as f32 / scale;
                if touch.phase == TouchPhase::Started {
                    if y < 40. || y > w.window().size().height as f32 / scale - 72. {
                        return false;
                    }
                    if let Some(slot) = self.fingers.iter_mut().find(|p| p.is_none()) {
                        *slot = Some((touch.id, x, y));
                    }
                    return false;
                }
                let Some(slot) = self
                    .fingers
                    .iter_mut()
                    .find(|p| p.is_some_and(|q| q.0 == touch.id))
                else {
                    return false;
                };
                if touch.phase != TouchPhase::Moved {
                    *slot = None;
                    return false;
                }
                *slot = Some((touch.id, x, y));
                let (Some((old, ..)), Some((new, x, y))) = (before, self.distance()) else {
                    return false;
                };
                (new / old, x, y)
            }
            _ => return false,
        };
        let g = w.global::<Viewer>();
        g.set_pinch_x(x);
        g.set_pinch_y(y);
        g.set_pinch_factor(factor.clamp(0.5, 2.));
        g.set_pinch_tick(g.get_pinch_tick().wrapping_add(1));
        true
    }
}

/// Un enlace a una página no es un archivo. Para esos GIF se guarda el
/// recurso animado o la imagen de su proxy, nunca el HTML de la página.
fn source(a: &AttachmentData, picture: bool) -> Option<&str> {
    let preview = a.image.as_ref().map(|r| r.url.as_str());
    if picture {
        // La misma petición limitada que genera la vista, por si el adjunto
        // aún no terminó de cargar. Nunca decodificar un vídeo como imagen.
        if let Some(url) = preview.filter(|s| cdn::allowed_embed_image(s)) {
            return Some(url);
        }
        if a.clip.is_some() {
            return None;
        }
    }
    if cdn::allowed(&a.url) {
        return Some(&a.url);
    }
    a.gif
        .iter()
        .map(String::as_str)
        .find(|s| cdn::allowed_gif(s))
        .or_else(|| {
            (a.clip.is_none())
                .then_some(preview)
                .flatten()
                .filter(|s| cdn::allowed_embed_image(s))
        })
}

fn suggested(name: &str) -> &str {
    if name.is_empty()
        || name.len() > 180
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return "adjunto";
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|s| {
            stem.strip_prefix(s)
                .is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit())
        })
    {
        return "adjunto";
    }
    name
}

#[cfg(windows)]
fn native_pixels(image: &slint::Image) -> Option<crate::bridge::Pixels> {
    use crate::bridge::Pixels;
    if image.size().width == 0 || image.size().height == 0 {
        return None;
    }
    // Slint comparte el búfer original de ambos formatos. Pedir RGBA
    // directamente convertiría toda una foto RGB y duplicaría la memoria.
    image
        .to_rgb8()
        .map(Pixels::Rgb)
        .or_else(|| image.to_rgba8().map(Pixels::Rgba))
}

#[cfg(windows)]
fn action(c: &Controller, kind: &str, url: &str, cached: slint::Image) {
    if !super::web_url_ok(url) {
        return;
    }
    if kind == "open" {
        c.open_url(url);
        return;
    }
    let Some(owner) = crate::system::native_hwnd(c.window.window()) else {
        return;
    };
    let state = c.state.borrow();
    let Some(a) = state
        .data
        .iter()
        .flat_map(|r| &r.attachments)
        .find(|a| a.url == url)
    else {
        return;
    };
    if kind == "link" {
        drop(state);
        if !crate::clipboard::put_text(owner, url) {
            c.show_error(t!("No se pudo copiar el enlace."));
        }
        return;
    }
    let picture = kind == "image";
    if !picture && kind != "save" {
        return;
    }
    let src = source(a, picture).map(str::to_owned);
    let name =
        if a.url.starts_with("https://cdn.discordapp.com/stickers/") && a.url.ends_with(".json") {
            "sticker.json"
        } else if a.url.starts_with("https://media.discordapp.net/stickers/") {
            if a.url.contains(".gif?") {
                "sticker.gif"
            } else {
                "sticker.png"
            }
        } else if !a.gif.is_empty() && !cdn::allowed(&a.url) {
            if src.as_deref().is_some_and(|s| s.contains("format=webp")) {
                "imagen.webp"
            } else {
                "imagen.gif"
            }
        } else {
            suggested(&a.name)
        }
        .to_owned();
    drop(state);
    let pixels = if picture {
        native_pixels(&cached)
    } else {
        None
    };
    let weak = c.window.as_weak();
    let result = worker(move || {
        let ok = if let Some(pixels) = pixels {
            crate::clipboard::put_picture(owner, &pixels)
        } else if let Some(src) = src {
            if picture {
                fetch_picture(owner, src)
            } else {
                save(&src, &name)
            }
        } else {
            false
        };
        if !ok {
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.set_error_text(
                    if picture {
                        t!("No se pudo copiar la imagen.")
                    } else {
                        t!("No se pudo guardar el adjunto. Elige un archivo nuevo.")
                    }
                    .into(),
                );
                w.invoke_show_toast();
            });
        }
    });
    if !result {
        c.show_error(t!("Hay otra operación de adjuntos en curso."));
    }
}

#[cfg(not(windows))]
fn action(c: &Controller, kind: &str, url: &str, _: slint::Image) {
    if kind == "open" {
        c.open_url(url);
    }
}

#[cfg(windows)]
fn worker(task: impl FnOnce() + Send + 'static) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return false;
    }
    struct Busy;
    impl Drop for Busy {
        fn drop(&mut self) {
            BUSY.store(false, Ordering::Release);
        }
    }
    let guard = Busy;
    std::thread::Builder::new()
        .name("adjuntos".into())
        .spawn(move || {
            let _guard = guard;
            task();
        })
        .is_ok()
}

#[cfg(windows)]
fn fetch_picture(owner: isize, url: String) -> bool {
    use crate::images::{Loader, MAX_BODY, MAX_TARGET, catch_decode, decode};
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    let Some(body) = rt.block_on(async { Loader::new(None)?.file(&url, MAX_BODY).await }) else {
        return false;
    };
    drop(rt);
    let Ok(Ok(pixels)) = catch_decode(|| decode(&body, MAX_TARGET, MAX_TARGET)) else {
        return false;
    };
    drop(body);
    crate::clipboard::put_picture(owner, &pixels)
}

#[cfg(any(windows, test))]
fn download_size(total: u64, more: u64) -> Option<u64> {
    total.checked_add(more).filter(|&n| n <= 500 * 1024 * 1024)
}
#[test]
fn download_limit() {
    let max = 500 * 1024 * 1024;
    assert_eq!(download_size(0, max), Some(max));
    assert_eq!(download_size(0, max + 1), None);
    assert_eq!(download_size(max, 1), None);
    assert_eq!(download_size(1, u64::MAX), None);
}
#[cfg(windows)]
fn save(url: &str, name: &str) -> bool {
    use std::io::Write;
    use std::time::Duration;
    let Some(path) = rfd::FileDialog::new().set_file_name(name).save_file() else {
        return true;
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    rt.block_on(async {
        let client = crate::tls::client()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(15 * 60))
            .build()
            .ok()?;
        crate::guard::contact(url, t!("Descargas"));
        let mut response = client.get(url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        download_size(0, response.content_length().unwrap_or(0))?;
        let mut total = 0;
        let mut file = std::fs::File::create_new(&path).ok()?;
        let result = async {
            while let Some(buf) = response.chunk().await.ok()? {
                total = download_size(total, buf.len() as u64)?;
                file.write_all(&buf).ok()?;
            }
            file.flush().ok()
        }
        .await;
        drop(file);
        if result.is_none() {
            let _ = std::fs::remove_file(path);
        }
        result
    })
    .is_some()
}

#[cfg(windows)]
fn read_image(c: &Controller) {
    use dl_core::idioma::{Idioma, actual};
    let g = c.window.global::<Viewer>();
    if g.get_reading() {
        return;
    }
    let Some(image) = native_pixels(&c.window.get_lightbox_image()) else {
        return;
    };
    let tag = match actual() {
        Idioma::Es => "es-ES",
        Idioma::En => "en-US",
        Idioma::Pt => "pt-BR",
    };
    let generation = g.get_generation();
    let weak = c.window.as_weak();
    g.set_reading(true);
    if !worker(move || {
        let text = recognize(&image, tag);
        let _ = weak.upgrade_in_event_loop(move |w| {
            let g = w.global::<Viewer>();
            if generation != g.get_generation() { return; }
            g.set_reading(false);
            match text {
                Some(t) if !t.trim().is_empty() => g.set_ocr_text(t.into()),
                other => {
                    w.set_error_text(if other.is_none() {
                        t!("No se pudo leer la imagen. Comprueba el idioma de OCR instalado en Windows.")
                    } else {
                        t!("No se encontró texto en la imagen.")
                    }.into());
                    w.invoke_show_toast();
                }
            }
        });
    }) {
        g.set_reading(false);
        c.show_error(t!("Hay otra operación de adjuntos en curso."));
    }
}

#[cfg(not(windows))]
fn read_image(_: &Controller) {}

#[cfg(any(windows, test))]
fn luma(p: &[u8]) -> u8 {
    let gray = (77 * u32::from(p[0]) + 150 * u32::from(p[1]) + 29 * u32::from(p[2])) >> 8;
    let alpha = u32::from(p.get(3).copied().unwrap_or(255));
    (255 - (255 - gray) * alpha / 255) as u8
}

#[cfg(windows)]
fn recognize(image: &crate::bridge::Pixels, tag: &str) -> Option<String> {
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

    // SAFETY: cada entrada correcta en el apartamento se equilibra en
    // este mismo hilo tras soltar todas las interfaces de WinRT.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ok()?;
    let run = || -> windows::core::Result<String> {
        let language = Language::CreateLanguage(&tag.into())?;
        let engine = OcrEngine::TryCreateFromLanguage(&language)?;
        let writer = DataWriter::new()?;
        let channels = match image {
            crate::bridge::Pixels::Rgb(_) => 3,
            crate::bridge::Pixels::Rgba(_) => 4,
        };
        // Gray8 de Windows: un byte por píxel. Convertir en bloques evita
        // reservar una segunda copia gris de toda la imagen.
        let mut gray = [0u8; 4096];
        for block in image.as_bytes().chunks(gray.len() * channels) {
            for (to, pixel) in gray.iter_mut().zip(block.chunks_exact(channels)) {
                *to = luma(pixel);
            }
            writer.WriteBytes(&gray[..block.len() / channels])?;
        }
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &writer.DetachBuffer()?,
            BitmapPixelFormat::Gray8,
            image.width() as i32,
            image.height() as i32,
        )?;
        Ok(engine.RecognizeAsync(&bitmap)?.join()?.Text()?.to_string())
    };
    let result = run();
    // SAFETY: RoInitialize tuvo éxito en este hilo.
    unsafe { RoUninitialize() };
    result.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_keeps_black_text_and_flattens_transparency() {
        assert_eq!(luma(&[0, 0, 0]), 0);
        assert_eq!(luma(&[255, 255, 255]), 255);
        assert_eq!(luma(&[0, 0, 0, 0]), 255);
        assert_eq!(luma(&[0, 0, 0, 128]), 127);
    }

    #[test]
    fn pinch_requires_two_contacts_and_uses_their_center() {
        let mut p = Pinch::default();
        p.fingers[0] = Some((1, 10., 30.));
        assert_eq!(p.distance(), None);
        p.fingers[1] = Some((2, 16., 38.));
        assert_eq!(p.distance(), Some((10., 13., 34.)));
    }

    #[test]
    fn zoom_keeps_point_under_pointer_after_pan() {
        for (pan, pointer, ratio) in [(42., -122., 1.25), (-3., 9., 0.7), (0., 0., 3.)] {
            let next = anchor(pan, pointer, ratio);
            assert!(((pointer - next) / ratio - (pointer - pan)).abs() < 0.001);
            assert!((anchor(next, pointer, 1. / ratio) - pan).abs() < 0.001);
        }
    }

    #[test]
    fn menu_only_downloads_media_and_never_uses_a_remote_path() {
        let mut a = AttachmentData {
            url: "https://cdn.discordapp.com/a.png?ex=123".into(),
            ..Default::default()
        };
        assert_eq!(source(&a, false), Some(a.url.as_str()));
        a.image = Some(super::super::ImageReq {
            key: crate::bridge::ImageKey::Attachment(42, 64, 64),
            url: "https://media.discordapp.net/a.png?width=64&height=64".into(),
            w: 64,
            h: 64,
        });
        assert_eq!(
            source(&a, true),
            Some("https://media.discordapp.net/a.png?width=64&height=64")
        );
        assert_eq!(source(&a, false), Some(a.url.as_str()));
        a.image = None;
        for url in [
            "file:///a",
            "https://cdn.discordapp.com.bad/a",
            "https://example.org/gif-page",
        ] {
            a.url = url.into();
            assert_eq!(source(&a, true), None);
        }
        a.gif.push("https://media.tenor.com/example.gif".into());
        assert_eq!(source(&a, false), Some(a.gif[0].as_str()));
        for name in [
            "..\\a",
            "NUL.txt",
            "C:archivo",
            "foto\u{202e}gnp.exe",
            "COM1",
        ] {
            assert_eq!(suggested(name), "adjunto");
        }
        assert_eq!(suggested("foto de hoy.png"), "foto de hoy.png");
    }
}
