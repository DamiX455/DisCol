//! Un tema oscuro y otro claro a partir de una imagen del disco, y el color
//! de las cabeceras de perfil. Funciones puras: límites antes de
//! descodificar, color dominante en OKLab y contraste corregido (texto
//! 4,5:1, marcas 3:1). El tema se calcula una vez, en el hilo del selector.

use std::io::{BufReader, Seek};
use std::path::Path;

use dl_home::glass::contrast;
use image::{ImageReader, Limits};

pub type Rgb = [u8; 3];

/// Como el fondo de ventana (`animated_bg/import.rs`): archivo, lado y
/// memoria del descodificador; además, un tope de píxeles.
pub const MAX_FILE: u64 = 20 << 20;
pub const MAX_SIDE: u32 = 8192;
pub const MAX_PIXELS: u64 = 20_000_000;
const MAX_ALLOC: u64 = 64 << 20;
/// Lado de la miniatura que se analiza.
const SAMPLE: u32 = 96;

/// Superficies fijas de `theme.slint` que el texto también pisa
/// (`surface-3-hover` y `code-bg`, que ningún tema cambia).
const DARK_FIXED: [Rgb; 2] = [[0x1c, 0x1e, 0x23], [0x0c, 0x0d, 0x10]];
const LIGHT_FIXED: [Rgb; 2] = [[0xdc, 0xe4, 0xf0], [0xe8, 0xee, 0xf7]];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// No se puede leer.
    Open,
    /// Más de 20 MB o más de 20 megapíxeles (se mira antes de descodificar).
    TooBig,
    /// No es una imagen o está rota.
    Decode,
}

/// Colores de un tema listos para QuickCSS.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    pub css: String,
    /// Muestra: carril, lista, chat, texto, texto suave, enlace, botón y
    /// tinta del botón.
    pub swatch: [Rgb; 8],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub dark: Palette,
    pub light: Palette,
}

/// El color de una imagen: tono y croma dominantes (OKLab). Sin color, gris.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seed {
    pub hue: f32,
    pub chroma: f32,
}

impl Seed {
    pub fn neutral(self) -> bool {
        self.chroma < 0.03
    }
}

pub fn from_file(path: &Path) -> Result<Pair, Error> {
    let file = std::fs::File::open(path).map_err(|_| Error::Open)?;
    if file.metadata().map_err(|_| Error::Open)?.len() > MAX_FILE {
        return Err(Error::TooBig);
    }
    // Las medidas salen de la cabecera: nada se descodifica todavía.
    let mut source = BufReader::new(file);
    let (w, h) = ImageReader::new(&mut source)
        .with_guessed_format()
        .map_err(|_| Error::Decode)?
        .into_dimensions()
        .map_err(|_| Error::Decode)?;
    if w == 0 || h == 0 {
        return Err(Error::Decode);
    }
    if w > MAX_SIDE || h > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(Error::TooBig);
    }
    source.rewind().map_err(|_| Error::Open)?;
    let mut reader = ImageReader::new(source)
        .with_guessed_format()
        .map_err(|_| Error::Decode)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let mut image = reader.decode().map_err(|_| Error::Decode)?;
    if image.width() > SAMPLE || image.height() > SAMPLE {
        image = image.thumbnail(SAMPLE, SAMPLE);
    }
    Ok(pair(seed(image.to_rgba8().as_raw())))
}

/// Color dominante de unos píxeles RGBA. Los transparentes no cuentan.
pub fn seed(rgba: &[u8]) -> Seed {
    // 36 sectores de tono: peso, suma de (a, b) y suma de croma.
    let mut bins = [[0f32; 4]; 36];
    let (mut seen, mut colored) = (0u32, 0u32);
    for px in rgba.as_chunks::<4>().0 {
        if px[3] < 128 {
            continue;
        }
        seen += 1;
        let [l, a, b] = oklab([px[0], px[1], px[2]]);
        let c = a.hypot(b);
        if c < 0.03 || !(0.15..=0.97).contains(&l) {
            continue;
        }
        colored += 1;
        // Los tonos medios pesan más que las sombras y las luces.
        let w = c * (1.3 - (l - 0.6).abs()).clamp(0.3, 1.0);
        let bin = &mut bins[(b.atan2(a).to_degrees().rem_euclid(360.0) / 10.0) as usize % 36];
        bin[0] += w;
        bin[1] += a * w;
        bin[2] += b * w;
        bin[3] += c * w;
    }
    // Una mota de color en una foto gris no tiñe el tema.
    if seen == 0 || colored * 50 < seen {
        return Seed {
            hue: 0.0,
            chroma: 0.0,
        };
    }
    let score = |i: usize| bins[(i + 35) % 36][0] * 0.5 + bins[i][0] + bins[(i + 1) % 36][0] * 0.5;
    let peak = (0..36)
        .max_by(|&x, &y| score(x).total_cmp(&score(y)))
        .unwrap_or(0);
    let mut sum = [0f32; 4];
    for i in [(peak + 35) % 36, peak, (peak + 1) % 36] {
        for (total, value) in sum.iter_mut().zip(bins[i]) {
            *total += value;
        }
    }
    Seed {
        hue: sum[2].atan2(sum[1]).to_degrees().rem_euclid(360.0),
        chroma: sum[3] / sum[0].max(f32::EPSILON),
    }
}

/// Los dos temas de un color.
pub fn pair(seed: Seed) -> Pair {
    Pair {
        dark: dark(seed),
        light: light(seed),
    }
}

fn dark(seed: Seed) -> Palette {
    let h = seed.hue;
    let (tint, vivid) = strengths(seed, 0.22, 0.030);
    let rail = lch(0.135, tint, h);
    let list = lch(0.195, tint, h);
    let chat = lch(0.17, tint, h);
    let float = lch(0.235, tint * 1.1, h);
    let card = lch(0.21, tint, h);
    let surfaces = [rail, list, chat, float, card, DARK_FIXED[0], DARK_FIXED[1]];
    let text = ensure([0.93, tint.min(0.012), h], &surfaces, 7.0, 0.01);
    let muted = ensure([0.77, tint.min(0.02), h], &surfaces, 4.5, 0.01);
    let faint = ensure([0.70, tint.min(0.02), h], &surfaces, 4.5, 0.01);
    let link = ensure([0.78, vivid, h], &surfaces, 4.5, 0.01);
    let (fill, hover, ink) = fill(seed, vivid, 0.55);
    let danger = ensure([0.70, 0.19, 23.0], &surfaces, 4.5, 0.01);
    let good = ensure([0.71, 0.15, 152.0], &surfaces, 4.5, 0.01);
    let warn = ensure([0.80, 0.14, 80.0], &surfaces, 4.5, 0.01);
    let thumb = ensure([0.50, tint, h], &surfaces, 3.0, 0.01);
    let css = css(&[
        ("--background-primary", chat, None),
        ("--background-secondary", list, None),
        ("--background-tertiary", rail, None),
        ("--background-floating", float, None),
        ("--background-secondary-alt", card, None),
        ("--background-modifier-hover", text, Some(0x0d)),
        ("--background-modifier-selected", link, Some(0x2a)),
        ("--background-modifier-accent", text, Some(0x1a)),
        ("--text-normal", text, None),
        ("--text-muted", muted, None),
        ("--discol-text-faint", faint, None),
        ("--text-link", link, None),
        ("--brand-experiment", fill, None),
        ("--brand-experiment-560", hover, None),
        ("--status-danger", danger, None),
        ("--status-positive", good, None),
        ("--status-warning", warn, None),
        ("--scrollbar-thin-thumb", thumb, None),
        ("--background-mentioned", link, Some(0x26)),
    ]);
    Palette {
        css,
        swatch: [rail, list, chat, text, muted, link, fill, ink],
    }
}

fn light(seed: Seed) -> Palette {
    let h = seed.hue;
    let (tint, vivid) = strengths(seed, 0.10, 0.012);
    let chat = lch(0.992, tint * 0.4, h);
    let list = lch(0.962, tint, h);
    let rail = lch(0.930, tint, h);
    let float = lch(0.948, tint, h);
    let card = lch(0.976, tint * 0.8, h);
    let surfaces = [
        chat,
        list,
        rail,
        float,
        card,
        LIGHT_FIXED[0],
        LIGHT_FIXED[1],
    ];
    let text = ensure([0.27, tint.min(0.03) * 2.0, h], &surfaces, 7.0, -0.01);
    let muted = ensure([0.42, tint * 2.0, h], &surfaces, 4.5, -0.01);
    let faint = ensure([0.46, tint * 2.0, h], &surfaces, 4.5, -0.01);
    let link = ensure([0.47, vivid, h], &surfaces, 4.5, -0.01);
    let (fill, hover, ink) = fill(seed, vivid, 0.50);
    let danger = ensure([0.47, 0.17, 18.0], &surfaces, 4.5, -0.01);
    let good = ensure([0.41, 0.10, 155.0], &surfaces, 4.5, -0.01);
    let warn = ensure([0.45, 0.11, 70.0], &surfaces, 4.5, -0.01);
    // Las rayas que delimitan y el pulgar, a 3:1 como poco.
    let line = ensure([0.58, tint * 3.0, h], &surfaces, 3.0, -0.01);
    let thumb = ensure([0.55, tint * 2.0, h], &surfaces, 3.0, -0.01);
    let shade = lch(0.35, vivid * 0.6, h);
    let css = css(&[
        ("--background-primary", chat, None),
        ("--background-secondary", list, None),
        ("--background-tertiary", rail, None),
        ("--background-floating", float, None),
        ("--background-secondary-alt", card, None),
        ("--background-modifier-hover", shade, Some(0x10)),
        ("--background-modifier-selected", link, Some(0x20)),
        ("--background-modifier-accent", line, None),
        ("--text-normal", text, None),
        ("--text-muted", muted, None),
        ("--discol-text-faint", faint, None),
        ("--text-link", link, None),
        ("--brand-experiment", fill, None),
        ("--brand-experiment-560", hover, None),
        ("--status-danger", danger, None),
        ("--status-positive", good, None),
        ("--status-warning", warn, None),
        ("--scrollbar-thin-thumb", thumb, None),
        ("--background-mentioned", link, Some(0x1a)),
    ]);
    Palette {
        css,
        swatch: [rail, list, chat, text, muted, link, fill, ink],
    }
}

/// Croma de las superficies y del acento. Sin color en la imagen, gris.
fn strengths(seed: Seed, scale: f32, max: f32) -> (f32, f32) {
    if seed.neutral() {
        return (0.0, 0.0);
    }
    (
        (seed.chroma * scale).min(max),
        (seed.chroma * 1.15).clamp(0.08, 0.17),
    )
}

/// Relleno de botón, su estado al pasar el ratón y su tinta (4,6:1, el
/// umbral con el que `themes::finish` elige blanco o negro).
fn fill(seed: Seed, vivid: f32, base: f32) -> (Rgb, Rgb, Rgb) {
    let (white, black) = ([255; 3], [0; 3]);
    // Amarillos y naranjas claros piden tinta negra; grises, también.
    let bright =
        seed.neutral() && base > 0.52 || !seed.neutral() && (60.0..125.0).contains(&seed.hue);
    let (start, ink, step) = if bright {
        (0.80, black, 0.01)
    } else {
        (base, white, -0.01)
    };
    let fill = ensure([start, vivid, seed.hue], &[ink], 4.6, step);
    let [l, a, b] = oklab(fill);
    let hover = ensure([l + step * 6.0, a.hypot(b), seed.hue], &[ink], 4.6, step);
    (fill, hover, ink)
}

/// Color `[l, c, h]` con la claridad movida (`step`) hasta que contraste
/// `ratio` con todos los `against`.
fn ensure([mut l, c, h]: [f32; 3], against: &[Rgb], ratio: f32, step: f32) -> Rgb {
    loop {
        let color = lch(l, c, h);
        // El tope es negro o blanco: más allá no hay nada que probar.
        let end = if step > 0.0 { l >= 1.0 } else { l <= 0.0 };
        if end || against.iter().all(|s| contrast(color, *s) >= ratio) {
            return color;
        }
        l += step;
    }
}

/// El mismo color, aclarado u oscurecido hasta que `ink` se lea (4,5:1):
/// fondo de cabecera sacado de una foto.
pub fn readable(background: Rgb, ink: Rgb) -> Rgb {
    if contrast(background, ink) >= 4.5 {
        return background;
    }
    let [l, a, b] = oklab(background);
    // Tinta clara: se oscurece el fondo; tinta oscura: se aclara.
    let step = if contrast(ink, [0; 3]) > contrast(ink, [255; 3]) {
        -0.01
    } else {
        0.01
    };
    ensure([l, a.hypot(b), b.atan2(a).to_degrees()], &[ink], 4.5, step)
}

/// «Color del perfil según el avatar»: encendido si no se guardó un «0».
pub fn tint_saved(text: Option<&str>) -> bool {
    text.is_none_or(|t| t.trim() != "0")
}

/// El color que representa una imagen (para una cabecera de perfil): el
/// tono dominante a media claridad, o su gris medio.
pub fn dominant(rgba: &[u8]) -> Option<Rgb> {
    let found = seed(rgba);
    let (mut light, mut seen) = (0f32, 0u32);
    for px in rgba.as_chunks::<4>().0.iter().filter(|p| p[3] >= 128) {
        light += oklab([px[0], px[1], px[2]])[0];
        seen += 1;
    }
    if seen == 0 {
        return None;
    }
    let l = (light / seen as f32).clamp(0.30, 0.72);
    let c = if found.neutral() {
        0.0
    } else {
        found.chroma.min(0.16)
    };
    Some(lch(l, c, found.hue))
}

fn css(rows: &[(&str, Rgb, Option<u8>)]) -> String {
    rows.iter()
        .map(|(name, [r, g, b], alpha)| {
            let a = alpha.map(|a| format!("{a:02x}")).unwrap_or_default();
            format!("{name}: #{r:02x}{g:02x}{b:02x}{a};\n")
        })
        .collect()
}

fn linear(v: u8) -> f32 {
    let v = f32::from(v) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn oklab([r, g, b]: Rgb) -> [f32; 3] {
    let (r, g, b) = (linear(r), linear(g), linear(b));
    let l = (0.412_221_47 * r + 0.536_332_54 * g + 0.051_445_99 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_84 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

/// OKLCh a sRGB; fuera de gama, se le baja el croma.
fn lch(l: f32, mut c: f32, h: f32) -> Rgb {
    let l = l.clamp(0.0, 1.0);
    loop {
        let (a, b) = (c * h.to_radians().cos(), c * h.to_radians().sin());
        let x = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
        let y = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
        let z = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
        let rgb = [
            4.076_741_7 * x - 3.307_711_6 * y + 0.230_969_94 * z,
            -1.268_438 * x + 2.609_757_4 * y - 0.341_319_4 * z,
            -0.004_196_086_3 * x - 0.703_418_6 * y + 1.707_614_7 * z,
        ];
        if c < 0.001 || rgb.iter().all(|v| (-0.001..=1.001).contains(v)) {
            return rgb.map(|v| {
                let v = v.clamp(0.0, 1.0);
                let v = if v <= 0.003_130_8 {
                    v * 12.92
                } else {
                    1.055 * v.powf(1.0 / 2.4) - 0.055
                };
                (v * 255.0).round() as u8
            });
        }
        c *= 0.9;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dl_home::glass::luminance;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    const THEMES: &str = include_str!("plugins/themes.rs");
    const LIGHT_CSS: &str = include_str!("plugins/claro.css");
    const SURFACES: [&str; 5] = [
        "--background-primary",
        "--background-secondary",
        "--background-tertiary",
        "--background-floating",
        "--background-secondary-alt",
    ];

    fn parse(css: &str) -> BTreeMap<String, (Rgb, u8)> {
        css.split(';')
            .filter_map(|line| {
                let (name, value) = line.trim().split_once(':')?;
                let hex = value.trim().strip_prefix('#')?;
                let n = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
                let alpha = if hex.len() == 8 { n(6) } else { 255 };
                Some((name.to_string(), ([n(0), n(2), n(4)], alpha)))
            })
            .collect()
    }

    /// Todo legible: texto 4,5:1 sobre cada superficie, marcas 3:1 y el
    /// claro detectado como claro por `theme.slint`.
    fn check(p: &Palette, is_light: bool, what: &str) {
        let colors = parse(&p.css);
        for key in colors.keys() {
            assert!(THEMES.contains(&format!("\"{key}\"")), "{what}: {key}");
        }
        let fixed = if is_light { LIGHT_FIXED } else { DARK_FIXED };
        let surfaces: Vec<Rgb> = SURFACES.iter().map(|k| colors[*k].0).chain(fixed).collect();
        for key in [
            "--text-normal",
            "--text-muted",
            "--discol-text-faint",
            "--text-link",
            "--status-danger",
            "--status-positive",
            "--status-warning",
        ] {
            for s in &surfaces {
                let r = contrast(colors[key].0, *s);
                assert!(r >= 4.5, "{what}: {key} {r:.2} sobre {s:?}");
            }
        }
        for s in &surfaces {
            assert!(
                contrast(colors["--scrollbar-thin-thumb"].0, *s) >= 3.0,
                "{what}"
            );
            if is_light {
                assert!(
                    contrast(colors["--background-modifier-accent"].0, *s) >= 3.0,
                    "{what}"
                );
            }
        }
        let ink = p.swatch[7];
        for key in ["--brand-experiment", "--brand-experiment-560"] {
            let fill = colors[key].0;
            assert!(contrast(ink, fill) >= 4.5, "{what}: {key}");
            // Misma elección de tinta que `themes::finish`.
            assert_eq!(luminance(fill) >= 0.179, ink == [0; 3], "{what}: {key}");
        }
        let (sel, alpha) = colors["--background-modifier-selected"];
        let list = colors["--background-secondary"].0;
        let a = f32::from(alpha) / 255.0;
        let mixed = [0, 1, 2]
            .map(|i| (f32::from(sel[i]) * a + f32::from(list[i]) * (1.0 - a)).round() as u8);
        assert!(contrast(colors["--text-normal"].0, mixed) >= 4.5, "{what}");
        let [r, g, b] = colors["--background-primary"].0;
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let value = f32::from(max) / 255.0;
        let saturation = f32::from(max - min) / f32::from(max.max(1));
        assert_eq!(value > 0.72 && saturation < 0.4, is_light, "{what}");
    }

    fn check_pair(pair: &Pair, what: &str) {
        check(&pair.dark, false, &format!("{what} oscuro"));
        check(&pair.light, true, &format!("{what} claro"));
        let light = parse(&pair.light.css);
        for key in parse(LIGHT_CSS).keys() {
            assert!(light.contains_key(key), "falta {key}");
        }
    }

    fn file(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("discol-tema-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn png(name: &str, w: u32, h: u32, paint: impl Fn(u32, u32) -> [u8; 4]) -> PathBuf {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba(paint(x, y)));
        let mut bytes = Vec::new();
        img.write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
        file(name, &bytes)
    }

    /// Sin tinte: las superficies, el texto y el acento son grises.
    fn is_gray(p: &Palette) -> bool {
        parse(&p.css)
            .iter()
            .filter(|(k, _)| !k.starts_with("--status"))
            .all(|(_, ([r, g, b], _))| r.max(g).max(b) - r.min(g).min(b) <= 3)
    }

    #[test]
    fn gray_dark_and_white_images_stay_gray_and_readable() {
        for (name, v) in [("gris", 128), ("casi-negra", 3), ("casi-blanca", 253)] {
            let path = png(&format!("{name}.png"), 64, 40, |_, _| [v, v, v, 255]);
            let pair = from_file(&path).unwrap();
            check_pair(&pair, name);
            assert!(is_gray(&pair.dark) && is_gray(&pair.light), "{name}");
        }
    }

    #[test]
    fn saturated_images_keep_their_hue() {
        let red = from_file(&png("roja.png", 300, 200, |_, _| [255, 0, 0, 255])).unwrap();
        check_pair(&red, "roja");
        let [r, g, b] = red.dark.swatch[5];
        assert!(r > g && r > b, "enlace {r} {g} {b}");
        let yellow = from_file(&png("amarilla.png", 8, 8, |_, _| [255, 230, 0, 255])).unwrap();
        check_pair(&yellow, "amarilla");
        assert_eq!(yellow.dark.swatch[7], [0; 3], "tinta negra sobre amarillo");
        let mixed = from_file(&png("mezcla.png", 90, 30, |x, _| match x / 30 {
            0 => [0, 255, 0, 255],
            1 => [0, 0, 255, 255],
            _ => [255, 0, 255, 255],
        }))
        .unwrap();
        check_pair(&mixed, "mezcla");
    }

    #[test]
    fn one_pixel_and_transparent_images_work() {
        let one = from_file(&png("uno.png", 1, 1, |_, _| [30, 60, 220, 255])).unwrap();
        check_pair(&one, "un píxel");
        let [r, g, b] = one.dark.swatch[5];
        assert!(b > r && b > g, "enlace {r} {g} {b}");
        let clear = from_file(&png("vacia.png", 20, 20, |_, _| [255, 0, 0, 0])).unwrap();
        assert!(is_gray(&clear.dark));
        check_pair(&clear, "transparente");
    }

    #[test]
    fn corrupt_files_are_refused() {
        let good =
            std::fs::read(png("entera.png", 64, 64, |x, y| [x as u8, y as u8, 9, 255])).unwrap();
        for (name, bytes) in [
            ("rota.png", &good[..good.len() / 2]),
            ("cabecera.png", &good[..20]),
            ("texto.png", &b"no soy una imagen"[..]),
            ("vacio.png", &[][..]),
        ] {
            assert_eq!(from_file(&file(name, bytes)), Err(Error::Decode), "{name}");
        }
        let missing = std::env::temp_dir().join("discol-no-existe.png");
        assert_eq!(from_file(&missing), Err(Error::Open));
    }

    fn crc(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |mut c, &b| {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1));
            }
            c
        })
    }

    /// Cabecera PNG con las medidas pedidas y sin píxeles: si se intentara
    /// descodificar, fallaría como rota; tiene que rechazarse antes.
    fn header_only(w: u32, h: u32) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        for (kind, data) in [(b"IHDR", ihdr.as_slice()), (b"IDAT", &[]), (b"IEND", &[])] {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let sum = crc(&out[start..]);
            out.extend_from_slice(&sum.to_be_bytes());
        }
        out
    }

    #[test]
    fn huge_images_are_refused_before_decoding() {
        for (name, w, h) in [
            ("ancha.png", 20_000, 10),
            ("alta.png", 10, 20_000),
            ("enorme.png", 8_192, 8_192),
        ] {
            let path = file(name, &header_only(w, h));
            assert_eq!(from_file(&path), Err(Error::TooBig), "{name}");
        }
        // Las mismas cabeceras, con medidas permitidas, llegan a descodificar.
        let small = file("corta.png", &header_only(100, 100));
        assert_eq!(from_file(&small), Err(Error::Decode));
        let heavy = file("pesada.png", &[]);
        std::fs::File::options()
            .write(true)
            .open(&heavy)
            .unwrap()
            .set_len(MAX_FILE + 1)
            .unwrap();
        assert_eq!(from_file(&heavy), Err(Error::TooBig));
    }

    #[test]
    fn every_hue_and_lightness_is_readable() {
        for hue in (0..360).step_by(10) {
            for l in [0.2, 0.45, 0.65, 0.9] {
                for chroma in [0.05, 0.12, 0.3] {
                    let what = format!("h{hue} l{l} c{chroma}");
                    let color = lch(l, chroma, hue as f32);
                    let px: Vec<u8> = [color[0], color[1], color[2], 255].repeat(16);
                    let found = seed(&px);
                    check_pair(&pair(found), &what);
                }
                check_pair(
                    &pair(Seed {
                        hue: hue as f32,
                        chroma: 0.35,
                    }),
                    "semilla extrema",
                );
            }
        }
    }

    #[test]
    fn profile_color_is_on_unless_saved_off() {
        assert!(tint_saved(None) && tint_saved(Some("1")) && tint_saved(Some("")));
        assert!(!tint_saved(Some("0\n")));
    }

    #[test]
    fn header_colors_reach_text_contrast() {
        let red = [220, 20, 30, 255].repeat(100);
        let [r, g, b] = dominant(&red).unwrap();
        assert!(r > g && r > b);
        assert_eq!(dominant(&[0, 0, 0, 0]), None);
        for ink in [[255; 3], [0; 3], [0x17, 0x23, 0x35]] {
            for bg in [
                [255; 3],
                [0; 3],
                [120, 130, 90],
                [250, 230, 0],
                [40, 0, 200],
            ] {
                let out = readable(bg, ink);
                assert!(contrast(out, ink) >= 4.5, "{bg:?} {ink:?} {out:?}");
                if contrast(bg, ink) >= 4.5 {
                    assert_eq!(out, bg);
                }
            }
        }
    }
}
