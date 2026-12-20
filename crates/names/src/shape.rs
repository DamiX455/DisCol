//! De letras a una máscara con distancias: relleno de contornos, adornos,
//! bordes rotos y campo de distancias.

pub use crate::glyphs::Point;
use crate::glyphs::{self, Line};
use crate::noise::{hash, mix, step, value};
use crate::{Picture, Style, paint};

/// Un nombre listo para pintarse en cualquier instante.
pub struct Prepared {
    pub(crate) style: Style,
    pub(crate) width: usize,
    pub(crate) height: usize,
    /// Distancia al borde en píxeles: positiva dentro de la letra.
    pub(crate) dist: Vec<f32>,
    /// Alto de las mayúsculas en píxeles: la unidad de todos los efectos.
    pub(crate) cap: f32,
    /// Caja de las letras, sin el margen de los efectos.
    pub(crate) left: f32,
    pub(crate) right: f32,
    pub(crate) top: f32,
    /// Margen de arriba y de abajo, en altos de mayúscula.
    pub(crate) room: f32,
    /// Centros de las letras redondas (los cortes de Void).
    pub(crate) round: Vec<f32>,
    pub(crate) seed: i32,
}

impl Prepared {
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Margen de los efectos a cada lado de las letras, en píxeles.
    pub fn margin(&self) -> (f32, f32) {
        (self.left, self.top)
    }

    /// Lo que ocupa en memoria.
    pub fn bytes(&self) -> usize {
        size_of::<Self>() + (self.dist.capacity() + self.round.capacity()) * size_of::<f32>()
    }

    /// El nombre en el segundo `time` de su animación; en 0, la imagen quieta.
    pub fn paint(&self, time: f32) -> Picture {
        paint::paint(self, time)
    }
}

/// Desde aquí una mayúscula es «grande» y hay sitio para encogerla.
const BIG: f32 = 18.0;

/// Margen a los lados y arriba y abajo, en altos de mayúscula.
fn margins(style: Style, cap: f32) -> (f32, f32) {
    match style {
        Style::Eclipse => (0.6, 0.55),
        Style::Void => (0.55, 0.3),
        // El anillo asoma por encima y por debajo si hay sitio.
        Style::Horizon => (0.6, mix(0.55, 0.85, step(13.0, 30.0, cap))),
        // Las puntas del pincel salen mucho más en grande.
        Style::Ashes => (0.45, mix(0.5, 0.75, step(13.0, 30.0, cap))),
        Style::Storm => (0.5, 0.45),
        Style::Blade => (0.55, 0.5),
        Style::Static => (0.5, 0.3),
        Style::Phantom => (0.4, 0.55),
    }
}

/// `text` con mayúsculas de `cap` píxeles físicos y las letras como mucho en
/// `max` píxeles de ancho. `None` si el estilo no puede escribirlo.
pub fn prepare(style: Style, text: &str, cap: f32, max: f32) -> Option<Prepared> {
    let cap = cap.clamp(6.0, 160.0);
    let face = glyphs::face(style)?;
    let max = max.clamp(cap, 4000.0);
    // En grande, un nombre largo se encoge antes de cortarse.
    let cap = if cap > BIG {
        (cap * max / face.width(text, cap)).clamp(BIG, cap)
    } else {
        cap
    };
    let mut line = face.line(text, cap, max);
    if line.letters.is_empty() {
        return None;
    }
    let (mx, my) = margins(style, cap);
    adorn(style, &mut line, cap);
    // Tildes y colas pueden salir más que el margen: se les hace sitio.
    let over = line
        .contours
        .iter()
        .flatten()
        .fold(0.0f32, |m, p| m.max(p.1).max(-p.1 - cap));
    let top = (my * cap).max(over + 0.14 * cap).ceil();
    let left = (mx * cap).ceil();
    let width = (left * 2.0 + line.width).ceil() as usize;
    let height = (top * 2.0 + cap).ceil() as usize;
    let seed = text
        .bytes()
        .fold(7i32, |h, b| h.wrapping_mul(31).wrapping_add(i32::from(b)));
    let mut mask = fill(
        width,
        height,
        line.contours.iter().map(Vec::as_slice),
        (left, top + cap),
    );
    let sheet = Sheet {
        width,
        height,
        cap,
        base: top + cap,
        seed,
    };
    match style {
        Style::Ashes => sheet.brush(&mut mask),
        Style::Static => sheet.tear(&mut mask),
        _ => {}
    }
    let mut dist = distances(&mask, width, height);
    // Letras más gruesas donde la fuente se queda corta.
    let bold = match style {
        Style::Void => 0.035,
        Style::Blade => 0.016,
        Style::Eclipse => 0.008,
        Style::Ashes => mix(-0.012, 0.014, step(13.0, 30.0, cap)),
        _ => 0.0,
    } * cap;
    if bold != 0.0 {
        dist.iter_mut().for_each(|d| *d += bold);
    }
    let round = line
        .letters
        .iter()
        .filter(|l| "ODQCG0689".contains(l.ch) && cap >= 18.0)
        .map(|l| left + (l.left + l.right) / 2.0)
        .collect();
    Some(Prepared {
        style,
        width,
        height,
        dist,
        cap,
        left,
        right: left + line.width,
        top,
        room: my,
        round,
        seed,
    })
}

// ---------------------------------------------------------------- adornos

/// Letras con trazo en cada esquina: ahí se pueden soldar puntas.
const TOP_LEFT: &str = "BDEFHIKLMNÑPRTUVWXYZ57";
const TOP_RIGHT: &str = "BDEFHIJKMNÑPRTUVWXYZ57";
const LOW_LEFT: &str = "ABDEFHIKLMNÑPRXZ12";
const LOW_RIGHT: &str = "ABDEGHIKLMNÑQRXZ12";

fn upper(c: char) -> char {
    c.to_uppercase().next().unwrap_or(c)
}

/// Puntas y cuchillas de Eclipse y Blade, en las mismas unidades que las
/// letras (línea base en y = 0, mayúsculas hasta −cap).
fn adorn(style: Style, line: &mut Line, cap: f32) {
    let (Some(first), Some(last)) = (line.letters.first(), line.letters.last()) else {
        return;
    };
    let (l, r) = (first.left, last.right);
    // ¿Tiene trazo en esa esquina? Una punta suelta en el aire estorba.
    let (a, z) = (upper(first.ch), upper(last.ch));
    let high = |sx: f32| {
        if sx > 0.0 {
            TOP_LEFT.contains(a)
        } else {
            TOP_RIGHT.contains(z)
        }
    };
    let low = |sx: f32| {
        if sx > 0.0 {
            LOW_LEFT.contains(a)
        } else {
            LOW_RIGHT.contains(z)
        }
    };
    let mut shapes: Vec<Vec<Point>> = Vec::new();
    // Puntos en altos de mayúscula desde una esquina; `sx`, `sy` la reflejan.
    let mut corner = |points: &[Point], x: f32, y: f32, sx: f32, sy: f32| {
        shapes.push(
            points
                .iter()
                .map(|(px, py)| (x + px * sx * cap, y + py * sy * cap))
                .collect(),
        );
    };
    match style {
        Style::Eclipse => {
            // Cuernos curvos en las cuatro esquinas.
            let horn = curve(&[
                ((0.30, 0.02), (-0.06, -0.02), (-0.24, -0.50)),
                ((-0.24, -0.50), (-0.18, 0.12), (0.04, 0.24)),
            ]);
            let spear = [
                (0.10, 0.0),
                (-0.06, -0.035),
                (-0.14, -0.09),
                (-0.19, -0.035),
                (-0.55, 0.0),
                (-0.19, 0.035),
                (-0.14, 0.09),
                (-0.06, 0.035),
            ];
            for (x, sx) in [(l, 1.0), (r, -1.0)] {
                if high(sx) {
                    corner(&horn, x, -cap, sx, 1.0);
                }
                if low(sx) {
                    corner(&horn, x, 0.0, sx, -1.0);
                }
                corner(&spear, x, -cap * 0.5, sx, 1.0);
            }
            // Aguja central y medias lunas, si el nombre da para ellas.
            let mid = (l + r) / 2.0;
            if r - l > cap * 2.2 {
                let needle = [
                    (0.0, -0.52),
                    (0.028, -0.24),
                    (0.075, -0.16),
                    (0.0, 0.0),
                    (-0.075, -0.16),
                    (-0.028, -0.24),
                ];
                let moon = curve(&[
                    ((0.28, -0.06), (0.62, -0.34), (1.15, -0.27)),
                    ((1.15, -0.27), (0.72, -0.24), (0.52, -0.06)),
                    ((0.52, -0.06), (0.46, -0.13), (0.28, -0.06)),
                ]);
                for (y, sy) in [(-cap, 1.0), (0.0, -1.0)] {
                    corner(&needle, mid, y, 1.0, sy);
                    if r - l > cap * 3.4 {
                        corner(&moon, mid, y, 1.0, sy);
                        corner(&moon, mid, y, -1.0, sy);
                    }
                }
            }
        }
        Style::Blade => {
            let long = [(0.34, 0.03), (0.16, 0.0), (-0.34, -0.36), (0.0, 0.22)];
            let side = [(0.05, -0.1), (-0.13, 0.0), (0.05, 0.1)];
            for (x, sx) in [(l, 1.0), (r, -1.0)] {
                if high(sx) {
                    corner(&long, x, -cap, sx, 1.0);
                }
                if low(sx) {
                    corner(&long, x, 0.0, sx, -1.0);
                }
                corner(&side, x, -cap * 0.5, sx, 1.0);
            }
            // Púas hacia arriba o hacia abajo en las letras de en medio.
            let barb = [
                (0.02, 0.34),
                (-0.1, -0.03),
                (0.05, -0.26),
                (0.24, 0.04),
                (0.2, 0.3),
            ];
            let inner = line.letters.len().saturating_sub(1);
            for (i, p) in line.letters.iter().enumerate().take(inner).skip(1) {
                match i % 3 {
                    0 if TOP_RIGHT.contains(p.ch) => corner(&barb, p.right, -cap, -1.0, 1.0),
                    1 if LOW_LEFT.contains(p.ch) => corner(&barb, p.left, 0.0, 1.0, -1.0),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    // Mismo sentido de giro que las letras: al solaparse, suman.
    let turn = line
        .contours
        .iter()
        .map(|c| area(c))
        .fold(0.0f32, |a, b| if b.abs() > a.abs() { b } else { a });
    for mut s in shapes {
        if area(&s) * turn < 0.0 {
            s.reverse();
        }
        line.contours.push(s);
    }
}

fn area(c: &[Point]) -> f32 {
    let next = c.iter().cycle().skip(1);
    c.iter().zip(next).map(|(a, b)| a.0 * b.1 - b.0 * a.1).sum()
}

fn curve(parts: &[(Point, Point, Point)]) -> Vec<Point> {
    let mut out = Vec::with_capacity(parts.len() * 10);
    for (a, b, c) in parts {
        for i in 0..10 {
            let t = i as f32 / 10.0;
            let s = 1.0 - t;
            out.push((
                s * s * a.0 + 2.0 * s * t * b.0 + t * t * c.0,
                s * s * a.1 + 2.0 * s * t * b.1 + t * t * c.1,
            ));
        }
    }
    out
}

// ---------------------------------------------------------------- relleno

/// Cobertura 0–1 de unos contornos cerrados, movidos a `origin`. Suma el área
/// con signo de cada tramo en su fila y la acumula de izquierda a derecha.
pub fn fill<'a>(
    width: usize,
    height: usize,
    contours: impl Iterator<Item = &'a [Point]>,
    origin: Point,
) -> Vec<f32> {
    let mut acc = vec![0.0f32; width * height + 2];
    for c in contours {
        let next = c.iter().cycle().skip(1);
        for (a, b) in c.iter().zip(next) {
            let a = (a.0 + origin.0, a.1 + origin.1);
            let b = (b.0 + origin.0, b.1 + origin.1);
            edge(&mut acc, width, height, a, b);
        }
    }
    for row in acc.chunks_exact_mut(width).take(height) {
        let mut sum = 0.0;
        for v in row {
            sum += *v;
            *v = sum.abs().min(1.0);
        }
    }
    acc.truncate(width * height);
    acc
}

fn edge(acc: &mut [f32], width: usize, height: usize, a: Point, b: Point) {
    if a.1 == b.1 {
        return;
    }
    let (dir, a, b) = if a.1 < b.1 { (1.0, a, b) } else { (-1.0, b, a) };
    let slope = (b.0 - a.0) / (b.1 - a.1);
    let end = width as f32;
    let (first, last) = (a.1.max(0.0), b.1.min(height as f32));
    let mut y = first;
    while y < last {
        let row = y as usize;
        let stop = ((row + 1) as f32).min(last);
        let dy = (stop - y) * dir;
        let xa = (a.0 + (y - a.1) * slope).clamp(0.0, end);
        let xb = (a.0 + (stop - a.1) * slope).clamp(0.0, end);
        let (x0, x1) = if xa < xb { (xa, xb) } else { (xb, xa) };
        let start = row * width;
        let mut put = |x: usize, v: f32| {
            if x < width {
                acc[start + x] += v;
            }
        };
        let (c0, c1) = (x0.floor(), x1.ceil());
        if c1 <= c0 + 1.0 {
            let part = dy * ((x0 + x1) / 2.0 - c0);
            put(c0 as usize, dy - part);
            put(c0 as usize + 1, part);
        } else {
            let s = 1.0 / (x1 - x0);
            let x0f = x0 - c0;
            let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
            let x1f = x1 - c1 + 1.0;
            let am = 0.5 * s * x1f * x1f;
            let (i0, i1) = (c0 as usize, c1 as usize);
            put(i0, dy * a0);
            if i1 == i0 + 2 {
                put(i0 + 1, dy * (1.0 - a0 - am));
            } else {
                let a1 = s * (1.5 - x0f);
                put(i0 + 1, dy * (a1 - a0));
                for x in i0 + 2..i1 - 1 {
                    put(x, dy * s);
                }
                let a2 = a1 + (i1 - i0 - 3) as f32 * s;
                put(i1 - 1, dy * (1.0 - a2 - am));
            }
            put(i1, dy * am);
        }
        y = stop;
    }
}

// ------------------------------------------------------------ bordes rotos

struct Sheet {
    width: usize,
    height: usize,
    cap: f32,
    base: f32,
    seed: i32,
}

impl Sheet {
    /// Pincel seco (Ashes): los trazos se deshilachan en diagonal y a los
    /// lados, y el canto queda mordido.
    fn brush(&self, mask: &mut [f32]) {
        let src = mask.to_vec();
        let at = |x: f32, y: f32| sample(&src, self.width, self.height, x, y);
        let c = self.cap;
        let amount = step(8.0, 30.0, c);
        for (i, m) in mask.iter_mut().enumerate() {
            let (x, y) = ((i % self.width) as f32, (i / self.width) as f32);
            let mut v = *m;
            // Pelos del pincel: finos a través del trazo. Arriba y abajo de
            // la letra se alargan en puntas; dentro casi no, para leerla.
            let row = (y - self.base) / c + 1.0;
            let low = mix(0.05, 1.0, step(0.86, 1.0, row));
            let high = mix(0.05, 1.0, step(0.14, 0.0, row));
            for (k, (dx, dy, far, fine)) in [
                (-0.24f32, 0.97f32, 1.2 * low, 24.0),
                (0.24, -0.97, 0.85 * high, 24.0),
                (0.99, -0.16, 0.2, 30.0),
                (-0.99, 0.16, 0.12, 30.0),
            ]
            .into_iter()
            .enumerate()
            {
                let across = (x * dy - y * dx) / c;
                let along = (x * dx + y * dy) / c;
                let hair = value(across * fine, along * 0.5, self.seed + k as i32 * 7);
                let reach = (hair - 0.42).max(0.0).powf(1.4) * far * amount;
                if reach * c < 0.3 {
                    continue;
                }
                for s in 1..=8 {
                    let d = reach * s as f32 / 8.0 * c;
                    v = v.max(at(x - dx * d, y - dy * d) * step(0.0, 0.02 * c, d));
                }
            }
            let bite = value(x / c * 13.0, y / c * 13.0, self.seed + 90);
            *m = (v - step(0.82, 0.94, bite) * 0.3 * amount * (1.0 - self.depth(&src, x, y)))
                .clamp(0.0, 1.0);
        }
    }

    /// Cuánto de dentro está un punto, a ojo: media de cuatro vecinos.
    fn depth(&self, src: &[f32], x: f32, y: f32) -> f32 {
        let r = self.cap * 0.05;
        [(r, 0.0), (-r, 0.0), (0.0, r), (0.0, -r)]
            .iter()
            .map(|(dx, dy)| sample(src, self.width, self.height, x + dx, y + dy))
            .sum::<f32>()
            / 4.0
    }

    /// Letra rota (Static): una onda parte el centro y los remates de arriba
    /// y abajo quedan dentados.
    fn tear(&self, mask: &mut [f32]) {
        let src = mask.to_vec();
        let c = self.cap;
        let amount = step(8.0, 26.0, c);
        for (i, m) in mask.iter_mut().enumerate() {
            let (x, y) = ((i % self.width) as f32, (i / self.width) as f32);
            let v = (self.base - y) / c;
            let wave = (-((v - 0.5) / 0.055).powi(2)).exp();
            let jag = value(0.0, y / c * 26.0, self.seed) - 0.5;
            let shift = (wave * (mix(0.05, 0.1, amount) + jag * 0.09) + jag * 0.03)
                * c
                * mix(0.3, 1.0, amount);
            let mut a = sample(&src, self.width, self.height, x + shift, y);
            let teeth = value(x / c * 17.0, 0.0, self.seed + 4) * mix(0.03, 0.1, amount)
                + hash((x / c * 60.0) as i32, 1, self.seed) * 0.03;
            let from_end = v.min(1.0 - v);
            if from_end > -0.05 {
                a *= mix(
                    1.0,
                    step(teeth - 0.03, teeth + 0.02, from_end),
                    amount * 0.85,
                );
            }
            *m = a;
        }
    }
}

/// Lee con interpolación; fuera de la hoja no hay nada.
pub fn sample(src: &[f32], width: usize, height: usize, x: f32, y: f32) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (tx, ty) = (x - fx, y - fy);
    let at = |x: f32, y: f32| {
        if x < 0.0 || y < 0.0 || x >= width as f32 || y >= height as f32 {
            0.0
        } else {
            src[y as usize * width + x as usize]
        }
    };
    let top = mix(at(fx, fy), at(fx + 1.0, fy), tx);
    let low = mix(at(fx, fy + 1.0), at(fx + 1.0, fy + 1.0), tx);
    mix(top, low, ty)
}

// -------------------------------------------------------------- distancias

const FAR: f32 = 1e12;

/// Distancia exacta al borde (Felzenszwalb y Huttenlocher), afinada con la
/// cobertura de los píxeles del canto.
fn distances(mask: &[f32], width: usize, height: usize) -> Vec<f32> {
    let mut outer: Vec<f32> = mask
        .iter()
        .map(|&a| match a {
            a if a >= 0.999 => 0.0,
            a if a <= 0.001 => FAR,
            a => (0.5 - a).max(0.0).powi(2),
        })
        .collect();
    let mut inner: Vec<f32> = mask
        .iter()
        .map(|&a| match a {
            a if a >= 0.999 => FAR,
            a if a <= 0.001 => 0.0,
            a => (a - 0.5).max(0.0).powi(2),
        })
        .collect();
    transform(&mut outer, width, height);
    transform(&mut inner, width, height);
    for (i, o) in inner.iter_mut().zip(&outer) {
        *i = i.min(1e6).sqrt() - o.min(1e6).sqrt();
    }
    inner
}

fn transform(grid: &mut [f32], width: usize, height: usize) {
    let n = width.max(height);
    let (mut f, mut v, mut z) = (vec![0.0f32; n], vec![0usize; n], vec![0.0f32; n + 1]);
    for x in 0..width {
        for y in 0..height {
            f[y] = grid[y * width + x];
        }
        pass(&f[..height], &mut v, &mut z, |y, d| {
            grid[y * width + x] = d;
        });
    }
    for row in grid.chunks_exact_mut(width) {
        f[..width].copy_from_slice(row);
        pass(&f[..width], &mut v, &mut z, |x, d| row[x] = d);
    }
}

fn pass(f: &[f32], v: &mut [usize], z: &mut [f32], mut put: impl FnMut(usize, f32)) {
    let mut k = 0;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    // f64: con `FAR` los cuadrados se comerían la diferencia.
    let cross = |q: usize, p: usize| {
        let (q2, p2) = ((q * q) as f64, (p * p) as f64);
        ((f64::from(f[q]) + q2 - f64::from(f[p]) - p2) / (2.0 * (q as f64 - p as f64))) as f32
    };
    for q in 1..f.len() {
        let mut s = cross(q, v[k]);
        while k > 0 && s <= z[k] {
            k -= 1;
            s = cross(q, v[k]);
        }
        if s <= z[k] {
            v[k] = q;
        } else {
            k += 1;
            v[k] = q;
            z[k] = s;
        }
        z[k + 1] = f32::INFINITY;
    }
    k = 0;
    for q in 0..f.len() {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let d = q as f32 - v[k] as f32;
        put(q, d * d + f[v[k]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_covers_a_square_and_distances_grow_inwards() {
        let square = [(2.0, 2.0), (10.0, 2.0), (10.0, 10.0), (2.0, 10.0)];
        let mask = fill(12, 12, [&square[..]].into_iter(), (0.0, 0.0));
        assert!((mask.iter().sum::<f32>() - 64.0).abs() < 0.01);
        let half = [(2.5, 2.0), (10.0, 2.0), (10.0, 10.0), (2.5, 10.0)];
        let edge = fill(12, 12, [&half[..]].into_iter(), (0.0, 0.0));
        assert!((edge[5 * 12 + 2] - 0.5).abs() < 0.01);
        let d = distances(&mask, 12, 12);
        assert!(d[6 * 12 + 6] > d[6 * 12 + 3] && d[6 * 12 + 3] > 0.0);
        assert!(d[0] < -1.0);
    }

    #[test]
    fn pictures_are_valid_premultiplied_and_repeatable() {
        for style in Style::ALL {
            for cap in [11.5, 38.0] {
                let p = prepare(style, "Íñigo", cap, 1000.0).unwrap();
                let still = p.paint(0.0);
                assert_eq!(still.pixels.len(), still.width * still.height * 4);
                for px in still.pixels.as_chunks::<4>().0 {
                    assert!(px[..3].iter().all(|c| *c <= px[3]), "{style:?}");
                }
                assert_eq!(still, p.paint(0.0), "quieto es siempre igual");
                assert_ne!(still, p.paint(1.3), "{style:?} se mueve");
                // El canto de la imagen, vacío: ningún efecto queda cortado.
                let w = still.width;
                let row = &still.pixels[..w * 4];
                assert!(
                    row.as_chunks::<4>().0.iter().all(|p| p[3] < 40),
                    "{style:?}"
                );
            }
        }
    }

    #[test]
    fn big_long_names_shrink_instead_of_being_cut() {
        let width = |p: &Prepared| p.right - p.left;
        let full = prepare(Style::Horizon, "Ana la de Rust", 26.0, 4000.0).unwrap();
        let fit = prepare(Style::Horizon, "Ana la de Rust", 26.0, 260.0).unwrap();
        assert!(width(&full) > 260.0 && fit.cap < full.cap);
        let ratio = width(&full) / full.cap - width(&fit) / fit.cap;
        assert!(width(&fit) <= 261.0 && ratio.abs() < 0.2, "entero: {ratio}");
    }

    /// A tamaño de chat las letras destacan sobre el negro del fondo.
    #[test]
    fn chat_size_is_readable_on_black() {
        for style in Style::ALL {
            let p = prepare(style, "Drakcol", 11.5, 1000.0).unwrap();
            let pic = p.paint(0.0);
            let inside = p.dist.iter().zip(pic.pixels.as_chunks::<4>().0);
            let lum: Vec<f32> = inside
                .filter(|(d, _)| **d > 0.6)
                .map(|(_, c)| {
                    0.3 * f32::from(c[0]) + 0.59 * f32::from(c[1]) + 0.11 * f32::from(c[2])
                })
                .collect();
            let mean = lum.iter().sum::<f32>() / lum.len() as f32;
            assert!(mean > 55.0, "{style:?}: {mean}");
        }
    }
}
