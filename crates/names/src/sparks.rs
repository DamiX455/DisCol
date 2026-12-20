//! Rayos, cortes y brasas: se dibujan por tramos en una capa de luz que los
//! materiales suman después.

use crate::Style;
use crate::noise::{hash, mix, step, value};
use crate::paint::detail;
use crate::shape::{Point, Prepared};

/// Núcleo (blanco) y halo (color) de cada píxel.
type Light = (f32, f32);

struct Glow {
    width: usize,
    height: usize,
    light: Vec<Light>,
}

/// La capa de luz de un estilo; vacía si no usa ninguna.
pub fn layer(p: &Prepared, t: f32) -> Vec<Light> {
    if matches!(p.style, Style::Void | Style::Static) {
        return Vec::new();
    }
    let mut g = Glow {
        width: p.width,
        height: p.height,
        light: vec![(0.0, 0.0); p.width * p.height],
    };
    // Brasas por cada alto de mayúscula de ancho.
    let density = match p.style {
        Style::Ashes => 16.0,
        Style::Horizon => 9.0,
        Style::Eclipse => 6.0,
        Style::Blade => 0.0,
        _ => 5.0,
    };
    match p.style {
        Style::Storm => bolts(&mut g, p, t),
        Style::Blade => slashes(&mut g, p, t),
        _ => {}
    }
    embers(&mut g, p, t, density);
    g.light
}

impl Glow {
    /// Un tramo con núcleo de radio `core` y halo de radio `halo`; la fuerza
    /// va de `k.0` a `k.1`.
    fn segment(&mut self, a: Point, b: Point, core: f32, halo: f32, k: (f32, f32)) {
        let reach = halo * 2.6 + core;
        let (x0, x1) = (a.0.min(b.0) - reach, a.0.max(b.0) + reach);
        let (y0, y1) = (a.1.min(b.1) - reach, a.1.max(b.1) + reach);
        let clip = |v: f32, n: usize| v.clamp(0.0, n as f32) as usize;
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).max(1e-6);
        for y in clip(y0, self.height)..clip(y1 + 1.0, self.height) {
            for x in clip(x0, self.width)..clip(x1 + 1.0, self.width) {
                let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                let t = ((px * dx + py * dy) / len).clamp(0.0, 1.0);
                let (ex, ey) = (px - t * dx, py - t * dy);
                let d = (ex * ex + ey * ey).sqrt();
                if d > reach {
                    continue;
                }
                let k = mix(k.0, k.1, t);
                let cell = &mut self.light[y * self.width + x];
                let line = (core + 0.5 - d).clamp(0.0, 1.0);
                cell.0 = cell.0.max(line * k);
                let soft = 1.0 - d / reach;
                cell.1 = cell.1.max(soft * soft * soft * k);
            }
        }
    }
}

/// Rayos que cruzan el nombre; cambian de forma varias veces por segundo.
fn bolts(g: &mut Glow, p: &Prepared, t: f32) {
    let beat = (t * 8.0).floor() as i32;
    let width = p.right - p.left;
    let count = ((width / p.cap / 1.1).ceil() as i32).clamp(1, 9);
    let core = (p.cap * 0.007).max(0.12);
    // En pequeño los rayos no deben tapar las letras.
    let big = detail(p);
    let stride = width / count as f32;
    for i in 0..count {
        // Cada rayo vive dos golpes, así no parpadean todos a la vez.
        let life = (beat + i) / 2;
        let power = 0.62 + 0.38 * hash(i, beat, p.seed + 40);
        let seed = p.seed + i * 97 + life * 13;
        let h = |k: i32| hash(k, i, seed);
        let x = p.left + stride * (i as f32 + 0.15 + 0.35 * h(1));
        let reach = p.cap * (0.5 + 0.5 * h(3));
        let (mut from, mut to) = (p.top - 0.3 * p.cap, p.top + 1.3 * p.cap);
        if h(2) < 0.5 {
            (from, to) = (to, from);
        }
        let bolt = Bolt {
            core,
            halo: p.cap * 0.06,
            power: power * mix(0.55, 1.0, big),
            seed,
            depth: (1.0 + 3.0 * big) as i32,
        };
        bolt.draw(g, (x - reach, from), (x + stride * 0.6 + reach, to));
    }
}

struct Bolt {
    core: f32,
    halo: f32,
    power: f32,
    seed: i32,
    /// Cuántas veces puede ramificarse.
    depth: i32,
}

impl Bolt {
    fn draw(&self, g: &mut Glow, a: Point, b: Point) {
        let n = if self.depth > 1 { 14 } else { 7 };
        let h = |i: i32, k: i32| hash(i, k, self.seed);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        // Más fino y débil hacia las puntas.
        let taper = |i: i32| {
            let f = i as f32 / n as f32;
            self.power * step(0.0, 0.25, f) * mix(0.55, 1.0, step(1.0, 0.7, f))
        };
        let mut last = a;
        for i in 1..=n {
            let f = i as f32 / n as f32;
            let off = if i == n {
                0.0
            } else {
                (h(i, 3) - 0.5) * 0.13 + (value(f * n as f32 / 3.5, 0.0, self.seed + 5) - 0.5) * 0.5
            };
            let next = (a.0 + dx * f - dy * off, a.1 + dy * f + dx * off * 0.45);
            g.segment(last, next, self.core, self.halo, (taper(i - 1), taper(i)));
            let odds = if self.depth > 1 { 0.42 } else { 0.3 };
            if self.depth > 0 && h(i, 7) < odds {
                let turn = if h(i, 8) < 0.5 { 0.8 } else { -0.8 };
                let size = 0.18 + 0.2 * h(i, 9);
                let end = (
                    next.0 + (dx - dy * turn) * size,
                    next.1 + (dy + dx * turn * 0.6) * size,
                );
                let twig = Bolt {
                    core: self.core * 0.55,
                    halo: self.halo * 0.55,
                    power: self.power * 0.6,
                    seed: self.seed + i * 31,
                    depth: self.depth - 2,
                };
                twig.draw(g, next, end);
            }
            last = next;
        }
    }
}

/// Pendiente de los cortes de Blade: cuánto suben por píxel a la derecha.
pub const LEAN: f32 = 0.52;

/// Los cortes de Blade, en altos de mayúscula: cada cuánto hay uno y dónde
/// cruza el primero la media altura.
pub fn lanes(p: &Prepared) -> (f32, f32) {
    let width = (p.right - p.left) / p.cap;
    let gap = width / (width / 1.9).round().max(1.0);
    (gap, gap * 0.5)
}

/// Por debajo de este alto un corte tacharía el nombre: solo un destello.
pub const CUT: f32 = 24.0;

fn slashes(g: &mut Glow, p: &Prepared, t: f32) {
    if p.cap < CUT {
        return glint(g, p, t);
    }
    let (gap, first) = lanes(p);
    let count = ((p.right - p.left) / p.cap / gap).round() as i32;
    for i in 0..count {
        let cx = p.left + (first + gap * i as f32) * p.cap;
        let cy = p.top + 0.5 * p.cap;
        let pulse = 0.75 + 0.25 * (t * 5.0 + i as f32 * 1.7).sin();
        // Línea de luz por el labio de abajo, que se afila en las puntas.
        let half = p.cap * 1.45;
        let at = |f: f32| (cx + f * half, cy - f * half * LEAN + 0.024 * p.cap);
        let power = |f: f32| {
            let hot = value(f * 3.0 + t * 2.0, i as f32, p.seed + 50);
            (1.0 - f * f).max(0.0) * (0.35 + 0.65 * hot) * pulse
        };
        for k in 0..10 {
            let (a, b) = (k as f32 / 5.0 - 1.0, (k + 1) as f32 / 5.0 - 1.0);
            let core = (p.cap * 0.012).max(0.2);
            g.segment(at(a), at(b), core, p.cap * 0.06, (power(a), power(b)));
        }
        // Chispas que saltan del corte.
        let n = (6.0 + 84.0 * detail(p)) as i32;
        for k in 0..n {
            let h = |j: i32| hash(k, j + i * 7, p.seed + 70);
            let age = (h(1) + t * (0.7 + h(2) * 0.8)).fract();
            let from = at(h(3) * 1.6 - 0.8);
            let dir = if h(4) < 0.5 { 1.0 } else { -1.0 };
            let (vx, vy) = (dir * (0.3 + h(5) * 0.7), -dir * 0.5 + (h(6) - 0.5) * 0.9);
            let far = age * 0.75 * p.cap;
            let x = from.0 + vx * far;
            let y = from.1 + vy * far + age * age * 0.2 * p.cap;
            let tail = p.cap * 0.14 * (0.3 + h(7));
            let power = (1.0 - age) * 0.9;
            g.segment(
                (x - vx * tail, y - vy * tail),
                (x, y),
                (p.cap * 0.015 * (0.4 + h(8))).max(0.1),
                p.cap * 0.024,
                (power * 0.3, power),
            );
        }
    }
}

/// Blade a tamaño de chat: un tajo corto en la esquina y chispas que caen.
fn glint(g: &mut Glow, p: &Prepared, t: f32) {
    let cap = p.cap;
    let at = |f: f32| (p.right + (0.16 + f) * cap, p.top + (0.02 - f * LEAN) * cap);
    let pulse = 0.8 + 0.2 * (t * 6.0).sin();
    g.segment(at(-0.22), at(0.0), 0.35, 1.2, (0.0, pulse));
    g.segment(at(0.0), at(0.22), 0.35, 1.2, (pulse, 0.0));
    for k in 0..5 {
        let h = |j: i32| hash(k, j, p.seed + 70);
        let age = (h(1) + t * (0.7 + h(2) * 0.8)).fract();
        let x = p.right + (0.1 + (h(3) - 0.2) * age * 0.5) * cap;
        let y = p.top + (h(4) * 0.3 + age * 0.9) * cap;
        let power = (1.0 - age) * 0.8;
        g.segment((x, y), (x, y + 0.1 * cap), 0.2, 0.8, (power * 0.4, power));
    }
}

/// Brasas que suben y se apagan, `density` por cada alto de ancho.
fn embers(g: &mut Glow, p: &Prepared, t: f32, density: f32) {
    let (width, height) = (p.width as f32, p.height as f32);
    let few = mix(0.3, 1.0, detail(p));
    let count = (width / p.cap * density * few).min(160.0) as i32;
    for i in 0..count {
        let h = |j: i32| hash(i, j, p.seed + 80);
        let age = (h(1) + t * (0.18 + h(2) * 0.3)).fract();
        let x = h(4) * width + age * p.cap * (0.1 + 0.4 * h(5));
        let y = h(6) * height * 1.25 - age * height * (0.35 + h(3) * 0.5);
        let power = (age * 6.0).min(1.0) * (1.0 - age) * (0.35 + 0.65 * h(7));
        let tail = p.cap * 0.045 * h(8);
        g.segment(
            (x - tail * 0.5, y + tail),
            (x, y),
            (p.cap * 0.008 * (0.5 + h(9))).max(0.1),
            (p.cap * 0.018).max(0.35),
            (power * 0.5, power),
        );
    }
}
