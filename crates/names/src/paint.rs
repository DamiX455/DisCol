//! Los materiales de los ocho estilos, píxel a píxel y en la CPU.

use crate::noise::{fbm, hash, mix, step, value, wisps};
use crate::shape::{self, Prepared};
use crate::sparks::{self, LEAN, lanes};
use crate::{Picture, Style};

type Rgb = [f32; 3];

/// Color acumulado, con el alfa ya multiplicado.
#[derive(Clone, Copy, Default)]
struct Ink {
    c: Rgb,
    a: f32,
}

impl Ink {
    /// Pinta encima un color opaco con cobertura `a`.
    fn over(&mut self, c: Rgb, a: f32) {
        let a = a.clamp(0.0, 1.0);
        for (d, s) in self.c.iter_mut().zip(c) {
            *d = *d * (1.0 - a) + s * a;
        }
        self.a += (1.0 - self.a) * a;
    }

    /// Suma luz: brilla sobre lo que haya debajo sin oscurecerlo.
    fn light(&mut self, c: Rgb, k: f32) {
        if k <= 0.0 {
            return;
        }
        let mut top = 0.0f32;
        for (d, s) in self.c.iter_mut().zip(c) {
            *d += s * k;
            top = top.max(*d);
        }
        self.a = self.a.max(top.min(1.0));
    }
}

fn scale(c: Rgb, k: f32) -> Rgb {
    c.map(|v| v * k)
}

fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [mix(a[0], b[0], t), mix(a[1], b[1], t), mix(a[2], b[2], t)]
}

/// De la brasa al blanco: 0 negro, 0,5 naranja, 1 casi blanco.
fn fire(v: f32) -> Rgb {
    [
        step(0.0, 0.42, v),
        step(0.28, 1.15, v) * 0.95,
        step(0.7, 1.4, v) * 0.9,
    ]
}

/// Lo que cada estilo sabe de un píxel.
struct Spot {
    /// Posición en píxeles y en altos de mayúscula desde la primera letra.
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    /// Distancia al borde, en píxeles (dentro, positiva).
    d: f32,
    /// Cuánto tapa la letra.
    ink: f32,
    /// Distancia fuera de la letra, en altos de mayúscula.
    out: f32,
}

/// 0 a tamaño de chat, 1 en grande: los detalles finos solo en grande.
pub fn detail(p: &Prepared) -> f32 {
    step(13.0, 40.0, p.cap)
}

pub fn paint(p: &Prepared, t: f32) -> Picture {
    let mut pixels = vec![0u8; p.width * p.height * 4];
    let glow = sparks::layer(p, t);
    let big = detail(p);
    for (i, out) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = ((i % p.width) as f32, (i / p.width) as f32);
        let d = p.dist[i];
        let spot = Spot {
            x,
            y,
            u: (x - p.left) / p.cap,
            v: (y - p.top) / p.cap,
            d,
            ink: (d + 0.5).clamp(0.0, 1.0),
            out: (-d).max(0.0) / p.cap,
        };
        let light = glow.get(i).copied().unwrap_or_default();
        let mut ink = match p.style {
            Style::Eclipse => eclipse(p, &spot, t, big, light),
            Style::Void => void(p, &spot, t, big),
            Style::Horizon => horizon(p, &spot, t, big, light),
            Style::Ashes => ashes(p, &spot, t, big, light),
            Style::Storm => storm(p, &spot, t, big, light),
            Style::Blade => blade(p, &spot, t, big, light),
            Style::Static => broken(p, &spot, t, big),
            Style::Phantom => phantom(p, &spot, t, big, light),
        };
        // Los efectos se apagan antes del canto de la imagen: nunca un corte.
        let room = x
            .min(y)
            .min((p.width - 1) as f32 - x)
            .min((p.height - 1) as f32 - y);
        let fade = step(0.0, p.cap * 0.16, room + 0.5).max(spot.ink);
        ink.c = scale(ink.c, fade);
        ink.a = (ink.a * fade).min(1.0);
        let a = (ink.a * 255.0 + 0.5) as u8;
        let byte = |v: f32| ((v * 255.0 + 0.5) as u8).min(a);
        *out = [byte(ink.c[0]), byte(ink.c[1]), byte(ink.c[2]), a];
    }
    Picture {
        width: p.width,
        height: p.height,
        pixels,
    }
}

impl Prepared {
    fn at(&self, x: f32, y: f32) -> f32 {
        // Fuera de la hoja, lejos de cualquier letra.
        if x < 0.0 || y < 0.0 || x > (self.width - 1) as f32 || y > (self.height - 1) as f32 {
            return -self.cap;
        }
        shape::sample(&self.dist, self.width, self.height, x, y)
    }

    /// Hacia dónde está el centro del trazo.
    fn slope(&self, x: f32, y: f32) -> (f32, f32) {
        let r = (self.cap * 0.02).max(0.7);
        let gx = self.at(x + r, y) - self.at(x - r, y);
        let gy = self.at(x, y + r) - self.at(x, y - r);
        let n = (gx * gx + gy * gy).sqrt().max(1e-3);
        (gx / n, gy / n)
    }
}

/// Luz de arriba a la izquierda sobre un bisel de `w` píxeles: negativa en
/// sombra, positiva en luz y 0 en la cara plana.
fn bevel(p: &Prepared, s: &Spot, w: f32) -> f32 {
    if s.d > w * 1.15 {
        return 0.0;
    }
    let (gx, gy) = p.slope(s.x, s.y);
    (gx * 0.45 + gy * 0.89) * step(w * 1.15, w * 0.75, s.d)
}

// ---------------------------------------------------------------- estilos

fn eclipse(p: &Prepared, s: &Spot, t: f32, big: f32, spark: (f32, f32)) -> Ink {
    let mut ink = Ink::default();
    let red = [1.0, 0.1, 0.12];
    // Resplandor pegado al filo y humo rojo y gris.
    let glow = (-s.out / 0.06).exp() * 0.7 * (1.0 - s.ink);
    ink.light([0.75, 0.02, 0.04], glow);
    let near = (-s.out / 0.4).exp();
    let drift = wisps(
        s.u * 1.3 - t * 0.12,
        s.v * 2.1 + s.u * 0.7,
        t * 0.22,
        p.seed,
    );
    let hue = value(s.u * 0.8 + 3.0, s.v * 0.9, p.seed + 5);
    let smoke = blend([0.95, 0.1, 0.12], [0.3, 0.32, 0.36], step(0.45, 0.75, hue));
    let k = drift * near * 1.1 * (1.0 - s.ink) * mix(0.45, 1.0, big);
    ink.light(smoke, k);
    if s.ink > 0.0 {
        // Metal cincelado: la arista va por el centro del trazo.
        let shade = bevel(p, s, p.cap * 0.2);
        let grain = fbm(s.u * 9.0, s.v * 16.0, p.seed + 2) - 0.5;
        // Un reflejo recorre el metal despacio.
        let sweep = (s.u - s.v * 0.5 - t * 1.1).rem_euclid(7.0);
        let sweep = (-((sweep - 0.6) / 0.22).powi(2)).exp() * step(0.0, 0.4, t);
        let low = s.v.clamp(0.0, 1.0);
        let base = mix(0.36, 0.24, low) + mix(0.3, 0.0, big);
        let shade = shade * mix(0.3, if shade > 0.0 { 0.6 } else { 0.26 }, big);
        let mut v = base + shade + grain * 0.2 * big + sweep * 0.35;
        v -= step(0.03, 0.0, (s.v - 0.5).abs()) * 0.1 * big;
        // La luz roja del filo sube por la parte baja del metal.
        let heat = step(0.07 * p.cap, 0.0, s.d) * mix(0.35, 0.75, low);
        let metal = blend([v; 3], [0.85, 0.08, 0.1], heat * mix(0.55, 0.8, big));
        ink.over(metal.map(|c| c.clamp(0.02, 1.0)), s.ink);
    }
    // Filo encendido.
    let rim = (p.cap * 0.016).max(0.55);
    let pulse = 0.85 + 0.15 * (t * 2.6 + s.u).sin();
    let edge = (1.0 - (s.d + rim * 0.6).abs() / rim).clamp(0.0, 1.0);
    ink.light(red, edge * mix(0.45, 0.85, big) * pulse);
    // Un jirón de humo pasa por delante.
    let front = drift * step(0.5, 0.2, hue) * s.ink * 0.4 * big;
    ink.light([0.85, 0.1, 0.12], front);
    ink.light([1.0, 0.25, 0.2], spark.1 * 0.8);
    ink.light([1.0, 0.7, 0.5], spark.0);
    ink
}

fn void(p: &Prepared, s: &Spot, t: f32, big: f32) -> Ink {
    let mut ink = Ink::default();
    // Franjas que saltan a los lados; cambian a golpes, no poco a poco.
    let beat = (t * 9.0).floor() as i32;
    let burst = if t == 0.0 { 1.0 } else { hash(beat, 0, p.seed) };
    let band = (s.v * 11.0).floor() as i32;
    let thin = (s.v * 34.0).floor() as i32;
    let jump = |row: i32, odds: f32, far: f32, seed: i32| {
        if hash(row, beat, p.seed + seed) < odds {
            (hash(row, beat, p.seed + seed + 1) - 0.5) * far
        } else {
            0.0
        }
    };
    let wild = step(0.3, 0.9, burst);
    let shift =
        (jump(band, 0.1 + 0.25 * wild, 0.13, 1) + jump(thin, 0.05 + 0.06 * wild, 0.34, 3)) * p.cap;
    let x = s.x + shift * mix(0.55, 1.0, big);
    let split = (p.cap * mix(0.06, 0.045, big) * (1.0 + wild * 0.5)).max(1.0);
    let cover = |x: f32| {
        let mut a = (p.at(x, s.y) + 0.5).clamp(0.0, 1.0);
        // Corte en diagonal en las letras redondas.
        for c in &p.round {
            let off = (x - c) + (s.y - p.top - p.cap * 0.5);
            let side = (x - c).abs() / p.cap;
            if side > 0.06 && side < 0.6 {
                a *= step(0.012, 0.026, (off / p.cap).abs());
            }
        }
        a
    };
    let (red, white, cyan) = (cover(x + split), cover(x), cover(x - split));
    // Halo rojo a un lado y cian al otro.
    let halo = |x: f32| (-(-p.at(x, s.y)).max(0.0) / (0.06 * p.cap)).exp() * 0.28;
    ink.light([0.9, 0.05, 0.18], halo(x + split * 1.5));
    ink.light([0.05, 0.75, 0.8], halo(x - split * 1.5));
    ink.over([0.98, 0.06, 0.2], red);
    ink.over([0.16, 0.86, 0.88], cyan);
    // Textura de pantalla dentro de la letra.
    let cell = hash(
        (x / p.cap * 22.0) as i32,
        (s.v * 60.0) as i32,
        p.seed + beat % 3,
    );
    let patch = value(s.u * 2.2, s.v * 5.0, p.seed + 11 + beat / 2);
    let dirt = step(0.7, 0.78, patch) * step(0.5, 0.55, cell) * 0.4 * big;
    let scan = if thin % 2 == 0 { 1.0 - 0.05 * big } else { 1.0 };
    ink.over(scale([0.97, 0.98, 0.98], (1.0 - dirt) * scan), white);
    // Trazos sueltos de interferencia que salen de las letras.
    let dash = hash(thin, beat / 2, p.seed + 21);
    if dash < mix(0.12, 0.3, big) {
        let run = value(s.u * 2.6 + dash * 90.0, thin as f32, p.seed + 22);
        let grit = hash((x / p.cap * 30.0) as i32, thin, p.seed + beat);
        let k = step(0.62, 0.7, run) * step(0.35, 0.45, grit) * (1.0 - s.ink);
        let k = k * step(0.5, 0.1, s.out) * step(0.16, 0.0, (s.v - 0.5).abs() - 0.5);
        let tone = match (dash * 1000.0) as i32 % 3 {
            0 => [0.95, 0.1, 0.22],
            1 => [0.15, 0.8, 0.82],
            _ => [0.6, 0.62, 0.64],
        };
        ink.light(tone, k * 0.75);
    }
    ink
}

fn horizon(p: &Prepared, s: &Spot, t: f32, big: f32, spark: (f32, f32)) -> Ink {
    let mut ink = Ink::default();
    let width = (p.right - p.left) / p.cap;
    let (cx, cy) = (s.u - width / 2.0, s.v - 0.52);
    // Agujero: un disco negro con el anillo de luz alrededor.
    let r = (cx * cx + cy * cy).sqrt();
    let turn = cy.atan2(cx);
    let hole = p.room * 0.75 + 0.2;
    ink.over([0.0; 3], step(hole + 0.03, hole - 0.03, r) * 0.8);
    // Hebras que giran: el ángulo se cose sobre un círculo.
    let a = turn - t * 0.9 / (0.4 + r);
    let swirl = fbm(a.cos() * 1.6 + r * 13.0, a.sin() * 1.6 + 4.0, p.seed);
    let ring = step(hole - 0.02, hole + 0.05, r) * (-(r - hole).max(0.0) / 0.2).exp();
    let strands = step(0.28, 0.72, swirl);
    ink.light(fire(0.4 + ring * 0.5), ring * (0.35 + strands * 0.95));
    let photon = (-((r - hole) / 0.018f32.max(0.8 / p.cap)).powi(2)).exp();
    ink.light([1.0, 0.72, 0.4], photon * 0.8);
    // Disco de gas inclinado que cruza todo el nombre.
    let (sin, cos) = (-0.16f32 / (1.0 + width * 0.12)).sin_cos();
    let (dx, dy) = (cx * cos - cy * sin, cx * sin + cy * cos);
    let e = ((dx / (width / 2.0 + 0.42)).powi(2) + (dy / (hole * 0.62)).powi(2)).sqrt();
    let flow = fbm(
        dx * 1.1 - t * 0.7 * dy.signum(),
        dy * 9.0 + e * 5.0,
        p.seed + 9,
    );
    let disc = step(1.1, 0.8, e) * step(0.2, 0.85, e) * step(0.25, 0.68, flow);
    ink.light(fire(0.26 + disc * 0.55), disc * mix(0.5, 1.1, big));
    // Llamas que suben del canto de las letras.
    let lift = fbm(s.u * 7.0, s.v * 4.5 + t * 2.6, p.seed + 3);
    let sway = (fbm(s.u * 4.0, s.v * 3.0 + t * 1.8, p.seed + 4) - 0.5) * 0.16;
    let below = p.at(s.x + sway * p.cap, s.y + lift * 0.2 * p.cap);
    let lick = (-(-below).max(0.0) / (0.05 * p.cap)).exp() * step(0.3, 0.62, lift);
    let halo = (-s.out / 0.05).exp() * 0.75 + (-s.out / 0.16).exp() * 0.3;
    // Una sombra corta separa la letra del disco que pasa por detrás.
    ink.over(
        [0.16, 0.02, 0.0],
        (-s.out / 0.1).exp() * 0.5 * (1.0 - s.ink),
    );
    ink.light([1.0, 0.36, 0.06], halo * (1.0 - s.ink) * 0.8);
    ink.light(fire(0.36 + lick * 0.3), lick * (1.0 - s.ink) * 0.8);
    // La letra, casi blanca de calor, más naranja en el canto.
    let boil = fbm(s.u * 5.0, s.v * 5.0 + t * 0.5, p.seed + 6);
    let rim = step(0.05 * p.cap, 0.0, s.d);
    let core = blend([1.0, 0.95, 0.78], [1.0, 0.84, 0.52], step(0.45, 0.85, boil));
    ink.over(blend(core, [1.0, 0.68, 0.26], rim * 0.65), s.ink);
    ink.light([1.0, 0.45, 0.1], spark.1 * 0.8);
    ink.light([1.0, 0.85, 0.5], spark.0);
    ink
}

fn ashes(p: &Prepared, s: &Spot, t: f32, big: f32, spark: (f32, f32)) -> Ink {
    let mut ink = Ink::default();
    let breath = 0.82 + 0.18 * (t * 2.1 + s.u * 1.3).sin();
    // Calor alrededor y humo que se va hacia arriba a la derecha.
    let glow = (-s.out / 0.13).exp() * 0.8 * breath * (1.0 - s.ink);
    ink.light([0.62, 0.03, 0.01], glow);
    let smoke = wisps(
        s.u * 1.2 - t * 0.25,
        s.v * 1.8 + s.u * 0.5,
        t * 0.35,
        p.seed,
    );
    let hue = value(s.u * 0.9, s.v + 2.0, p.seed + 1);
    let tone = blend([0.8, 0.12, 0.06], [0.22, 0.21, 0.21], step(0.4, 0.7, hue));
    ink.light(tone, smoke * (-s.out / 0.32).exp() * 0.6 * (1.0 - s.ink));
    // Carbón con grietas encendidas.
    let grain = fbm(s.u * 8.0, s.v * 8.0, p.seed + 2);
    let crack = (fbm(s.u * 3.4, s.v * 3.4, p.seed + 3) - 0.5).abs();
    let crack = step(0.022, 0.0, crack);
    let ember = value(s.u * 2.0 + t * 0.5, s.v * 2.0 - t * 0.7, p.seed + 4);
    // En pequeño manda el rojo: negro sobre negro no se leería.
    let coal = blend([0.86, 0.2, 0.11], [0.13, 0.12, 0.12], big);
    let hot = crack * step(0.4, 0.8, ember) * big;
    let body = blend(
        scale(coal, 0.65 + grain * 0.75),
        scale([1.0, 0.3, 0.08], breath),
        hot,
    );
    ink.over(body, s.ink);
    // Borde al rojo vivo.
    let w = (p.cap * 0.024).max(0.8);
    let edge = (1.0 - (s.d - w * 0.4).abs() / w).clamp(0.0, 1.0);
    let hot = step(
        0.35,
        0.85,
        value(s.u * 2.6 - t * 0.6, s.v * 2.6, p.seed + 5),
    );
    let color = blend([0.95, 0.17, 0.08], [1.0, 0.6, 0.28], hot);
    ink.light(color, edge * mix(0.75, 0.95, big) * breath);
    ink.light([1.0, 0.25, 0.08], spark.1 * 0.8);
    ink.light([1.0, 0.6, 0.3], spark.0);
    ink
}

fn storm(p: &Prepared, s: &Spot, t: f32, big: f32, bolt: (f32, f32)) -> Ink {
    let mut ink = Ink::default();
    let smoke = wisps(s.u * 1.4 + t * 0.1, s.v * 1.9, t * 0.2, p.seed);
    let fade = (-s.out / 0.26).exp() * (1.0 - s.ink);
    ink.light([0.34, 0.12, 0.13], smoke * fade * 0.7);
    let glow = (-s.out / 0.1).exp() * 0.35 * (1.0 - s.ink);
    ink.light([0.5, 0.02, 0.04], glow);
    // Canto de la piedra: la letra repetida hacia abajo a la derecha.
    let deep = (p.cap * 0.032).max(0.7);
    let mut side = 0.0f32;
    for k in 1..=4 {
        let o = deep * k as f32 / 4.0;
        side = side.max((p.at(s.x - o, s.y - o * 0.8) + 0.5).clamp(0.0, 1.0));
    }
    let wall = 0.1 + 0.08 * fbm(s.u * 10.0, s.v * 10.0, p.seed);
    ink.over([wall * 1.25, wall, wall], side);
    if s.ink > 0.0 {
        let rock = fbm(s.u * 6.0, s.v * 6.0, p.seed + 2);
        let pit = step(0.68, 0.8, fbm(s.u * 15.0, s.v * 15.0, p.seed + 3));
        let shade = bevel(p, s, (p.cap * 0.035).max(0.9));
        let mut v = mix(0.6, 0.34, big) + (rock - 0.5) * 0.4 - pit * 0.08 * big;
        v += if shade > 0.0 {
            shade * 0.5
        } else {
            shade * 0.12
        };
        // Grietas: hondas y negras, rojas cuando hay un rayo cerca.
        let wx = value(s.u * 5.0, s.v * 5.0, p.seed + 6) - 0.5;
        let wx = wx * 0.25;
        let crack = (fbm(s.u * 1.5 + wx, s.v * 1.5 + wx, p.seed + 5) - 0.5).abs();
        let crack = step(0.016, 0.004, crack) * 0.55 * big;
        let stone = blend([v, v * 0.97, v * 0.97], [0.02, 0.01, 0.01], crack);
        let hot = crack * bolt.1.min(1.0) * 0.8;
        let stone = blend(stone, [1.0, 0.12, 0.12], hot);
        ink.over(stone.map(|c| c.max(0.0)), s.ink);
    }
    // El rayo ilumina la piedra y pasa por delante.
    ink.light([0.95, 0.06, 0.09], bolt.1 * 0.85);
    ink.light([1.0, 0.78, 0.78], bolt.0);
    ink
}

/// Hueco del corte en un punto y cuánto calor le llega.
fn slash(p: &Prepared, s: &Spot) -> (f32, f32) {
    if p.cap < sparks::CUT {
        return (0.0, 0.0);
    }
    let (gap, first) = lanes(p);
    let along = s.u + (s.v - 0.5) / LEAN;
    let lane = ((along - first) / gap).round();
    // Distancia a la recta del corte, en altos.
    let d = (along - first - lane * gap) * LEAN / (1.0 + LEAN * LEAN).sqrt();
    let wobble = (value(s.u * 9.0, lane, p.seed + 60) - 0.5) * 0.02;
    let half = 0.02 + wobble + 0.35 / p.cap;
    let open = step(half + 0.6 / p.cap, half - 0.4 / p.cap, d.abs());
    (open, (-(d.abs() - half).max(0.0) / 0.05).exp())
}

fn blade(p: &Prepared, s: &Spot, t: f32, big: f32, cut: (f32, f32)) -> Ink {
    let mut ink = Ink::default();
    let (gap, near) = slash(p, s);
    let solid = s.ink * (1.0 - gap);
    let glow = (-s.out / 0.08).exp() * near * 0.5 * (1.0 - s.ink);
    ink.light([0.5, 0.03, 0.02], glow);
    if s.ink > 0.0 {
        let shade = bevel(p, s, p.cap * 0.05);
        let shade = shade * if shade > 0.0 { 0.42 } else { 0.3 };
        let brush = fbm(s.u * 3.0 + s.v * 9.0, s.v * 26.0 - s.u * 8.0, p.seed) - 0.5;
        let stain = step(0.55, 0.8, fbm(s.u * 4.0, s.v * 4.0, p.seed + 2));
        let scratch = value(s.u * 5.0 + s.v * 22.0, s.v * 3.0, p.seed + 3);
        let scratch = step(0.86, 0.93, scratch) * 0.22;
        let sweep = (s.u - s.v * 0.6 - t * 1.6).rem_euclid(6.0);
        let sweep = (-((sweep - 0.5) / 0.16).powi(2)).exp() * step(0.0, 0.3, t);
        let mut v = mix(0.66, 0.6, big) + (0.35 - s.v) * 0.2 + brush * 0.34 * big + shade;
        v += sweep * 0.3 - (stain * 0.2 + scratch) * big;
        // El corte aún está al rojo: tiñe el metal de al lado.
        let steel = blend([v, v, v * 1.02], [0.95, 0.16, 0.1], near * 0.75);
        ink.over([0.07, 0.01, 0.01], s.ink);
        ink.over(steel.map(|c| c.clamp(0.03, 1.0)), solid);
    }
    ink.light([1.0, 0.13, 0.06], cut.1 * 1.1);
    ink.light([1.0, 0.76, 0.5], cut.0);
    ink
}

fn broken(p: &Prepared, s: &Spot, t: f32, big: f32) -> Ink {
    let mut ink = Ink::default();
    let beat = (t * 12.0).floor() as i32;
    let row = (s.v * 40.0).floor() as i32;
    // Filas que se deslizan; más cerca del centro roto.
    let odds = 0.1 + 0.3 * step(0.16, 0.0, (s.v - 0.5).abs());
    let slip = if hash(row, beat, p.seed) < odds {
        (hash(row, beat, p.seed + 1) - 0.5) * 0.2 * p.cap
    } else {
        0.0
    };
    let roll = (s.v * 9.0 + t * 7.0).sin() * 0.012 * p.cap * step(0.0, 0.2, t);
    let x = s.x + slip * mix(0.25, 1.0, big) + roll;
    let cover = |x: f32| (p.at(x, s.y) + 0.5).clamp(0.0, 1.0);
    // Estela gris a los dos lados, rayada por filas.
    let streak = value(s.u * 1.5, s.v * 30.0, p.seed + beat % 4);
    let mut trail = 0.0f32;
    for k in 1..=5 {
        let o = k as f32 * 0.075 * p.cap;
        let near = cover(x + o).max(cover(x - o));
        trail = trail.max(near * (1.0 - k as f32 / 6.0));
    }
    let k = trail * step(0.3, 0.9, streak) * 0.5 * (1.0 - s.ink);
    ink.light([0.5, 0.53, 0.53], k);
    ink.light([0.45, 0.46, 0.46], (-s.out / 0.07).exp() * 0.3);
    // Sombra roja hacia la derecha.
    let off = (p.cap * 0.055).max(1.2);
    let red = cover(x - off).max(cover(x - off * 0.5));
    ink.over([0.62, 0.02, 0.04], red * 0.95);
    let white = cover(x);
    let worn = step(0.4, 0.65, value(s.u * 3.0, s.v * 3.0, p.seed + 9));
    let chip = step(0.64, 0.7, fbm(s.u * 24.0, s.v * 24.0, p.seed + 3)) * worn;
    let scar = (value(s.u * 3.0, s.v * 2.2, p.seed + 4) - 0.5).abs();
    let scar = step(0.014, 0.004, scar);
    let blood = step(0.62, 0.75, fbm(s.u * 5.0, s.v * 7.0, p.seed + 5));
    let wear = 1.0 - 0.12 * value(s.u * 14.0, s.v * 14.0, 3);
    let mut face = scale([0.95, 0.95, 0.94], wear);
    let dark = (chip * 0.7).max(scar * 0.55) * big;
    face = blend(face, [0.12, 0.08, 0.08], dark);
    face = blend(face, [0.55, 0.05, 0.06], blood * chip.max(0.25) * 0.8 * big);
    ink.over(face, white);
    // Líneas de interferencia que cruzan el nombre entero.
    let line = hash(row, beat / 2, p.seed + 31);
    if line < mix(0.07, 0.12, big) {
        let run = value(s.u * 1.7 + line * 300.0, row as f32, p.seed + 32);
        let grit = hash((s.x / p.cap * 24.0) as i32, row, p.seed + beat);
        let k = step(0.45, 0.6, run) * mix(0.4, 1.0, grit) * step(0.55, 0.1, s.out);
        let inside = step(0.1, 0.0, (s.v - 0.5).abs() - 0.5);
        ink.light([0.78, 0.8, 0.8], k * 0.6 * inside);
        ink.over([0.04; 3], k * white * 0.75 * big);
    }
    ink
}

fn phantom(p: &Prepared, s: &Spot, t: f32, big: f32, spark: (f32, f32)) -> Ink {
    let mut ink = Ink::default();
    // El aire deforma la letra y arrastra el humo hacia arriba.
    let sway = fbm(s.u * 2.4, s.v * 2.4 + t * 0.6, p.seed) - 0.5;
    let d = p.at(s.x + sway * 0.05 * big * p.cap, s.y);
    let cover = (d + 0.5).clamp(0.0, 1.0);
    let out = (-d).max(0.0) / p.cap;
    let hue = value(s.u * 0.9 + t * 0.08, s.v * 0.8, p.seed + 1);
    let tone = blend([1.0, 0.16, 0.18], [0.78, 0.74, 0.76], step(0.5, 0.72, hue));
    let glow = (-out / 0.08).exp() * 0.6 * (1.0 - cover);
    ink.light([0.6, 0.02, 0.05], glow);
    // Hebras que salen de las letras y se deshacen al alejarse.
    let pull = fbm(s.u * 1.8, s.v * 1.8 + t * 0.5, p.seed + 2) - 0.5;
    let up = p.at(
        s.x + pull * 0.9 * p.cap,
        s.y + (0.5 - s.v).signum() * 0.16 * p.cap,
    );
    let reach = (-(-up).max(0.0) / (0.16 * p.cap))
        .exp()
        .max((-out / 0.16).exp());
    let smoke = wisps(s.u * 1.9, s.v * 1.9, t * 0.4, p.seed + 3);
    ink.light(tone, smoke * reach * (1.0 - cover * 0.6));
    // Dentro, humo claro; el canto brilla.
    let fog = fbm(s.u * 3.2 + sway * 2.0, s.v * 3.2 + t * 0.7, p.seed + 4);
    let body = blend([0.8, 0.13, 0.16], [0.96, 0.78, 0.8], step(0.3, 0.68, fog));
    let body = blend(body, [1.0, 0.62, 0.64], 0.45 * (1.0 - big));
    ink.over(body, cover * mix(0.95, 0.72 + fog * 0.3, big));
    let w = (p.cap * 0.02).max(0.6);
    let edge = (1.0 - (d - w * 0.3).abs() / w).clamp(0.0, 1.0);
    ink.light([1.0, 0.55, 0.56], edge * mix(0.35, 0.6, big));
    ink.light([1.0, 0.2, 0.15], spark.1 * 0.8);
    ink.light([1.0, 0.65, 0.5], spark.0);
    ink
}
