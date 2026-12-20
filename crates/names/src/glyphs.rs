//! Las fuentes incluidas y sus contornos.

use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};

use crate::{Picture, Style};

/// Un punto en píxeles, con la y hacia abajo.
pub type Point = (f32, f32);

/// Letra de toda la app. El exe las lleva dentro, pero son páginas del propio
/// archivo: Windows solo lee las de la fuente elegida y no cuentan como
/// memoria privada.
pub struct AppFont {
    /// Clave del archivo de ajustes.
    pub key: &'static str,
    /// Nombre a la vista.
    pub label: &'static str,
    /// Familia que entiende el motor de texto.
    pub family: &'static str,
    pub data: &'static [u8],
}

macro_rules! font {
    ($file:literal) => {
        include_bytes!(concat!("../fuentes/", $file, ".ttf"))
    };
}

impl AppFont {
    pub const ALL: [AppFont; 6] = [
        AppFont {
            key: "inter",
            label: "Inter",
            family: "DisCol Inter",
            data: font!("inter"),
        },
        AppFont {
            key: "nunito",
            label: "Nunito",
            family: "DisCol Nunito",
            data: font!("nunito"),
        },
        AppFont {
            key: "atkinson",
            label: "Atkinson Hyperlegible",
            family: "DisCol Atkinson",
            data: font!("atkinson"),
        },
        AppFont {
            key: "lexend",
            label: "Lexend",
            family: "DisCol Lexend",
            data: font!("lexend"),
        },
        AppFont {
            key: "rubik",
            label: "Rubik",
            family: "DisCol Rubik",
            data: font!("rubik"),
        },
        AppFont {
            key: "grotesk",
            label: "Space Grotesk",
            family: "DisCol Grotesk",
            data: font!("grotesk"),
        },
    ];
}

/// Cómo escribe cada estilo.
pub struct Face {
    font: FontRef<'static>,
    /// Ancho de las letras respecto al original.
    stretch: f32,
    case: Case,
    tracking: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    /// Todo en mayúsculas del mismo alto.
    Upper,
    /// La fuente ya dibuja así las minúsculas.
    Font,
}

pub fn face(style: Style) -> Option<Face> {
    // Storm y Static comparten fuente: los distingue el material.
    static BOLD: &[u8] = font!("storm");
    let (data, stretch, case, tracking): (&'static [u8], f32, Case, f32) = match style {
        Style::Eclipse => (font!("eclipse"), 1.12, Case::Font, 0.05),
        Style::Void => (font!("void"), 1.12, Case::Upper, 0.1),
        Style::Horizon => (font!("horizon"), 1.0, Case::Upper, 0.03),
        Style::Ashes => (font!("ashes"), 1.1, Case::Upper, 0.13),
        Style::Storm => (BOLD, 1.2, Case::Upper, 0.07),
        Style::Blade => (font!("blade"), 1.12, Case::Upper, 0.1),
        Style::Static => (BOLD, 1.12, Case::Upper, 0.09),
        Style::Phantom => (font!("phantom"), 1.0, Case::Font, 0.04),
    };
    Some(Face {
        font: FontRef::new(data).ok()?,
        stretch,
        case,
        tracking,
    })
}

/// Una letra ya colocada: su centro y su ancho sirven para los adornos.
pub struct Placed {
    pub ch: char,
    pub left: f32,
    pub right: f32,
}

pub struct Line {
    /// Contornos cerrados, con la línea base en y = 0.
    pub contours: Vec<Vec<Point>>,
    pub letters: Vec<Placed>,
    pub width: f32,
}

struct Pen<'a> {
    out: &'a mut Vec<Vec<Point>>,
    x: f32,
    scale_x: f32,
    last: Point,
}

impl Pen<'_> {
    fn push(&mut self, x: f32, y: f32) {
        self.last = (x, y);
        let p = (self.x + x * self.scale_x, -y);
        if let Some(c) = self.out.last_mut() {
            c.push(p);
        }
    }
}

impl OutlinePen for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.out.push(Vec::new());
        self.push(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.push(x, y);
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (ax, ay) = self.last;
        let n = steps((x - ax).abs() + (y - ay).abs());
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let s = 1.0 - t;
            self.push(
                s * s * ax + 2.0 * s * t * cx + t * t * x,
                s * s * ay + 2.0 * s * t * cy + t * t * y,
            );
        }
    }
    fn curve_to(&mut self, bx: f32, by: f32, cx: f32, cy: f32, x: f32, y: f32) {
        let (ax, ay) = self.last;
        let n = steps((x - ax).abs() + (y - ay).abs());
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let s = 1.0 - t;
            let (p, q, r, u) = (s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t);
            self.push(
                p * ax + q * bx + r * cx + u * x,
                p * ay + q * by + r * cy + u * y,
            );
        }
    }
    fn close(&mut self) {}
}

/// Tramos de una curva: los justos para que no se noten.
fn steps(length: f32) -> usize {
    (length.sqrt() * 1.3).ceil().clamp(2.0, 14.0) as usize
}

impl Face {
    pub fn has(&self, c: char) -> bool {
        c == ' ' || self.font.charmap().map(c).is_some_and(|g| g.to_u32() != 0)
    }

    /// Las letras que se dibujan por `c`.
    fn cased(&self, c: char) -> impl Iterator<Item = char> + use<> {
        let upper = self.case != Case::Font && c.is_lowercase();
        let one = if upper { None } else { Some(c) };
        let many = upper.then(|| c.to_uppercase());
        one.into_iter().chain(many.into_iter().flatten())
    }

    fn writes(&self, c: char) -> bool {
        self.cased(c).all(|c| self.has(c))
    }

    /// Tamaño de fuente con el que una mayúscula mide `cap` píxeles.
    fn size_for(&self, cap: f32) -> f32 {
        let m = self.font.metrics(Size::new(1000.0), LocationRef::default());
        // Algunas fuentes no dan el alto de las mayúsculas: se mide la H.
        let height = self
            .font
            .charmap()
            .map('H')
            .and_then(|g| {
                self.font
                    .glyph_metrics(Size::new(1000.0), LocationRef::default())
                    .bounds(g)
            })
            .map(|b| b.y_max)
            .or(m.cap_height)
            .filter(|h| *h > 1.0)
            .unwrap_or(700.0);
        cap * 1000.0 / height
    }

    /// Escribe `text` con mayúsculas de `cap` píxeles. Si pasa de `max`, lo
    /// corta con puntos suspensivos.
    pub fn line(&self, text: &str, cap: f32, max: f32) -> Line {
        let size = self.size_for(cap);
        let mut count = text.chars().count();
        let full = self.measure(text.chars(), size, cap);
        let cut = full > max;
        if cut {
            while count > 1 && self.measure(text.chars().take(count).chain(['…']), size, cap) > max
            {
                count -= 1;
            }
        }
        let shown: String = text
            .chars()
            .take(count)
            .collect::<String>()
            .trim_end()
            .chars()
            .chain(cut.then_some('…'))
            .collect();
        let mut line = Line {
            contours: Vec::new(),
            letters: Vec::new(),
            width: 0.0,
        };
        let outlines = self.font.outline_glyphs();
        let size = Size::new(size);
        let metrics = self.font.glyph_metrics(size, LocationRef::default());
        let mut x = 0.0;
        for c in shown.chars() {
            for c in self.cased(c) {
                let Some(g) = self.font.charmap().map(c) else {
                    x += cap * 0.4;
                    continue;
                };
                let first = line.contours.len();
                if let Some(o) = outlines.get(g) {
                    let mut pen = Pen {
                        out: &mut line.contours,
                        x,
                        scale_x: self.stretch,
                        last: (0.0, 0.0),
                    };
                    let _ = o.draw(
                        DrawSettings::unhinted(size, LocationRef::default()),
                        &mut pen,
                    );
                }
                let xs = line.contours[first..].iter().flatten().map(|p| p.0);
                let left = xs.clone().fold(f32::MAX, f32::min);
                let right = xs.fold(f32::MIN, f32::max);
                if left < right {
                    line.letters.push(Placed { ch: c, left, right });
                }
                x += metrics.advance_width(g).unwrap_or(cap * 0.6) * self.stretch
                    + self.tracking * cap;
            }
        }
        line.width = (x - self.tracking * cap).max(1.0);
        line
    }

    /// Ancho de `text` sin cortar, con mayúsculas de `cap` píxeles.
    pub fn width(&self, text: &str, cap: f32) -> f32 {
        self.measure(text.chars(), self.size_for(cap), cap)
    }

    fn measure(&self, text: impl Iterator<Item = char>, size: f32, cap: f32) -> f32 {
        let metrics = self
            .font
            .glyph_metrics(Size::new(size), LocationRef::default());
        let mut x = -self.tracking * cap;
        for c in text {
            for c in self.cased(c) {
                x += self
                    .font
                    .charmap()
                    .map(c)
                    .and_then(|g| metrics.advance_width(g))
                    .unwrap_or(cap * 0.6)
                    * self.stretch
                    + self.tracking * cap;
            }
        }
        x
    }
}

/// Parte `name` en lo que va delante, lo que el estilo sabe escribir y lo que
/// va detrás (un emoji, por ejemplo), que se quedan con la letra normal.
/// `None` si el estilo no cubre más de la mitad de las letras: entonces todo
/// el nombre va normal, sin cuadros vacíos.
pub fn split(style: Style, name: &str) -> Option<(&str, &str, &str)> {
    let face = face(style)?;
    let (mut best, mut start) = (0..0, None);
    for (i, c) in name.char_indices().chain([(name.len(), '\0')]) {
        if c != '\0' && face.writes(c) {
            start.get_or_insert(i);
        } else if let Some(s) = start.take()
            && letters(&name[s..i]) > letters(&name[best.clone()])
        {
            best = s..i;
        }
    }
    let core = &name[best.clone()];
    let styled = letters(core);
    if styled == 0 || styled * 2 <= letters(name) {
        return None;
    }
    let from = best.start + (core.len() - core.trim_start().len());
    let to = best.end - (core.len() - core.trim_end().len());
    Some((&name[..from], &name[from..to], &name[to..]))
}

fn letters(s: &str) -> usize {
    s.chars().filter(|c| c.is_alphanumeric()).count()
}

/// Una frase escrita con una letra de la app, para elegirla sin cargarla en
/// el motor de texto. `size` en píxeles físicos.
pub fn sample(data: &'static [u8], text: &str, size: f32, rgb: [u8; 3]) -> Option<Picture> {
    let face = Face {
        font: FontRef::new(data).ok()?,
        stretch: 1.0,
        case: Case::Font,
        tracking: 0.0,
    };
    let cap = size * 1000.0 / face.size_for(1000.0);
    let line = face.line(text, cap, f32::MAX);
    let (width, height) = (line.width.ceil() as usize + 2, (size * 1.4).ceil() as usize);
    let mask = crate::shape::fill(
        width,
        height,
        line.contours.iter().map(Vec::as_slice),
        (1.0, size * 1.05),
    );
    let pixels = mask
        .iter()
        .flat_map(|a| {
            let c = |v: u8| (f32::from(v) * a + 0.5) as u8;
            [c(rgb[0]), c(rgb[1]), c(rgb[2]), c(255)]
        })
        .collect();
    Some(Picture {
        width,
        height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_style_writes_spanish_names() {
        for style in Style::ALL {
            for name in ["Íñigo Muñoz", "Drakco_L", "José Ángel", "pingüino99", "x"] {
                assert_eq!(split(style, name), Some(("", name, "")), "{style:?}");
            }
        }
    }

    #[test]
    fn what_a_style_cannot_write_stays_plain() {
        for style in Style::ALL {
            assert_eq!(split(style, "🔥 Ana 🔥"), Some(("🔥 ", "Ana", " 🔥")));
            for name in ["日本語", "Дмитрий", "𝓓𝓪𝓶", "", "🔥", "___", "Ana 日本語の"]
            {
                assert_eq!(split(style, name), None, "{style:?} {name}");
            }
        }
    }

    #[test]
    fn long_names_are_cut_to_the_limit() {
        let face = face(Style::Horizon).unwrap();
        let long = "Un nombre larguísimo que no cabe en ningún sitio";
        let line = face.line(long, 12.0, 120.0);
        assert!(line.width <= 120.0 && line.width > 60.0);
        assert!(face.line("Ana", 12.0, 120.0).width < 60.0);
    }

    #[test]
    fn app_fonts_cover_spanish_and_typing_marks() {
        for f in AppFont::ALL {
            let map = FontRef::new(f.data).unwrap();
            for c in "ABCabc áéíóúüñ ÁÉÍÓÚÜÑ ¿?¡! 0123456789 «»“”‘’—–…€·ªº @#/\\{}[]<>".chars()
            {
                assert!(map.charmap().map(c).is_some(), "{} {c}", f.key);
            }
            assert!(sample(f.data, "Añadió", 15.0, [255; 3]).unwrap().width > 20);
        }
    }
}
