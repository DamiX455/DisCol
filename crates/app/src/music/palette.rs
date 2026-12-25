//! Lo que sale de una carátula: sus tres colores, el fondo desenfocado y las
//! carátulas giradas del carrusel. Solo cuentas, sin nada de la app: se hacen
//! una vez por canción, nunca por fotograma.

pub(super) type Rgb = [u8; 3];
/// OKLab: claridad de 0 a 1 y dos ejes de color. Mezclar aquí no ensucia.
type Lab = [f32; 3];

/// Una imagen prestada, de 3 o 4 bytes por píxel.
#[derive(Clone, Copy)]
pub(super) struct Art<'a> {
    bytes: &'a [u8],
    w: usize,
    h: usize,
    step: usize,
}

impl<'a> Art<'a> {
    pub fn new(bytes: &'a [u8], w: usize, h: usize) -> Option<Self> {
        let count = w.checked_mul(h).filter(|n| *n > 0)?;
        let step = bytes.len() / count;
        let fits = matches!(step, 3 | 4) && bytes.len() == count * step;
        fits.then_some(Self { bytes, w, h, step })
    }

    fn at(&self, x: usize, y: usize) -> Rgb {
        let i = (y.min(self.h - 1) * self.w + x.min(self.w - 1)) * self.step;
        [self.bytes[i], self.bytes[i + 1], self.bytes[i + 2]]
    }
}

// ---------------------------------------------------------------- colores

fn linear(v: u8) -> f32 {
    let v = f32::from(v) / 255.;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn coded(v: f32) -> u8 {
    let v = v.clamp(0., 1.);
    let v = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1. / 2.4) - 0.055
    };
    (v * 255.).round() as u8
}

fn lab(c: Rgb) -> Lab {
    let [r, g, b] = c.map(linear);
    let l = (0.412_22 * r + 0.536_33 * g + 0.051_45 * b).cbrt();
    let m = (0.211_90 * r + 0.680_70 * g + 0.107_40 * b).cbrt();
    let s = (0.088_30 * r + 0.281_72 * g + 0.629_98 * b).cbrt();
    [
        0.210_45 * l + 0.793_62 * m - 0.004_07 * s,
        1.978_00 * l - 2.428_59 * m + 0.450_59 * s,
        0.025_90 * l + 0.782_77 * m - 0.808_68 * s,
    ]
}

/// De vuelta a la pantalla. Un color que no cabe pierde viveza, no tono.
fn rgb([light, mut x, mut y]: Lab) -> Rgb {
    let mut out = [0.; 3];
    for _ in 0..40 {
        let l = (light + 0.396_34 * x + 0.215_80 * y).powi(3);
        let m = (light - 0.105_56 * x - 0.063_85 * y).powi(3);
        let s = (light - 0.089_48 * x - 1.291_49 * y).powi(3);
        out = [
            4.076_74 * l - 3.307_71 * m + 0.230_97 * s,
            -1.268_44 * l + 2.609_76 * m - 0.341_32 * s,
            -0.004_20 * l - 0.703_42 * m + 1.707_61 * s,
        ];
        if out.iter().all(|v| (-0.001..=1.001).contains(v)) {
            break;
        }
        (x, y) = (x * 0.94, y * 0.94);
    }
    out.map(coded)
}

fn chroma(c: Lab) -> f32 {
    c[1].hypot(c[2])
}

/// El mismo tono con la claridad pedida y la viveza multiplicada, con un tope.
fn tone(c: Lab, light: f32, vivid: f32, most: f32) -> Lab {
    let now = chroma(c).max(1e-6);
    let k = (now * vivid).min(most) / now;
    [light, c[1] * k, c[2] * k]
}

fn gap(a: Lab, b: Lab) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

/// Tres colores de la carátula, del vivo al profundo. Una de un solo color da
/// tres tonos suyos; una gris se queda gris: el color no se inventa.
pub(super) fn colors(art: &Art) -> [Rgb; 3] {
    const SIDE: usize = 28;
    const GROUPS: usize = 8;
    let mut dots = Vec::with_capacity(SIDE * SIDE);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let (x, y) = ((2 * x + 1) * art.w, (2 * y + 1) * art.h);
            dots.push(lab(art.at(x / (2 * SIDE), y / (2 * SIDE))));
        }
    }
    // Grupos de colores parecidos: se empieza por los más distintos entre sí.
    let mut heads: Vec<Lab> = vec![dots[dots.len() / 2]];
    while heads.len() < GROUPS {
        let far = |d: &Lab| heads.iter().map(|h| gap(*h, *d)).fold(f32::MAX, f32::min);
        let Some(next) = dots.iter().max_by(|a, b| far(a).total_cmp(&far(b))) else {
            break;
        };
        heads.push(*next);
    }
    let mut share = [0_f32; GROUPS];
    for _ in 0..6 {
        let mut sums = [([0_f32; 3], 0_f32); GROUPS];
        for dot in &dots {
            let near = (0..GROUPS)
                .min_by(|a, b| gap(heads[*a], *dot).total_cmp(&gap(heads[*b], *dot)))
                .unwrap_or(0);
            (0..3).for_each(|i| sums[near].0[i] += dot[i]);
            sums[near].1 += 1.;
        }
        for (i, (sum, n)) in sums.into_iter().enumerate() {
            share[i] = n / dots.len() as f32;
            if n > 0. {
                heads[i] = sum.map(|v| v / n);
            }
        }
    }
    let there = || (0..GROUPS).filter(|i| share[*i] > 0.015);
    // Lo que se parece a otro solo en la claridad es el mismo color.
    let apart = |a: Lab, b: Lab| gap([(a[0] - b[0]) * 0.3, a[1], a[2]], [0., b[1], b[2]]);
    // El vivo y el segundo se eligen juntos: vivos los dos, y distintos.
    let pair = |i: usize, j: usize| {
        let (a, b) = (heads[i], heads[j]);
        (share[i] * share[j]).powf(0.2)
            * (chroma(a) + 0.005)
            * (chroma(b) + 0.005)
            * (0.03 + apart(a, b))
            * (1. - (a[0] - 0.74).abs())
            * (1. - (b[0] - 0.5).abs() * 0.6)
    };
    let (a, b) = there()
        .flat_map(|i| there().map(move |j| (i, j)))
        .max_by(|x, y| pair(x.0, x.1).total_cmp(&pair(y.0, y.1)))
        .map_or(([0.5, 0., 0.], [0.5, 0., 0.]), |(i, j)| {
            (heads[i], heads[j])
        });
    let dark = |i: &usize| {
        let c = heads[*i];
        (1.05 - c[0]).powi(2) * (chroma(c) + 0.03) * share[*i].powf(0.3)
    };
    let deep = there()
        .max_by(|x, y| dark(x).total_cmp(&dark(y)))
        .map_or([0.3, 0., 0.], |i| heads[i]);
    // De cada grupo, lo más vivo: la media de un degradado sale apagada.
    let brisk = |c: Lab, other: Lab| {
        let (mut sum, mut n) = (c.map(|v| v * 1e-6), 1e-6);
        let mine = |dot: &&Lab| gap(**dot, c) < gap(**dot, other).min(0.11);
        for dot in dots.iter().filter(mine) {
            let k = chroma(*dot).powi(4);
            (0..3).for_each(|i| sum[i] += dot[i] * k);
            n += k;
        }
        sum.map(|v| v / n)
    };
    let (a, b) = (brisk(a, b), brisk(b, a));
    // Sin un segundo color, el vivo se gira un poco: sigue siendo de la familia.
    let b = if gap(b, a) < 0.07 && chroma(a) > 0.03 {
        let (sin, cos) = (-0.6_f32).sin_cos();
        [a[0], a[1] * cos - a[2] * sin, a[1] * sin + a[2] * cos]
    } else {
        b
    };
    [
        rgb(tone(a, a[0].clamp(0.72, 0.86), 1.08, 0.2)),
        rgb(tone(b, b[0].clamp(0.42, 0.62), 1.05, 0.2)),
        rgb(tone(deep, deep[0].clamp(0.2, 0.29), 0.9, 0.1)),
    ]
}

/// Luminancia relativa y contraste de WCAG 2.
fn luminance(c: Rgb) -> f32 {
    let [r, g, b] = c.map(linear);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

pub(super) fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

fn over(top: Rgb, alpha: f32, under: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| under[i] + (f32::from(top[i]) - under[i]) * alpha)
}

/// Texto principal y secundario, en oscuro y en claro. Los mismos que
/// `LilyStageLook` en `lily-now-parts.slint`.
pub(super) const INK: [Rgb; 2] = [[0xfb, 0xf8, 0xff], [0x1d, 0x15, 0x38]];
pub(super) const MUTED: [Rgb; 2] = [[0xc6, 0xbd, 0xda], [0x50, 0x46, 0x72]];

/// Los colores con los que se pinta «Sonando».
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Look {
    pub light: bool,
    base: Rgb,
    spots: [(Rgb, f32); 3],
    veil: (Rgb, f32),
    /// La onda, el brillo de la palabra y el filo de los bordes.
    pub accent: Rgb,
    /// La parte ancha y suave de los bordes.
    pub second: Rgb,
}

impl Look {
    /// `vivid` es la viveza que pide el género; 1, la de la carátula.
    pub fn new([a, b, c]: [Rgb; 3], light: bool, vivid: f32) -> Self {
        let [a, b, c] = [a, b, c].map(lab);
        let vivid = vivid.clamp(0.4, 1.4);
        let mut look = if light {
            let wash = |x: Lab, l: f32, most: f32| rgb(tone(x, l, vivid, most));
            Self {
                light,
                base: wash(c, 0.93, 0.028),
                spots: [
                    (wash(a, 0.84, 0.13), 0.8),
                    (wash(b, 0.8, 0.12), 0.7),
                    (wash(c, 0.95, 0.03), 0.9),
                ],
                veil: ([0xff, 0xff, 0xff], 0.26),
                accent: wash(a, 0.56, 0.19),
                second: wash(b, 0.6, 0.17),
            }
        } else {
            let own = |x: Lab, most: f32| rgb(tone(x, x[0], vivid, most));
            let base = own(c, 0.11);
            Self {
                light,
                base,
                spots: [(own(a, 0.2), 0.55), (own(b, 0.2), 0.55), (base, 0.9)],
                veil: ([10, 7, 20], 0.56),
                accent: own(a, 0.2),
                second: own(b, 0.22),
            }
        };
        // Los dos textos se leen en cualquier punto del fondo, pase lo que
        // pase con la carátula: si no, el velo se cierra un poco más.
        while look.worst() < 4.6 && look.veil.1 < 0.96 {
            look.veil.1 += 0.02;
        }
        // Lo que se dibuja con el color vivo se distingue del fondo.
        let mut vivid = lab(look.accent);
        for _ in 0..50 {
            if look.least(rgb(vivid)) >= 3.1 {
                break;
            }
            vivid[0] = (vivid[0] + if light { -0.02 } else { 0.02 }).clamp(0., 1.);
        }
        look.accent = rgb(vivid);
        look
    }

    /// El color del fondo donde cada mancha cubre lo que diga `part`.
    fn at(&self, part: [f32; 3]) -> [f32; 3] {
        let mut out = self.base.map(f32::from);
        for ((color, alpha), part) in self.spots.into_iter().zip(part) {
            out = over(color, alpha * part, out);
        }
        over(self.veil.0, self.veil.1, out)
    }

    /// El menor contraste de un color con cualquier punto del fondo.
    pub fn least(&self, c: Rgb) -> f32 {
        const STEPS: usize = 4;
        let mut worst = f32::MAX;
        for i in 0..(STEPS + 1).pow(3) {
            let part = [i % 5, i / 5 % 5, i / 25].map(|n| n as f32 / STEPS as f32);
            let ground = self.at(part).map(|v| v.round() as u8);
            worst = worst.min(contrast(c, ground));
        }
        worst
    }

    pub fn worst(&self) -> f32 {
        let i = usize::from(self.light);
        self.least(INK[i]).min(self.least(MUTED[i]))
    }

    /// Un color plano, para donde no llega el fondo.
    pub fn flat(&self) -> Rgb {
        self.at([0.12, 0.3, 0.3]).map(|v| v.round() as u8)
    }
}

// ------------------------------------------------------------------ fondo

/// Lo que el fondo sobresale por cada lado, en anchos de ventana: es lo que
/// puede moverse sin enseñar el borde.
pub(super) const SPARE: f32 = 0.07;
/// Lado de la mancha suelta, en anchos de ventana.
pub(super) const SPOT: f32 = 1.12;

/// Cuánto cubre una mancha a `r` de su centro, todo en anchos de ventana: un
/// disco de 75 con el borde muy desenfocado.
fn blot(r: f32) -> f32 {
    let t = ((0.55 - r) / 0.37).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Rompe los escalones de un degradado de 8 bits.
fn grain(x: usize, y: usize) -> f32 {
    const BAYER: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
    (f32::from(BAYER[y % 4 * 4 + x % 4]) + 0.5) / 16. - 0.5
}

fn level(v: f32, x: usize, y: usize) -> u8 {
    (v + grain(x, y)).round().clamp(0., 255.) as u8
}

/// Lo que cubre la mancha profunda, abajo, por encima de las otras dos.
fn deep(u: f32, v: f32, tall: f32) -> f32 {
    blot((u - 0.725).hypot(v - (0.375 + 0.4 * tall)))
}

/// El fondo en pequeño, en RGB: ya desenfocado, porque sus manchas se dibujan
/// así. `tall` es el alto de la ventana entre su ancho; la imagen lleva además
/// `SPARE` por cada lado.
pub(super) fn backdrop(look: &Look, w: usize, h: usize, tall: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 3);
    let (wide, high) = (1. + 2. * SPARE, tall + 2. * SPARE);
    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32 * high - SPARE;
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32 * wide - SPARE;
            // Arriba a la derecha el color vivo; abajo, el profundo.
            let a = blot((u - 0.825).hypot(v - (0.375 - 0.55 * tall)));
            let color = look.at([a, 0., deep(u, v, tall)]);
            out.extend(color.map(|v| level(v, x, y)));
        }
    }
    out
}

/// La segunda mancha, suelta y con transparencia, en RGBA premultiplicado: se
/// mueve al revés que el resto, y el color cambia sin volver a calcular nada.
/// Va con el centro en (0,125; 0,375 + 0,15·`tall`) y por debajo de la profunda.
pub(super) fn spot(look: &Look, side: usize, tall: f32) -> Vec<u8> {
    let (color, alpha) = look.spots[1];
    let color = over(look.veil.0, look.veil.1, color.map(f32::from));
    let mut out = Vec::with_capacity(side * side * 4);
    let at = |i: usize| ((i as f32 + 0.5) / side as f32 - 0.5) * SPOT;
    for y in 0..side {
        for x in 0..side {
            let (dx, dy) = (at(x), at(y));
            let under = look.spots[2].1 * deep(0.125 + dx, 0.375 + 0.15 * tall + dy, tall);
            let a = blot(dx.hypot(dy)) * alpha * (1. - under);
            let a8 = level(a * 255., x, y);
            let a = f32::from(a8) / 255.;
            out.extend(color.map(|v| (v * a).round().min(f32::from(a8)) as u8));
            out.push(a8);
        }
    }
    out
}

// --------------------------------------------------------------- carrusel

/// Una carátula ya girada: su esquina respecto del centro del carrusel, en
/// píxeles, y su dibujo en RGBA premultiplicado.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Turned {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

/// Dónde está y cuánto se ve una carátula a `d` puestos de la de delante.
/// Devuelve su sitio, su fondo y su giro, con el lado de la carátula como 1.
fn seat(d: f32) -> (f32, f32, f32, f32) {
    let (far, side) = (d.abs(), d.signum());
    let near = far.min(1.);
    let x = side * (0.607 * near + 0.173 * (far - near));
    let turn = -side * near * 54_f32.to_radians();
    let seen = (1. - 0.16 * near - 0.24 * (far - near)).max(0.) * (3. - far).clamp(0., 1.);
    (x, -0.4 * far, turn, seen)
}

/// Una carátula cuadrada lista para girar, guardada por columnas: así se lee
/// seguida, que es la mitad de lo que cuesta girarla.
pub(super) struct Cover {
    pub side: usize,
    dots: Vec<Rgb>,
}

impl Cover {
    /// Una copia pequeña, promediando. De una imagen apaisada, el centro.
    pub fn new(art: &Art, side: usize) -> Self {
        let cut = art.w.min(art.h);
        let side = side.clamp(1, cut);
        let (ox, oy) = ((art.w - cut) / 2, (art.h - cut) / 2);
        let span = |i: usize| i * cut / side..((i + 1) * cut).div_ceil(side);
        let mut dots = Vec::with_capacity(side * side);
        for x in 0..side {
            for y in 0..side {
                let (mut sum, mut n) = ([0_u32; 3], 0);
                for sy in span(y) {
                    for sx in span(x) {
                        let c = art.at(ox + sx, oy + sy);
                        (0..3).for_each(|i| sum[i] += u32::from(c[i]));
                        n += 1;
                    }
                }
                dots.push(sum.map(|v| ((v + n / 2) / n) as u8));
            }
        }
        Self { side, dots }
    }

    /// Más pequeña, para cuando pasa a un lado. Guardada por columnas es una
    /// carátula tumbada: con dos copias queda derecha otra vez.
    pub fn shrunk(self, side: usize) -> Self {
        let copy = |c: Self| match Art::new(c.dots.as_flattened(), c.side, c.side) {
            Some(art) => Self::new(&art, side),
            None => c,
        };
        copy(copy(self))
    }

    /// Las columnas de `from` a `to` juntas en una, con 8 bits de fracción.
    fn strip(&self, from: f32, to: f32, out: &mut [[u32; 3]]) {
        let last = self.side as f32;
        let from = from.min(to).clamp(0., last - 0.01);
        let to = from.max(to).clamp(from + 0.01, last);
        out.fill([128; 3]);
        let mut left = 256;
        for x in from as usize..(to.ceil() as usize) {
            let part = (to.min(x as f32 + 1.) - from.max(x as f32)) / (to - from);
            // La última se lleva lo que falte: siempre suman uno.
            let part = if x as f32 + 1. >= to {
                left
            } else {
                (part * 256.) as u32
            };
            left -= part.min(left);
            let column = &self.dots[x * self.side..][..self.side];
            for (out, dot) in out.iter_mut().zip(column) {
                out[0] += u32::from(dot[0]) * part;
                out[1] += u32::from(dot[1]) * part;
                out[2] += u32::from(dot[2]) * part;
            }
        }
    }
}

/// La carátula de una canción que no tiene: su color en degradado y una nota,
/// como `LilyCover`. En RGB.
pub(super) fn blank(tint: Rgb, side: usize) -> Vec<u8> {
    let deep: [f32; 3] = over(tint, 0.35, [42., 27., 102.]);
    // La nota de `LilyIcons`, en un dibujo de 24 de lado que ocupa el 42 %.
    let line = |x: f32, y: f32, [ax, ay, bx, by]: [f32; 4]| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
        (x - ax - dx * t).hypot(y - ay - dy * t)
    };
    let scale = 24. / (0.42 * side as f32);
    let mut out = Vec::with_capacity(side * side * 3);
    for py in 0..side {
        for px in 0..side {
            let at = |p: usize| p as f32 + 0.5 - side as f32 / 2.;
            let (x, y) = (at(px) * scale + 12., at(py) * scale + 12.);
            let far = line(x, y, [9., 17.5, 9., 6.])
                .min(line(x, y, [9., 6., 19.5, 4.]))
                .min(line(x, y, [19.5, 4., 19.5, 15.5]))
                .min(((x - 6.5).hypot(y - 17.5) - 2.5).abs())
                .min(((x - 17.).hypot(y - 15.5) - 2.5).abs());
            let note = ((0.8 - far) / scale + 0.5).clamp(0., 1.) * 0.82;
            // De arriba a la izquierda hacia abajo, casi en vertical.
            let t = (0.5 + (at(px) * 0.57 + at(py) * 0.82) / (1.39 * side as f32)).clamp(0., 1.);
            let ground = over(tint, 1. - t, deep);
            out.extend(over([255; 3], note, ground).map(|v| level(v, px, py)));
        }
    }
    out
}

/// Gira la carátula en perspectiva, columna a columna, con los bordes suaves,
/// las esquinas redondas y un filo de luz. `side` es el lado de la de delante,
/// en píxeles.
pub(super) fn turn(cover: &Cover, side: usize, d: f32) -> Option<Turned> {
    /// Distancia del ojo, en lados de carátula.
    const EYE: f32 = 3.33;
    const ROUND: f32 = 0.08;
    const RIM: f32 = 0.16;
    let (at, deep, angle, seen) = seat(d);
    if side < 8 || seen <= 0.01 {
        return None;
    }
    let (sin, cos) = angle.sin_cos();
    let s = side as f32;
    // De la carátula (−0,5 a 0,5) a la pantalla, y al revés.
    let near = |u: f32| EYE / (EYE - deep + u * sin);
    let place = |u: f32| (at + u * cos) * near(u) * s;
    let back = |x: f32| {
        let x = x / s;
        (EYE * at - x * (EYE - deep)) / (x * sin - EYE * cos)
    };
    let (left, right) = ((place(-0.5) + 0.01).floor(), (place(0.5) - 0.01).ceil());
    let half = (near(-0.5).max(near(0.5)) * s / 2. - 0.01).ceil();
    let (w, h) = ((right - left) as usize, (half * 2.) as usize);
    let mut rgba = vec![0; w * h * 4];
    // Media altura de la carátula en `u`, con las esquinas redondas.
    let reach = |u: f32, inset: f32| {
        let (half, round) = (0.5 - inset, ROUND - inset);
        let past = u.abs() - (half - round);
        if past <= 0. {
            half
        } else if past < round {
            half - round + (round * round - past * past).sqrt()
        } else {
            0.
        }
    };
    let n = cover.side as f32;
    let mut strip = vec![[0; 3]; cover.side];
    for x in 0..w {
        let at = left + x as f32;
        let u = back(at + 0.5);
        let zoom = near(u) * s;
        cover.strip((back(at) + 0.5) * n, (back(at + 1.) + 0.5) * n, &mut strip);
        // Cuatro muestras por columna: el borde sale limpio.
        let tall: [[f32; 2]; 4] = std::array::from_fn(|i| {
            let u = back(at + (i as f32 + 0.5) / 4.);
            let k = near(u) * s;
            [reach(u, 0.) * k, reach(u, 1. / s) * k]
        });
        let whole = tall.iter().fold(f32::MAX, |low, t| low.min(t[1])) - 0.5;
        // Más oscura cuanto más lejos queda ese lado.
        let shade = 1. - 0.7 * (1. - near(u)).clamp(0., 0.6);
        let (light, solid) = ((shade * seen * 256.) as u32, (seen * 255.) as u8);
        for y in 0..h {
            let from = y as f32 + 0.5 - half;
            let v = ((from / zoom + 0.5) * n - 0.5).clamp(0., n - 1.);
            let (row, part) = (v as usize, (v.fract() * 256.) as u32);
            let (one, two) = (&strip[row], &strip[(row + 1).min(cover.side - 1)]);
            let dot = &mut rgba[(y * w + x) * 4..][..4];
            for i in 0..3 {
                let mixed = one[i] * (256 - part) + two[i] * part;
                dot[i] = (((mixed >> 8) * light) >> 16) as u8;
            }
            dot[3] = solid;
            if from.abs() < whole {
                continue;
            }
            // En el borde: cuánto cubre, y cuánto de eso es el filo.
            let cover = |i: usize| -> f32 {
                let part = |t: &[f32; 2]| (t[i] - from.abs() + 0.5).clamp(0., t[i].min(1.));
                tall.iter().map(part).sum::<f32>() / 4.
            };
            let full = cover(0);
            let rim = (full - cover(1)).max(0.) * RIM;
            for v in dot {
                *v = (f32::from(*v) * (full - rim) + 255. * seen * rim).round() as u8;
            }
        }
    }
    Some(Turned {
        x: left as i32,
        y: -half as i32,
        w,
        h,
        rgba,
    })
}

/// Sale rápido y se asienta despacio: `cubic-bezier(.16, 1, .3, 1)`.
pub(super) fn settle(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    let axis = |p: f32, a: f32, b: f32| {
        3. * (1. - p) * (1. - p) * p * a + 3. * (1. - p) * p * p * b + p * p * p
    };
    let (mut low, mut high) = (0., 1.);
    for _ in 0..16 {
        let mid = (low + high) / 2.;
        if axis(mid, 0.16, 0.3) < t {
            low = mid;
        } else {
            high = mid;
        }
    }
    axis((low + high) / 2., 1., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Una carátula de bandas verticales de cada color.
    fn bands(colors: &[Rgb], side: usize) -> Vec<u8> {
        (0..side * side)
            .flat_map(|i| colors[i % side * colors.len() / side])
            .collect()
    }

    fn hue(c: Rgb) -> f32 {
        let c = lab(c);
        c[2].atan2(c[1]).to_degrees()
    }

    #[test]
    fn a_picture_must_match_its_size() {
        assert!(Art::new(&[0; 12], 2, 2).is_some());
        assert!(Art::new(&[0; 16], 2, 2).is_some());
        assert!(Art::new(&[0; 13], 2, 2).is_none());
        assert!(Art::new(&[], 0, 0).is_none());
        assert!(Art::new(&[0; 8], usize::MAX, 2).is_none());
    }

    #[test]
    fn colors_survive_the_round_trip() {
        for c in [[0, 0, 0], [255, 255, 255], [255, 143, 122], [18, 66, 84]] {
            let back = rgb(lab(c));
            assert!(
                (0..3).all(|i| c[i].abs_diff(back[i]) <= 1),
                "{c:?} {back:?}"
            );
        }
        // Uno imposible pierde viveza y conserva el tono.
        let wild = [0.7, 0.4, 0.05];
        assert!((hue(rgb(wild)) - 0.05_f32.atan2(0.4).to_degrees()).abs() < 4.);
    }

    #[test]
    fn three_colors_come_out_from_bright_to_deep() {
        let art = bands(&[[255, 143, 122], [138, 63, 156], [58, 26, 80]], 60);
        let [a, b, c] = colors(&Art::new(&art, 60, 60).unwrap());
        assert!((hue(a) - hue([255, 143, 122])).abs() < 12.);
        assert!((hue(b) - hue([138, 63, 156])).abs() < 25.);
        assert!(luminance(a) > luminance(b) && luminance(b) > luminance(c));
        // El borde negro de una foto no se lleva el color.
        let art = bands(&[[0, 0, 0], [0, 0, 0], [0, 0, 0], [40, 180, 120]], 60);
        let [a, ..] = colors(&Art::new(&art, 60, 60).unwrap());
        assert!((hue(a) - hue([40, 180, 120])).abs() < 12.);
    }

    #[test]
    fn a_gray_cover_stays_gray() {
        let art = bands(&[[20, 20, 20], [120, 120, 120], [235, 235, 235]], 60);
        for c in colors(&Art::new(&art, 60, 60).unwrap()) {
            assert!(chroma(lab(c)) < 0.02, "{c:?}");
        }
    }

    #[test]
    fn text_is_readable_over_any_cover() {
        // Muchas carátulas posibles, siempre las mismas.
        let mut seed = 7_u32;
        let mut byte = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        let mut covers: Vec<[Rgb; 3]> = (0..120)
            .map(|_| std::array::from_fn(|_| [byte(), byte(), byte()]))
            .collect();
        covers.push([[255; 3]; 3]);
        covers.push([[0; 3]; 3]);
        covers.push([[255, 255, 0], [0, 255, 255], [255, 255, 255]]);
        for cover in covers {
            for light in [false, true] {
                for vivid in [0.4, 1., 1.4] {
                    let look = Look::new(cover, light, vivid);
                    assert!(look.worst() >= 4.5, "{cover:?} {light} {}", look.worst());
                    assert!(look.least(look.accent) >= 3., "{cover:?} {light}");
                }
            }
        }
    }

    #[test]
    fn the_backdrop_is_smooth_and_never_leaves_its_limits() {
        let look = Look::new([[255, 143, 122], [138, 63, 156], [58, 26, 80]], false, 1.);
        let (w, h) = (305, 182);
        let field = backdrop(&look, w, h, 0.56);
        assert_eq!(field.len(), w * h * 3);
        // Dos píxeles vecinos casi no se distinguen: al estirarlo no hay cuadros.
        for y in 1..h {
            for x in 1..w {
                let at = |x: usize, y: usize| &field[(y * w + x) * 3..][..3];
                for (a, b) in [(at(x, y), at(x - 1, y)), (at(x, y), at(x, y - 1))] {
                    assert!(
                        (0..3).all(|i| a[i].abs_diff(b[i]) <= 3),
                        "{x} {y} {a:?} {b:?}"
                    );
                }
            }
        }
        let blot = spot(&look, 120, 0.6);
        assert_eq!(blot.len(), 120 * 120 * 4);
        // Premultiplicada, transparente en las esquinas y llena en el centro.
        assert!(
            blot.as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|c| *c <= p[3]))
        );
        assert_eq!(blot[3], 0);
        assert!(blot[(60 * 120 + 60) * 4 + 3] > 130);
    }

    #[test]
    fn covers_turn_like_doors_and_never_overflow() {
        let art = bands(&[[250, 60, 60], [60, 60, 250]], 300);
        let art = Cover::new(&Art::new(&art, 300, 300).unwrap(), 300);
        let front = turn(&art, 300, 0.).unwrap();
        assert_eq!((front.w, front.h, front.x, front.y), (300, 300, -150, -150));
        let alpha = |t: &Turned, x: usize, y: usize| t.rgba[(y * t.w + x) * 4 + 3];
        // Esquinas redondas, centro lleno.
        assert_eq!((alpha(&front, 0, 0), alpha(&front, 150, 150)), (0, 255));
        let (right, left) = (turn(&art, 300, 1.).unwrap(), turn(&art, 300, -1.).unwrap());
        // Simétricas, y con el lado de fuera más alto que el de dentro.
        assert!((right.x + left.x + left.w as i32).abs() <= 1);
        let tall = |t: &Turned, x: usize| (0..t.h).filter(|y| alpha(t, x, *y) > 90).count();
        assert!(tall(&right, right.w - 24) > tall(&right, 24) + 20);
        assert!(tall(&left, 24) > tall(&left, left.w - 24) + 20);
        // La de dos puestos asoma por detrás de la de uno.
        let two = turn(&art, 300, 2.).unwrap();
        assert!(two.x + two.w as i32 > right.x + right.w as i32 + 8);
        assert!(two.h < right.h);
        assert!(turn(&art, 300, 3.).is_none() && turn(&art, 4, 0.).is_none());
        for t in [&front, &right, &left, &two] {
            assert!(
                t.rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[..3].iter().all(|c| *c <= p[3]))
            );
        }
        // A medio camino no hay saltos: el sitio cambia poco a poco.
        let xs: Vec<i32> = (0..=20)
            .filter_map(|i| turn(&art, 300, i as f32 / 10.).map(|t| t.x + t.w as i32))
            .collect();
        assert!(xs.windows(2).all(|p| (p[1] - p[0]).abs() < 26), "{xs:?}");
    }

    #[test]
    fn the_front_cover_is_an_exact_copy() {
        let art: Vec<u8> = (0..40 * 40 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let front = turn(&Cover::new(&Art::new(&art, 40, 40).unwrap(), 40), 40, 0.).unwrap();
        for (x, y) in [(20, 20), (7, 30), (33, 11)] {
            let (a, b) = (
                &art[(y * 40 + x) * 3..][..3],
                &front.rgba[(y * 40 + x) * 4..][..4],
            );
            assert!((0..3).all(|i| a[i].abs_diff(b[i]) <= 1) && b[3] == 255);
        }
    }

    #[test]
    fn a_small_copy_keeps_the_average() {
        let art = bands(&[[200, 0, 0], [0, 0, 100]], 64);
        let small = Cover::new(&Art::new(&art, 64, 64).unwrap(), 2);
        // Por columnas: las dos rojas primero.
        assert_eq!(
            small.dots,
            [[200, 0, 0], [200, 0, 0], [0, 0, 100], [0, 0, 100]]
        );
        // De una apaisada, el centro; y nunca crece.
        let wide: Vec<u8> = (0..4 * 2).flat_map(|i| [(i % 4) as u8 * 50; 3]).collect();
        let small = Cover::new(&Art::new(&wide, 4, 2).unwrap(), 9);
        assert_eq!(
            (small.side, small.dots[0], small.dots[3]),
            (2, [50; 3], [100; 3])
        );
    }

    #[test]
    fn a_cover_that_steps_aside_shrinks_without_turning() {
        // Un color en cada esquina: girada o en espejo se notaría.
        let art: Vec<u8> = (0..60 * 60)
            .flat_map(|i| [(i % 60 * 4) as u8, (i / 60 * 4) as u8, 90])
            .collect();
        let art = Art::new(&art, 60, 60).unwrap();
        let (small, straight) = (Cover::new(&art, 60).shrunk(20), Cover::new(&art, 20));
        assert_eq!((small.side, small.dots.len()), (20, 400));
        for (a, b) in small.dots.iter().zip(&straight.dots) {
            assert!((0..3).all(|i| a[i].abs_diff(b[i]) <= 1), "{a:?} {b:?}");
        }
    }

    #[test]
    fn a_song_without_a_cover_gets_its_color_and_a_note() {
        let blank = blank([200, 90, 60], 120);
        let art = Art::new(&blank, 120, 120).unwrap();
        // El color arriba, más hondo abajo, y la nota blanca en medio.
        assert!((0..3).all(|i| art.at(0, 0)[i].abs_diff([200, 90, 60][i]) < 24));
        assert!(luminance(art.at(119, 119)) < luminance(art.at(0, 0)));
        assert!((40..80).any(|x| art.at(x, 60).iter().all(|c| *c > 200)));
        assert!((0..120).all(|x| art.at(x, 10)[2] < 160));
    }

    #[test]
    fn it_leaves_fast_and_settles_slowly() {
        assert_eq!((settle(0.), settle(1.)), (settle(-1.), settle(2.)));
        assert!(settle(0.).abs() < 1e-3 && (settle(1.) - 1.).abs() < 1e-3);
        assert!((0.8..0.9).contains(&settle(0.3)));
        let steps: Vec<f32> = (0..=20).map(|i| settle(i as f32 / 20.)).collect();
        assert!(steps.windows(2).all(|p| p[1] >= p[0]));
    }
}
