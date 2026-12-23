//! La tarjeta de una canción como imagen: carátula, título, artista y, si se
//! quiere, un trozo corto de letra, con Lily al lado. Se compone aquí, sin
//! ventanas; el usuario decide si la envía.

/// Una imagen en RGBA. Con Lily, el color ya viene multiplicado por su alfa.
#[derive(Clone, Copy)]
pub struct Picture<'a> {
    pub width: usize,
    pub height: usize,
    pub rgba: &'a [u8],
}

pub struct Poster<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    /// Un trozo de letra: solo se usan las primeras [`MAX_LINES`] líneas.
    pub lyric: &'a [String],
    pub cover: Option<Picture<'a>>,
    pub lily: Option<Picture<'a>>,
    /// El color de la carátula.
    pub accent: [u8; 3],
}

/// La letra es de sus autores: solo una cita corta.
pub const MAX_LINES: usize = 4;
pub const WIDTH: usize = 1080;
pub const HEIGHT: usize = 480;
const COVER: usize = 352;
const EDGE: usize = 64;

/// Dibuja la tarjeta. Devuelve RGBA de [`WIDTH`]×[`HEIGHT`].
pub fn draw(p: &Poster) -> Option<Vec<u8>> {
    let mut canvas = vec![0u8; WIDTH * HEIGHT * 4];
    background(&mut canvas, p.accent);
    let cover_at = (EDGE, EDGE);
    if let Some(cover) = p.cover.filter(valid) {
        fit(&mut canvas, cover, cover_at, COVER);
    } else {
        blank(&mut canvas, cover_at);
    }
    let mut right = WIDTH - EDGE;
    if let Some(lily) = p.lily.filter(valid) {
        let (x, y) = (
            WIDTH.checked_sub(lily.width + 24)?,
            HEIGHT.checked_sub(lily.height)?,
        );
        over(&mut canvas, lily, (x, y));
        right = x + lily.width / 5;
    }
    let left = EDGE + COVER + 48;
    let width = right.saturating_sub(left);
    let lyric: Vec<&str> = p
        .lyric
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .take(MAX_LINES)
        .collect();
    let mut texts = Vec::new();
    let (title_size, title_top) = if lyric.is_empty() {
        (56, 118)
    } else {
        (40, 58)
    };
    let title_tall = tall(title_size, 2);
    texts.push(Text {
        text: p.title.to_owned(),
        area: (left, title_top, width, title_tall),
        size: title_size,
        weight: 800,
        color: [255, 255, 255],
        lines: 2,
        bottom: false,
    });
    texts.push(Text {
        text: p.artist.to_owned(),
        area: (left, title_top + title_tall + 4, width, 40),
        size: 28,
        weight: 500,
        color: [214, 206, 240],
        lines: 1,
        bottom: false,
    });
    if !lyric.is_empty() {
        texts.push(Text {
            text: lyric.join("\n"),
            area: (left, 222, width, 176),
            size: 29,
            weight: 700,
            color: [255, 186, 170],
            lines: MAX_LINES,
            bottom: false,
        });
    }
    texts.push(Text {
        text: "LilyMusic".into(),
        area: (left, HEIGHT - EDGE - 28, width, 30),
        size: 20,
        weight: 700,
        color: [176, 166, 214],
        lines: 1,
        bottom: true,
    });
    write(&mut canvas, &texts)?;
    Some(canvas)
}

/// Alto de unas líneas de este tamaño.
fn tall(size: usize, lines: usize) -> usize {
    (size * 4 / 3 + 2) * lines
}

fn valid(p: &Picture) -> bool {
    p.width > 0 && p.height > 0 && p.rgba.len() == p.width * p.height * 4
}

/// Violeta profundo, con un brillo del color de la carátula arriba a la
/// izquierda y otro lavanda abajo a la derecha.
fn background(canvas: &mut [u8], accent: [u8; 3]) {
    let deep = [24f32, 17., 48.];
    let lavender = [92f32, 78., 176.];
    for (i, p) in canvas.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = ((i % WIDTH) as f32, (i / WIDTH) as f32);
        let glow = |cx: f32, cy: f32, r: f32| {
            let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() / r;
            (1. - d).clamp(0., 1.).powi(2)
        };
        let warm = glow(180., 60., 760.) * 0.5;
        let cool = glow(WIDTH as f32, HEIGHT as f32, 720.) * 0.75;
        // Un grano mínimo evita las bandas del degradado.
        let grain = ((i * 7919 + i / WIDTH * 104_729) % 97) as f32 / 97. - 0.5;
        for c in 0..3 {
            let v = deep[c]
                + (f32::from(accent[c]) - deep[c]) * warm
                + (lavender[c] - deep[c]) * cool
                + grain;
            p[c] = v.clamp(0., 255.) as u8;
        }
        p[3] = 255;
    }
}

/// Cuánto cubre un cuadrado de `side` con esquinas redondas el punto `(x, y)`.
fn inside(x: usize, y: usize, side: usize) -> f32 {
    const R: f32 = 30.;
    let half = side as f32 / 2.;
    let edge = |v: usize| ((v as f32 + 0.5 - half).abs() - (half - R)).max(0.);
    let (dx, dy) = (edge(x), edge(y));
    (R - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0., 1.)
}

fn blend(p: &mut [u8], color: [u8; 3], alpha: f32) {
    for (c, v) in p.iter_mut().zip(color) {
        *c = (f32::from(*c) + (f32::from(v) - f32::from(*c)) * alpha) as u8;
    }
}

/// Sin carátula: un cuadrado de cristal.
fn blank(canvas: &mut [u8], (left, top): (usize, usize)) {
    for y in 0..COVER {
        for x in 0..COVER {
            let p = &mut canvas[((top + y) * WIDTH + left + x) * 4..][..4];
            blend(p, [190, 180, 240], inside(x, y, COVER) * 0.22);
        }
    }
}

/// La carátula recortada al centro y con dos muestras por eje.
fn fit(canvas: &mut [u8], from: Picture, (left, top): (usize, usize), side: usize) {
    let square = from.width.min(from.height);
    let (ox, oy) = ((from.width - square) / 2, (from.height - square) / 2);
    for y in 0..side {
        for x in 0..side {
            let mut sum = [0u32; 3];
            for k in 0..4 {
                let sx = ox + (x * 4 + 1 + (k & 1) * 2) * square / (side * 4);
                let sy = oy + (y * 4 + 1 + (k >> 1) * 2) * square / (side * 4);
                let s = &from.rgba[(sy * from.width + sx) * 4..][..4];
                for c in 0..3 {
                    sum[c] += u32::from(s[c]);
                }
            }
            let color = sum.map(|c| (c / 4) as u8);
            let p = &mut canvas[((top + y) * WIDTH + left + x) * 4..][..4];
            blend(p, color, inside(x, y, side));
        }
    }
}

/// Pone encima una imagen con el alfa ya multiplicado.
fn over(canvas: &mut [u8], from: Picture, (left, top): (usize, usize)) {
    for (y, row) in from.rgba.chunks_exact(from.width * 4).enumerate() {
        let line = &mut canvas[((top + y) * WIDTH + left) * 4..][..from.width * 4];
        for (p, s) in line
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(row.as_chunks::<4>().0)
        {
            let rest = 255 - u32::from(s[3]);
            for c in 0..3 {
                p[c] = (u32::from(s[c]) + (u32::from(p[c]) * rest + 127) / 255).min(255) as u8;
            }
        }
    }
}

struct Text {
    text: String,
    /// Izquierda, arriba, ancho y alto.
    area: (usize, usize, usize, usize),
    size: usize,
    weight: i32,
    color: [u8; 3],
    /// Más de una: parte por palabras y termina en puntos si no cabe.
    lines: usize,
    bottom: bool,
}

#[cfg(not(windows))]
fn write(_: &mut [u8], _: &[Text]) -> Option<()> {
    None
}

/// Escribe con las letras de Windows sobre una copia de la tarjeta en
/// memoria: la app no lleva otro motor de texto fuera de sus ventanas.
#[cfg(windows)]
fn write(canvas: &mut [u8], texts: &[Text]) -> Option<()> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::*;

    struct Dc(HDC, HBITMAP, HGDIOBJ);
    impl Drop for Dc {
        fn drop(&mut self) {
            // SAFETY: los creó `write` y ya no se usan.
            unsafe {
                if !self.2.is_null() {
                    SelectObject(self.0, self.2);
                }
                if !self.1.is_null() {
                    DeleteObject(self.1);
                }
                DeleteDC(self.0);
            }
        }
    }

    // SAFETY: superficie propia en memoria. `bits` apunta a WIDTH×HEIGHT×4
    // bytes que viven hasta que se suelta `dc`; se vacía GDI antes de leer.
    unsafe {
        let hdc = CreateCompatibleDC(std::ptr::null_mut());
        if hdc.is_null() {
            return None;
        }
        let mut dc = Dc(hdc, std::ptr::null_mut(), std::ptr::null_mut());
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: WIDTH as i32,
            biHeight: -(HEIGHT as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits = std::ptr::null_mut();
        dc.1 = CreateDIBSection(
            hdc,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if dc.1.is_null() || bits.is_null() {
            return None;
        }
        dc.2 = SelectObject(hdc, dc.1);
        let shared = std::slice::from_raw_parts_mut(bits.cast::<u8>(), canvas.len());
        for (to, from) in shared
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(canvas.as_chunks::<4>().0)
        {
            *to = [from[2], from[1], from[0], 255];
        }
        SetBkMode(hdc, TRANSPARENT as i32);
        let face: Vec<u16> = "Segoe UI Variable Display\0".encode_utf16().collect();
        // Un texto vacío no se dibuja: GDI lee del puntero aunque mida cero.
        for t in texts.iter().filter(|t| !t.text.is_empty()) {
            let font = CreateFontW(
                -(t.size as i32),
                0,
                0,
                0,
                t.weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32,
                0,
                face.as_ptr(),
            );
            if font.is_null() {
                continue;
            }
            let old = SelectObject(hdc, font);
            SetTextColor(
                hdc,
                u32::from(t.color[0]) | u32::from(t.color[1]) << 8 | u32::from(t.color[2]) << 16,
            );
            let (x, y, w, h) = t.area;
            let mut area = RECT {
                left: x as i32,
                top: y as i32,
                right: (x + w) as i32,
                bottom: (y + h) as i32,
            };
            let mut text: Vec<u16> = t.text.encode_utf16().take(400).collect();
            let format = DT_NOPREFIX
                | DT_END_ELLIPSIS
                | match (t.lines, t.bottom) {
                    (1, true) => DT_SINGLELINE | DT_BOTTOM,
                    (1, false) => DT_SINGLELINE | DT_TOP,
                    _ => DT_WORDBREAK | DT_EDITCONTROL,
                };
            DrawTextW(hdc, text.as_mut_ptr(), text.len() as i32, &mut area, format);
            SelectObject(hdc, old);
            DeleteObject(font);
        }
        GdiFlush();
        for (to, from) in canvas
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(shared.as_chunks::<4>().0)
        {
            *to = [from[2], from[1], from[0], 255];
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack;

    #[cfg(windows)]
    #[test]
    fn a_card_with_everything_and_another_with_nothing() {
        let (atlas, clip) = pack::find("base", "", "quieta").unwrap();
        let mut full = vec![0; pack::BYTES];
        atlas.paint(clip, 0, &mut full).unwrap();
        let cover: Vec<u8> = (0..64 * 48)
            .flat_map(|i| [(i % 64 * 4) as u8, 90, (i / 48 * 3) as u8, 255])
            .collect();
        let lyric: Vec<String> = (0..9)
            .map(|i| format!("Verso inventado número {i}"))
            .collect();
        let poster = Poster {
            title: "Luz de luna en la ventana y otras cosas que pasan de noche",
            artist: "Marea Alta",
            lyric: &lyric,
            cover: Some(Picture {
                width: 64,
                height: 48,
                rgba: &cover,
            }),
            lily: Some(Picture {
                width: pack::WIDTH,
                height: pack::HEIGHT,
                rgba: &full,
            }),
            accent: [240, 120, 100],
        };
        let out = draw(&poster).unwrap();
        assert_eq!(out.len(), WIDTH * HEIGHT * 4);
        assert!(out.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        // Hay letras blancas donde va el título.
        let white = |out: &[u8]| {
            out.as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[..3] == [255, 255, 255])
                .count()
        };
        assert!(white(&out) > 300);
        if let Some(dir) = std::env::var_os("LILY_TARJETA") {
            save(&dir, "completa.png", &out);
        }
        // Una carátula que no cuadra se ignora: nada se lee fuera.
        let bare = Poster {
            title: "Sí",
            artist: "",
            lyric: &[],
            cover: Some(Picture {
                width: 900,
                height: 900,
                rgba: &cover,
            }),
            lily: None,
            accent: [90, 120, 240],
        };
        let out = draw(&bare).unwrap();
        assert!(white(&out) > 50);
        if let Some(dir) = std::env::var_os("LILY_TARJETA") {
            save(&dir, "sencilla.png", &out);
        }
    }

    fn save(dir: &std::ffi::OsStr, name: &str, rgba: &[u8]) {
        let path = std::path::Path::new(dir).join(name);
        image::save_buffer(
            path,
            rgba,
            WIDTH as u32,
            HEIGHT as u32,
            image::ColorType::Rgba8,
        )
        .unwrap();
    }
}
