//! El material de cristal. Lo que hay detrás de la interfaz se copia una vez,
//! pequeño y desenfocado (`Sheet`, unos 54 KB como mucho), y cada panel se
//! pinta con esa copia: la dobla en los bordes, la tiñe y le pone el brillo de
//! una única luz. El resultado es opaco y va a media o a un tercio de
//! resolución: no hay desenfoque en cada fotograma ni capas que componer.
//!
//! El texto que va encima siempre se lee: la luminancia del panel no pasa del
//! límite que deja 4,5:1 al texto secundario del tema.

/// Lado mayor de la copia del fondo.
const SHEET: usize = 160;

type Rgb = [u8; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    Subtle,
    #[default]
    Normal,
    Deep,
}

impl Level {
    pub fn from_index(i: i32) -> Level {
        match i {
            0 => Level::Subtle,
            2 => Level::Deep,
            _ => Level::Normal,
        }
    }

    pub fn index(self) -> i32 {
        self as i32
    }

    /// Pasadas de desenfoque de la copia.
    fn blur(self) -> usize {
        match self {
            Level::Subtle => 5,
            Level::Normal => 3,
            Level::Deep => 2,
        }
    }

    /// Cuánto tapa el tinte del tema.
    fn tint(self) -> f32 {
        match self {
            Level::Subtle => 0.80,
            Level::Normal => 0.64,
            Level::Deep => 0.46,
        }
    }

    /// Ancho del borde que dobla la luz y cuánto la desplaza, en píxeles.
    fn lens(self) -> (f32, f32) {
        match self {
            Level::Subtle => (10., 14.),
            Level::Normal => (18., 34.),
            Level::Deep => (26., 60.),
        }
    }

    fn shine(self) -> f32 {
        match self {
            Level::Subtle => 0.55,
            Level::Normal => 1.0,
            Level::Deep => 1.35,
        }
    }
}

/// Lo que hay detrás, pequeño y desenfocado.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    w: usize,
    h: usize,
    px: Vec<Rgb>,
}

impl Sheet {
    /// De una imagen RGB de 8 bits. `None` si está vacía o le faltan datos.
    pub fn new(w: usize, h: usize, rgb: &[u8], level: Level) -> Option<Sheet> {
        if w == 0 || h == 0 || rgb.len() < w * h * 3 {
            return None;
        }
        let step = (w.max(h) as f32 / SHEET as f32).max(1.);
        let (sw, sh) = (
            ((w as f32 / step) as usize).max(1),
            ((h as f32 / step) as usize).max(1),
        );
        let px = (0..sw * sh)
            .map(|i| {
                let (x, y) = (i % sw * w / sw, i / sw * h / sh);
                let at = (y * w + x) * 3;
                vivid([rgb[at], rgb[at + 1], rgb[at + 2]])
            })
            .collect();
        let mut sheet = Sheet { w: sw, h: sh, px };
        for _ in 0..level.blur() {
            sheet.soften(3);
        }
        Some(sheet)
    }

    /// Sin foto de fondo, el cristal refleja una habitación a oscuras con luz
    /// del color de acento: arriba a la izquierda y, más tenue, abajo.
    pub fn ambient(base: Rgb, accent: Rgb, light: bool) -> Sheet {
        let (w, h) = (96usize, 54usize);
        let cool = turn(accent);
        let k = if light { 0.34 } else { 0.42 };
        let lights = [
            (0.10f32, 0.02f32, 0.55f32, accent, k),
            (0.02, 0.98, 0.42, cool, k * 0.62),
            (0.95, 0.20, 0.50, cool, k * 0.55),
            (0.80, 1.02, 0.45, accent, k * 0.45),
        ];
        let px = (0..w * h)
            .map(|i| {
                let (u, v) = (
                    (i % w) as f32 / (w - 1) as f32,
                    (i / w) as f32 / (h - 1) as f32,
                );
                let mut c = base.map(f32::from);
                for (x, y, r, color, a) in lights {
                    let d = ((u - x).powi(2) + ((v - y) * 0.7).powi(2)).sqrt() / r;
                    let a = a * smooth(1. - d);
                    for (c, l) in c.iter_mut().zip(color) {
                        *c += (f32::from(l) - *c) * a;
                    }
                }
                c.map(|v| v as u8)
            })
            .collect();
        Sheet { w, h, px }
    }

    pub fn bytes(&self) -> usize {
        self.px.capacity() * 3
    }

    /// Se ven iguales: ningún punto cambia más de unos pocos niveles.
    fn near(&self, other: &Sheet) -> bool {
        (self.w, self.h) == (other.w, other.h)
            && self
                .px
                .iter()
                .zip(&other.px)
                .all(|(a, b)| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 6))
    }

    /// Media de los tres colores: para elegir un tinte o comparar dos copias.
    pub fn mean(&self) -> Rgb {
        let mut sum = [0u32; 3];
        for p in &self.px {
            for (s, v) in sum.iter_mut().zip(p) {
                *s += u32::from(*v);
            }
        }
        sum.map(|s| (s / self.px.len() as u32) as u8)
    }

    /// Un desenfoque de caja, primero en filas y luego en columnas.
    fn soften(&mut self, r: usize) {
        let (w, h) = (self.w, self.h);
        let mut line = vec![[0u8; 3]; w.max(h)];
        for y in 0..h {
            average(&mut self.px, &mut line, y * w, 1, w, r);
        }
        for x in 0..w {
            average(&mut self.px, &mut line, x, w, h, r);
        }
    }

    /// Color entre píxeles, con `u` y `v` de 0 a 1.
    fn at(&self, u: f32, v: f32) -> [f32; 3] {
        let x = (u.clamp(0., 1.) * self.w as f32 - 0.5).clamp(0., (self.w - 1) as f32);
        let y = (v.clamp(0., 1.) * self.h as f32 - 0.5).clamp(0., (self.h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let [a, b, c, d] = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| {
            let p = self.px[y * self.w + x];
            p.map(f32::from)
        });
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * fx;
            let low = c[i] + (d[i] - c[i]) * fx;
            top + (low - top) * fy
        })
    }
}

/// Media móvil de `n` píxeles que empiezan en `at` y van de `step` en `step`.
fn average(px: &mut [Rgb], line: &mut [Rgb], at: usize, step: usize, n: usize, r: usize) {
    let get = |px: &[Rgb], i: isize| px[at + i.clamp(0, n as isize - 1) as usize * step];
    let mut sum = [0i32; 3];
    let r = r as isize;
    for i in -r..=r {
        for (s, v) in sum.iter_mut().zip(get(px, i)) {
            *s += i32::from(v);
        }
    }
    let side = 2 * r as i32 + 1;
    for (i, out) in line.iter_mut().take(n).enumerate() {
        *out = sum.map(|s| ((s + side / 2) / side) as u8);
        let i = i as isize;
        for ((s, new), old) in sum.iter_mut().zip(get(px, i + r + 1)).zip(get(px, i - r)) {
            *s += i32::from(new) - i32::from(old);
        }
    }
    for (i, v) in line.iter().take(n).enumerate() {
        px[at + i * step] = *v;
    }
}

/// Un poco más de color: el tinte del tema lo va a apagar.
fn vivid(c: Rgb) -> Rgb {
    let grey = c.iter().map(|&v| f32::from(v)).sum::<f32>() / 3.;
    c.map(|v| (grey + (f32::from(v) - grey) * 1.4).clamp(0., 255.) as u8)
}

/// El color vecino del acento: un tercio de vuelta hacia el azul o el malva.
fn turn([r, g, b]: Rgb) -> Rgb {
    let mix = |a: u8, b: u8| ((u16::from(a) * 5 + u16::from(b) * 3) / 8) as u8;
    [mix(g, r), mix(b, g), mix(r.max(b), b)]
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Luminancia relativa (WCAG 2.2).
pub fn luminance(c: Rgb) -> f32 {
    let l = c.map(|v| {
        let v = f32::from(v) / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    l[0] * 0.2126 + l[1] * 0.7152 + l[2] * 0.0722
}

pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Lo que hay detrás de la ventana y cómo lo pinta el cristal. Guarda las
/// copias desenfocadas y las rehace solo cuando cambia algo de lo que salen.
#[derive(Debug, Default)]
pub struct Painter {
    /// Fondo de pantalla ya oscurecido: ancho, alto y RGB.
    wall: Option<(usize, usize, Vec<u8>)>,
    base: Rgb,
    accent: Rgb,
    light: bool,
    level: Level,
    text: Rgb,
    lamp: f32,
    /// La del tema y, en claro y sin foto, la de los paneles oscuros.
    day: Option<Sheet>,
    night: Option<Sheet>,
}

/// Lo que elige el tema.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tone {
    pub base: Rgb,
    pub accent: Rgb,
    pub text: Rgb,
    pub light: bool,
    pub level: Level,
}

/// El negro de la pantalla de bloqueo y el texto que lleva.
const NIGHT: (Rgb, Rgb) = ([5, 6, 10], [205, 208, 216]);

impl Painter {
    /// Cambió el tema. `true` si hay que volver a pintar los paneles.
    pub fn set_tone(&mut self, tone: Tone) -> bool {
        let Tone {
            base,
            accent,
            text,
            light,
            level,
        } = tone;
        if (self.base, self.accent, self.text, self.light, self.level)
            == (base, accent, text, light, level)
        {
            return false;
        }
        (self.base, self.accent, self.text) = (base, accent, text);
        (self.light, self.level) = (light, level);
        self.forget();
        true
    }

    /// Dónde está la luz. Los cambios pequeños no se notan ni se pintan.
    pub fn set_lamp(&mut self, lamp: f32) -> bool {
        let moved = (self.lamp - lamp).abs() > 0.02;
        if moved {
            self.lamp = lamp;
        }
        moved
    }

    /// Otro fondo, o `None` si se quitó. Un fotograma casi igual al anterior
    /// no obliga a pintar.
    pub fn set_wall(&mut self, wall: Option<(usize, usize, Vec<u8>)>) -> bool {
        let next = wall
            .as_ref()
            .and_then(|(w, h, px)| Sheet::new(*w, *h, px, self.level));
        if next.is_none() && self.wall.is_none() {
            return false;
        }
        if let (Some(a), Some(b)) = (&self.day, &next)
            && self.wall.is_some()
            && a.near(b)
        {
            return false;
        }
        self.wall = next.is_some().then_some(wall).flatten();
        self.day = next;
        self.night = None;
        true
    }

    /// Suelta las copias: se rehacen al pintar.
    pub fn forget(&mut self) {
        self.day = None;
        self.night = None;
    }

    /// Sin cristal a la vista no se guarda ni el fondo.
    pub fn clear(&mut self) {
        self.wall = None;
        self.forget();
    }

    pub fn bytes(&self) -> usize {
        let sheet = |s: &Option<Sheet>| s.as_ref().map_or(0, Sheet::bytes);
        sheet(&self.day) + sheet(&self.night) + self.wall.as_ref().map_or(0, |w| w.2.capacity())
    }

    pub fn paint(&mut self, spot: &Spot) -> Pane {
        // Un panel oscuro sobre el tema claro: el de la pantalla de bloqueo.
        let night = self.light && luminance(spot.tint) < 0.18;
        let look = Look {
            level: self.level,
            light: self.light && !night,
            lamp: self.lamp,
            text: if night { NIGHT.1 } else { self.text },
        };
        if self.day.is_none()
            && let Some((w, h, px)) = &self.wall
        {
            self.day = Sheet::new(*w, *h, px, self.level);
        }
        if night && self.wall.is_none() {
            let sheet = self
                .night
                .get_or_insert_with(|| Sheet::ambient(NIGHT.0, self.accent, false));
            return pane(sheet, &look, spot);
        }
        let (base, accent, light) = (self.base, self.accent, self.light);
        let sheet = self
            .day
            .get_or_insert_with(|| Sheet::ambient(base, accent, light));
        pane(sheet, &look, spot)
    }
}

/// Lo común a todos los paneles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub level: Level,
    pub light: bool,
    /// Dónde está la luz, de izquierda (0) a derecha (1), encima de la ventana.
    pub lamp: f32,
    /// El texto más flojo que irá encima.
    pub text: Rgb,
}

/// Un panel: su sitio en la ventana, en píxeles lógicos.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub window: (f32, f32),
    pub radius: f32,
    pub tint: Rgb,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pane {
    pub w: u32,
    pub h: u32,
    /// Filas de RGB seguidas.
    pub rgb: Vec<u8>,
}

/// Píxeles lógicos por píxel del panel: los grandes van a un tercio.
fn cell(w: f32, h: f32) -> f32 {
    if w * h > 90_000. { 3. } else { 2. }
}

/// Repartir el redondeo evita los escalones de un degradado muy oscuro.
const DITHER: [f32; 16] = [
    0., 8., 2., 10., 12., 4., 14., 6., 3., 11., 1., 9., 15., 7., 13., 5.,
];

pub fn pane(sheet: &Sheet, look: &Look, spot: &Spot) -> Pane {
    let (w, h) = (spot.w.max(0.), spot.h.max(0.));
    if w < 1. || h < 1. {
        return Pane::default();
    }
    let cell = cell(w, h);
    let (pw, ph) = (
        ((w / cell).ceil() as usize).min(1400),
        ((h / cell).ceil() as usize).min(1400),
    );
    let (sx, sy) = (w / pw as f32, h / ph as f32);
    let window = (spot.window.0.max(1.), spot.window.1.max(1.));
    let half = (w / 2., h / 2.);
    let radius = spot.radius.clamp(0., half.0.min(half.1));
    let (band, bend) = look.level.lens();
    let band = band.min(half.0.min(half.1));
    let cover = look.level.tint();
    let tint = spot.tint.map(f32::from);
    let shine = look.level.shine() * if look.light { 46. } else { 62. };
    let lamp = (look.lamp * window.0, -0.25 * window.1);
    let limit = limit(look);
    let mut rgb = Vec::with_capacity(pw * ph * 3);
    for j in 0..ph {
        let py = (j as f32 + 0.5) * sy - half.1;
        for i in 0..pw {
            let px = (i as f32 + 0.5) * sx - half.0;
            let (depth, normal) = edge(px, py, half, radius);
            let t = (1. - depth / band).clamp(0., 1.);
            // El borde dobla la luz hacia dentro, más cuanto más afuera.
            let push = bend * t * t;
            let at = (
                spot.x + half.0 + px - normal.0 * push,
                spot.y + half.1 + py - normal.1 * push,
            );
            let mut c = sheet.at(at.0 / window.0, at.1 / window.1);
            // En el borde el tinte pesa menos y se ve más el fondo.
            let a = cover * (1. - 0.35 * t);
            for (c, t) in c.iter_mut().zip(tint) {
                *c += (t - *c) * a;
            }
            // Un velo de luz en la parte de arriba.
            let sheen = (1. - (j as f32 + 0.5) * sy / h.min(260.)).max(0.);
            for c in &mut c {
                *c += sheen * sheen * if look.light { 8. } else { 7. };
            }
            hold(&mut c, limit, look.light);
            if t > 0. {
                let to = (
                    lamp.0 - (spot.x + half.0 + px),
                    lamp.1 - (spot.y + half.1 + py),
                );
                let len = (to.0 * to.0 + to.1 * to.1).sqrt().max(1.);
                let facing = (normal.0 * to.0 + normal.1 * to.1) / len;
                // El canto que mira a la luz brilla; el contrario, un tercio.
                let glow = facing.max(0.).powi(2) + 0.34 * (-facing).max(0.).powi(2);
                let glow = shine * t.powi(3) * glow;
                for c in &mut c {
                    *c += glow;
                }
            }
            let d = (DITHER[(j % 4) * 4 + i % 4] + 0.5) / 16.;
            rgb.extend(c.map(|v| (v + d).clamp(0., 255.) as u8));
        }
    }
    Pane {
        w: pw as u32,
        h: ph as u32,
        rgb,
    }
}

/// Distancia al canto y hacia dónde queda el de fuera. Las esquinas siguen
/// una curva continua (exponente 2,6 y no 2, que es un arco de círculo).
fn edge(px: f32, py: f32, half: (f32, f32), radius: f32) -> (f32, (f32, f32)) {
    let q = (px.abs() - half.0 + radius, py.abs() - half.1 + radius);
    let sign = (px.signum(), py.signum());
    if q.0 > 0. && q.1 > 0. && radius > 0. {
        const N: f32 = 2.6;
        let (a, b) = (q.0.powf(N), q.1.powf(N));
        let d = (a + b).powf(1. / N);
        let len = (q.0 * q.0 + q.1 * q.1).sqrt().max(0.001);
        return (
            (radius - d).max(0.),
            (sign.0 * q.0 / len, sign.1 * q.1 / len),
        );
    }
    let d = (half.0 - px.abs(), half.1 - py.abs());
    if d.0 < d.1 {
        (d.0.max(0.), (sign.0, 0.))
    } else {
        (d.1.max(0.), (0., sign.1))
    }
}

/// La luminancia a la que el texto flojo se queda en 4,6:1.
fn limit(look: &Look) -> f32 {
    let text = luminance(look.text) + 0.05;
    if look.light {
        (text * 4.6 - 0.05).clamp(0.2, 0.98)
    } else {
        (text / 4.6 - 0.05).clamp(0.004, 0.25)
    }
}

/// Baja (o sube, en claro) el color hasta el límite sin cambiarle el tono.
fn hold(c: &mut [f32; 3], limit: f32, light: bool) {
    let at = |c: &[f32; 3]| luminance(c.map(|v| v.clamp(0., 255.) as u8));
    let l = at(c);
    if light && l < limit {
        // Hacia el blanco: la mezcla necesaria crece casi lineal en luz.
        let mut k = ((limit - l) / (1. - l).max(0.01)).clamp(0., 1.).sqrt();
        for _ in 0..3 {
            let next = c.map(|v| v + (255. - v) * k);
            if at(&next) >= limit {
                *c = next;
                return;
            }
            k = (k * 1.25 + 0.02).min(1.);
        }
        *c = [255.; 3];
    } else if !light && l > limit {
        let k = (limit / l).powf(1. / 2.1);
        *c = c.map(|v| v * k);
        if at(c) > limit {
            *c = c.map(|v| v * 0.94);
        }
    }
}

/// Dónde está la luz según la hora: sale por la izquierda a las seis, se pone
/// por la derecha a las dieciocho y de noche hace lo mismo la luna.
pub fn lamp(hour: u32, minute: u32) -> f32 {
    let t = (hour % 24) as f32 + minute.min(59) as f32 / 60.;
    let part = (t + 18.) % 12. / 12.;
    0.08 + 0.84 * part
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARK: Look = Look {
        level: Level::Normal,
        light: false,
        lamp: 0.2,
        text: [0x9a, 0xa1, 0xab],
    };
    const LIGHT: Look = Look {
        level: Level::Normal,
        light: true,
        lamp: 0.2,
        text: [0x4a, 0x58, 0x6e],
    };

    fn spot(w: f32, h: f32) -> Spot {
        Spot {
            x: 10.,
            y: 10.,
            w,
            h,
            window: (1280., 780.),
            radius: 22.,
            tint: [18, 19, 22],
        }
    }

    fn flat(c: Rgb) -> Sheet {
        let rgb: Vec<u8> = std::iter::repeat_n(c, 180 * 100).flatten().collect();
        Sheet::new(180, 100, &rgb, Level::Normal).unwrap()
    }

    fn inside(p: &Pane, fx: f32, fy: f32) -> Rgb {
        let at = ((p.h as f32 * fy) as usize * p.w as usize + (p.w as f32 * fx) as usize) * 3;
        [p.rgb[at], p.rgb[at + 1], p.rgb[at + 2]]
    }

    #[test]
    fn copies_are_small_and_blur_keeps_flat_colours() {
        let s = flat([40, 90, 200]);
        assert!(s.bytes() <= 60_000, "{}", s.bytes());
        assert!(s.px.iter().all(|p| *p == s.px[0]));
        assert!(Sheet::new(0, 4, &[], Level::Normal).is_none());
        assert!(Sheet::new(4, 4, &[0; 10], Level::Normal).is_none());
        assert!(Sheet::ambient([0, 0, 0], [91, 140, 255], false).bytes() < 16_000);
    }

    #[test]
    fn blur_spreads_an_edge() {
        let mut rgb = vec![0u8; 100 * 60 * 3];
        for y in 0..60 {
            for x in 50..100 {
                rgb[(y * 100 + x) * 3..][..3].fill(255);
            }
        }
        let s = Sheet::new(100, 60, &rgb, Level::Subtle).unwrap();
        let row = &s.px[30 * s.w..][..s.w];
        assert!(row[10][0] < 8 && row[90][0] > 247);
        assert!((90..=165).contains(&row[50][0]), "{:?}", row[50]);
        assert!(row.windows(2).all(|p| p[0][0] <= p[1][0]));
    }

    #[test]
    fn text_is_readable_over_any_backdrop() {
        for level in [Level::Subtle, Level::Normal, Level::Deep] {
            for c in [
                [255, 255, 255],
                [255, 220, 0],
                [0, 255, 90],
                [0, 0, 0],
                [250, 60, 200],
            ] {
                for (look, tint) in [(DARK, [18, 19, 22]), (LIGHT, [250, 251, 253])] {
                    let look = Look { level, ..look };
                    let p = pane(
                        &flat(c),
                        &look,
                        &Spot {
                            tint,
                            ..spot(330., 700.)
                        },
                    );
                    for (x, y) in [(0.5, 0.5), (0.3, 0.2), (0.7, 0.9)] {
                        let got = contrast(inside(&p, x, y), look.text);
                        assert!(got >= 4.5, "{level:?} {c:?} {x} {y}: {got}");
                    }
                }
            }
        }
    }

    #[test]
    fn edges_catch_the_light_and_bend_what_is_behind() {
        let p = pane(&flat([30, 30, 40]), &DARK, &spot(300., 200.));
        let (top, middle) = (inside(&p, 0.3, 0.0), inside(&p, 0.3, 0.5));
        assert!(top[0] > middle[0] + 15, "{top:?} {middle:?}");
        // La luz está arriba: el canto de abajo brilla menos.
        let low = inside(&p, 0.3, 0.999);
        assert!(low[0] > middle[0] && low[0] < top[0], "{low:?}");
        // Más cristal, más brillo.
        let deep = Look {
            level: Level::Deep,
            ..DARK
        };
        let deep = pane(&flat([30, 30, 40]), &deep, &spot(300., 200.));
        assert!(inside(&deep, 0.3, 0.0)[0] > top[0]);
    }

    #[test]
    fn panes_are_cheap() {
        let big = pane(&flat([9, 9, 9]), &DARK, &spot(330., 1040.));
        assert!(big.rgb.len() < 130_000, "{}", big.rgb.len());
        assert_eq!(big.rgb.len(), (big.w * big.h * 3) as usize);
        let small = pane(&flat([9, 9, 9]), &DARK, &spot(220., 40.));
        assert_eq!((small.w, small.h), (110, 20));
        assert_eq!(
            pane(&flat([9, 9, 9]), &DARK, &spot(0., 40.)),
            Pane::default()
        );
    }

    #[test]
    fn corners_are_smooth_and_round() {
        // Un punto sobre la diagonal de la esquina está más cerca del canto
        // que uno igual de hondo en el lado recto.
        let half = (100., 60.);
        let (corner, _) = edge(-95., -55., half, 22.);
        let (side, normal) = edge(0., -55., half, 22.);
        assert!(corner < side);
        assert_eq!(normal, (0., -1.));
        let (_, n) = edge(-98., -58., half, 22.);
        assert!(n.0 < 0. && n.1 < 0.);
    }

    #[test]
    fn the_lamp_crosses_the_window_twice_a_day() {
        assert!((lamp(6, 0) - 0.08).abs() < 0.001);
        assert!((lamp(12, 0) - 0.5).abs() < 0.001);
        assert!(lamp(17, 59) > 0.9);
        assert!((lamp(18, 0) - 0.08).abs() < 0.001);
        assert!((lamp(0, 0) - 0.5).abs() < 0.001);
        assert!((0..24).all(|h| (0.0..=1.0).contains(&lamp(h, 30))));
    }

    #[test]
    fn ambient_light_keeps_the_theme() {
        let dark = Sheet::ambient([0, 0, 0], [91, 140, 255], false);
        assert!(luminance(dark.mean()) < 0.06);
        assert!(dark.px[0][2] > dark.px[50 * 96 + 48][2]);
        let light = Sheet::ambient([255, 255, 255], [91, 140, 255], true);
        assert!(luminance(light.mean()) > 0.6);
    }

    fn tone(light: bool) -> Tone {
        Tone {
            base: if light { [255; 3] } else { [0; 3] },
            accent: [80, 130, 255],
            text: if light { [52, 68, 90] } else { [160, 162, 170] },
            light,
            level: Level::Normal,
        }
    }

    #[test]
    fn painter_only_repaints_when_something_changes() {
        let mut p = Painter::default();
        assert!(p.set_tone(tone(false)));
        assert!(!p.set_tone(tone(false)));
        assert!(p.set_lamp(0.5));
        assert!(!p.set_lamp(0.51));
        assert!(!p.set_wall(None));
        let wall = |v: u8| Some((8, 8, vec![v; 8 * 8 * 3]));
        assert!(p.set_wall(wall(40)));
        assert!(!p.set_wall(wall(43)), "casi igual");
        assert!(p.set_wall(wall(90)));
        assert!(p.set_wall(None));
        assert!(!p.set_wall(None));
        p.clear();
        assert_eq!(p.bytes(), 0);
    }

    #[test]
    fn dark_panes_stay_dark_in_the_light_theme() {
        let mut p = Painter::default();
        p.set_tone(tone(true));
        let spot = Spot {
            x: 100.,
            y: 100.,
            w: 300.,
            h: 64.,
            window: (1000., 700.),
            radius: 20.,
            tint: [27, 30, 39],
        };
        let worst = |px: &[u8], text: Rgb| {
            px.as_chunks::<3>()
                .0
                .iter()
                .map(|c| contrast(*c, text))
                .fold(f32::MAX, f32::min)
        };
        let dark = p.paint(&spot);
        // El centro, sin el brillo del canto.
        let row = (dark.h / 2 * dark.w * 3) as usize;
        let mid = &dark.rgb[row + dark.w as usize..row + dark.w as usize * 2];
        assert!(worst(&mid[..mid.len() / 3 * 3], [255; 3]) > 7.);
        let light = p.paint(&Spot {
            tint: [242, 245, 250],
            ..spot
        });
        assert!(
            worst(
                &light.rgb[row + light.w as usize..row + light.w as usize + 30],
                [52, 68, 90]
            ) >= 4.4
        );
    }
}
