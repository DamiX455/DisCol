//! Agujero negro procedural: disco casi de canto con vetas, arco lenteado
//! por encima y por debajo de la sombra y estrellas que caen en espiral.
//!
//! La deformación se calcula una vez (tablas de media y de un cuarto de
//! imagen, por simetría). Cada fotograma solo consulta vetas que giran a
//! una velocidad que depende del radio y escribe en el búfer recibido: no
//! pide memoria.

use std::f32::consts::{PI, TAU};

/// Tamaño del búfer RGB. Se enseña al doble (o al triple) en pantalla.
pub const W: usize = 364;
pub const H: usize = 156;
/// Píxeles del búfer por radio de la sombra. `backdrop.slint` dibuja el
/// anillo de fotones con esta misma medida.
pub const UNIT: f32 = 40.;

const HW: usize = W / 2;
const HH: usize = H / 2;
/// Filas del búfer que toca el disco.
const DISK_TOP: usize = HH - 24;
const DISK_ROWS: usize = 24 + 40;
/// Columnas (desde el centro) que toca el arco.
const ARC_COLS: usize = 113;

/// Inclinación del disco y cuánto baja su centro por la perspectiva.
const TILT: f32 = 0.158;
const DROP: f32 = 0.165;

/// Vetas: ángulo × radio.
const DISK_TEX: (usize, usize) = (512, 64);
const ARC_TEX: (usize, usize) = (128, 64);
/// Cada cuánto se renueva el arrastre de las vetas (dos fases fundidas):
/// sin esto el giro diferencial las estiraría hasta borrarlas.
const CYCLE: f32 = 26.;

const SPECKS: usize = 120;
const STARS: usize = 14;
const TRAIL: usize = 44;

/// Un píxel de una capa en 4 bytes: ángulo (14 bits por vuelta), fila de
/// la textura en 6.4 y brillo (128 = 1).
#[derive(Clone, Copy, Default)]
struct Cell(u32);

impl Cell {
    /// `angle` en radianes; `row` de 0 a 1 entre `rows` filas.
    fn new(angle: f32, row: f32, rows: usize, light: f32) -> Cell {
        let row = (row.clamp(0., 0.999) * (rows - 1) as f32 * 16.) as u32;
        let light = (light.max(0.) * 128.).min(255.) as u32;
        Cell(((u32::from(turn(angle)) >> 2) << 18) | (row << 8) | light)
    }
    /// Vuelta = 65536.
    fn angle(self) -> u16 {
        ((self.0 >> 18) << 2) as u16
    }
    /// Fila en 8.8.
    fn row(self) -> u16 {
        (((self.0 >> 8) & 1023) << 4) as u16
    }
    fn light(self) -> u32 {
        self.0 & 255
    }
}

pub struct Hole {
    disk: Box<[Cell]>,
    arc: Box<[Cell]>,
    disk_tex: Box<[u8]>,
    arc_tex: Box<[u8]>,
    warm: [[u8; 3]; 256],
    seed: u32,
}

/// Cómo se compone el fotograma.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Color del chat: se suma la luz encima.
    pub bg: [u8; 3],
    /// Brillo general de 0 a 1.
    pub gain: f32,
    /// Velo tras el texto: luz máxima (0 a 1) en la columna de los
    /// mensajes y en el borde derecho. Lo que pasa de ahí se comprime.
    pub caps: [f32; 2],
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn bump(center: f32, width: f32, x: f32) -> f32 {
    let d = (x - center) / width;
    (-d * d).exp()
}

/// Ruido entero → 0..1, el mismo en cualquier máquina.
fn hash(seed: u32, x: u32, y: u32) -> f32 {
    let mut h = seed ^ x.wrapping_mul(0x9e37_79b1) ^ y.wrapping_mul(0x85eb_ca77);
    h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
    h = (h ^ (h >> 12)).wrapping_mul(0x297a_2d39);
    ((h ^ (h >> 15)) >> 8) as f32 / (1u32 << 24) as f32
}

/// Ruido de valor suave, periódico en `x` cada `period`.
fn noise(seed: u32, x: f32, y: f32, period: u32) -> f32 {
    let (xf, yf) = (x.floor(), y.floor());
    let (tx, ty) = (smooth(0., 1., x - xf), smooth(0., 1., y - yf));
    let x0 = xf.rem_euclid(period as f32) as u32;
    let x1 = (x0 + 1) % period;
    let y0 = (yf + 64.) as u32;
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    mix(
        mix(hash(seed, x0, y0), hash(seed, x1, y0), tx),
        mix(hash(seed, x0, y0 + 1), hash(seed, x1, y0 + 1), tx),
        ty,
    )
}

/// Filamento: 1 en la cresta del ruido, 0 lejos de ella.
fn ridge(n: f32, sharp: f32) -> f32 {
    (1. - (2. * n - 1.).abs()).powf(sharp)
}

fn turn(a: f32) -> u16 {
    (a.rem_euclid(TAU) / TAU * 65536.) as u32 as u16
}

impl Hole {
    pub fn new(seed: u32) -> Hole {
        let mut h = Hole {
            disk: vec![Cell::default(); DISK_ROWS * HW].into_boxed_slice(),
            arc: vec![Cell::default(); HH * ARC_COLS].into_boxed_slice(),
            disk_tex: vec![0; DISK_TEX.0 * DISK_TEX.1].into_boxed_slice(),
            arc_tex: vec![0; ARC_TEX.0 * ARC_TEX.1].into_boxed_slice(),
            warm: [[0; 3]; 256],
            seed,
        };
        h.build_cells();
        h.build_textures();
        // Del marrón al dorado y al crema, como metal al calentarse.
        for (i, c) in h.warm.iter_mut().enumerate() {
            let t = i as f32 / 255.;
            let rgb = [
                1.04 * t.powf(0.78),
                0.96 * t.powf(1.22),
                0.88 * t.powf(1.95),
            ];
            *c = rgb.map(|v| (v.min(1.) * 255.) as u8);
        }
        h
    }

    fn build_cells(&mut self) {
        for y in 0..DISK_ROWS {
            for x in 0..HW {
                let u = (x as f32 + 0.5) / UNIT;
                let v = ((y + DISK_TOP) as f32 + 0.5 - HH as f32) / UNIT;
                let dv = (v - DROP) / TILT;
                let r = (u * u + dv * dv).sqrt();
                // 0 = borde interior, 1 = borde exterior.
                let t = (r - 0.75) / (4.45 - 0.75);
                let back = dv < 0.;
                let mut l = smooth(0., 0.07, t) * (1. - smooth(0.84, 1., t));
                // Brillante cerca del agujero y tenue hacia fuera.
                l *= 0.42 + 1.15 * bump(0.28, 0.27, t);
                // Los extremos concentran más luz que el frente y el fondo.
                let side = (u / r.max(0.01)).min(1.);
                l *= 0.50 + 0.50 * side * side + 0.75 * bump(0.10, 0.11, t) * (1. - side);
                if back {
                    // La sombra tapa la mitad trasera.
                    let d = (u * u + v * v).sqrt();
                    l *= smooth(1.0, 1.03, d) * 0.9;
                } else if u < 1. {
                    // El frente entra en la sombra sin escalón.
                    l *= smooth(0., 0.8, dv).max(smooth(0.97, 1.03, (u * u + v * v).sqrt()));
                }
                // Hueco oscuro entre el anillo y el disco, a los lados.
                l *= 1. - 0.9 * bump(1.18, 0.17, u) * bump(-0.08, 0.17, v);
                self.disk[y * HW + x] = Cell::new(dv.atan2(u), t, DISK_TEX.1, l);
            }
        }
        for y in 0..HH {
            for x in 0..ARC_COLS {
                let (u, v) = ((x as f32 + 0.5) / UNIT, (y as f32 + 0.5) / UNIT);
                let d = (u * u + v * v).sqrt();
                // Al bajar hacia el disco el arco se abre, como una campana.
                let flare = 1. - 0.27 * (-(v / 0.50).powi(2)).exp() * smooth(0.8, 1.7, u);
                let r = d * flare;
                let t = (r - 1.12) / (1.95 - 1.12);
                let mut l = smooth(0.09, 0.15, t) * (1. - smooth(0.36, 0.70, t));
                l *= 0.72 + 1.15 * bump(0.20, 0.10, t);
                // Hilos violáceos por fuera.
                l += 0.20 * bump(0.80, 0.035, t) + 0.13 * bump(0.91, 0.03, t);
                l *= smooth(0.10, 0.55, v);
                // Bruma entre el anillo de fotones y el arco.
                l += 0.15 * smooth(1.0, 1.03, d) * (1. - smooth(1.15, 1.3, d));
                // Luz difusa que se pierde en el negro.
                l += 0.05
                    * smooth(1., 1.1, d)
                    * (1. - smooth(1.3, 2.5, d))
                    * (1. - smooth(1.5, 1.95, v));
                self.arc[y * ARC_COLS + x] = Cell::new(v.atan2(u), t, ARC_TEX.1, l);
            }
        }
    }

    fn build_textures(&mut self) {
        let s = self.seed;
        let (w, h) = DISK_TEX;
        for j in 0..h {
            let r = j as f32 / (h - 1) as f32;
            for i in 0..w {
                let a = i as f32 / w as f32;
                // Espirales suaves: el ruido se tuerce con el radio.
                let warp = noise(s ^ 9, a * 6., r * 5., 6) * 1.6;
                let wisps = ridge(noise(s ^ 1, a * 6. + r * 3., r * 13. + warp, 6), 6.);
                let fine = ridge(noise(s ^ 2, a * 13. + r * 5., r * 27. + warp * 1.6, 13), 4.);
                let rings = noise(s ^ 3, a * 4., r * 34., 4);
                let clouds = noise(s ^ 4, a * 9. + r * 4., r * 6., 9);
                let v = 0.05
                    + 0.26 * rings * rings
                    + (1.15 * wisps + 1.05 * fine) * (0.25 + 1.1 * clouds);
                self.disk_tex[j * w + i] = (v.clamp(0., 1.) * 255.) as u8;
            }
        }
        let (w, h) = ARC_TEX;
        for j in 0..h {
            let r = j as f32 / (h - 1) as f32;
            for i in 0..w {
                let a = i as f32 / w as f32;
                let broad = noise(s ^ 5, a * 3., r * 15., 3);
                let thin = noise(s ^ 6, a * 4., r * 31., 4);
                let v = 0.10 + 0.48 * broad + 1.08 * thin * thin;
                self.arc_tex[j * w + i] = (v.clamp(0., 1.) * 255.) as u8;
            }
        }
    }

    /// Pinta el instante `time` (segundos) en `out`, `W`×`H` píxeles RGB.
    /// Mismo instante, mismo fotograma.
    pub fn render(&self, time: f32, look: Look, out: &mut [u8]) {
        assert_eq!(out.len(), W * H * 3);
        let gain = (look.gain.clamp(0., 1.) * 256.) as u32;
        let disk = Spin::new(time, DISK_TEX, 0.36, 1.5);
        let arc = Spin::new(time, ARC_TEX, 0.30, 0.6);
        let caps: [u32; W] = std::array::from_fn(|x| look.cap(x));
        for y in 0..H {
            let row = &mut out[y * W * 3..(y + 1) * W * 3];
            let up = y < HH;
            let qy = if up { HH - 1 - y } else { y - HH };
            let disk_row = (DISK_TOP..DISK_TOP + DISK_ROWS)
                .contains(&y)
                .then(|| &self.disk[(y - DISK_TOP) * HW..(y - DISK_TOP + 1) * HW]);
            let arc_row = &self.arc[qy * ARC_COLS..(qy + 1) * ARC_COLS];
            for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let west = x < HW;
                let qx = if west { HW - 1 - x } else { x - HW };
                let mut light = 0;
                let mut violet = 0;
                if let Some(c) = disk_row.map(|r| r[qx]).filter(|c| c.light() > 0) {
                    let a = if west {
                        32768u16.wrapping_sub(c.angle())
                    } else {
                        c.angle()
                    };
                    let l = (disk.sample(&self.disk_tex, a, c.row()) * c.light()) >> 7;
                    // Borde exterior violáceo.
                    let rim = u32::from(c.row() >> 8).saturating_sub(42) * 13;
                    violet += (l * rim * 3 / 2) >> 8;
                    light += (l * (256 - rim.min(256))) >> 8;
                }
                if let Some(c) = arc_row.get(qx).filter(|c| c.light() > 0) {
                    let a = match (west, up) {
                        (false, false) => c.angle(),
                        (true, false) => 32768u16.wrapping_sub(c.angle()),
                        (false, true) => c.angle().wrapping_neg(),
                        (true, true) => c.angle().wrapping_add(32768),
                    };
                    let l = (arc.sample(&self.arc_tex, a, c.row()) * c.light()) >> 7;
                    let r = u32::from(c.row() >> 8);
                    let rim =
                        r.saturating_sub(40) * 14 + (if (5..11).contains(&r) { 110 } else { 0 });
                    let rim = rim.min(220);
                    violet += (l * rim) >> 8;
                    light += (l * (256 - rim)) >> 8;
                }
                // Por encima de 1 la luz se comprime: no quema a blanco.
                let light = if light > 210 {
                    210 + (light - 210) / 2
                } else {
                    light
                };
                let w = self.warm[light.min(255) as usize];
                let add = [
                    u32::from(w[0]) + violet * 122 / 256,
                    u32::from(w[1]) + violet * 108 / 256,
                    u32::from(w[2]) + violet,
                ];
                // El velo baja los tres canales a la vez: conserva el dorado.
                let top = (add[0].max(add[1]).max(add[2]) * gain) >> 8;
                if top == 0 {
                    px.copy_from_slice(&look.bg);
                    continue;
                }
                let scale = (shoulder(top.min(255), caps[x]) * gain) / top;
                for ((p, a), b) in px.iter_mut().zip(add).zip(look.bg) {
                    *p = (u32::from(b) + ((a * scale) >> 8)).min(255) as u8;
                }
            }
        }
        self.specks(time, look, &caps, out);
        self.stars(time, look, &caps, out);
    }

    /// Motas doradas del borde del disco, que orbitan con él.
    fn specks(&self, time: f32, look: Look, caps: &[u32; W], out: &mut [u8]) {
        for i in 0..SPECKS as u32 {
            let h = |n| hash(self.seed ^ 77, i, n);
            let r = 2.9 + 1.6 * h(0).sqrt();
            let a = h(1) * TAU + time * 0.36 / r.powf(1.5) * 1.6;
            let (s, c) = a.sin_cos();
            let (u, v) = (c * r, s * r * TILT * 1.06 + DROP + (h(2) - 0.5) * 0.16);
            if s < 0. && u * u + v * v < 1.05 {
                continue;
            }
            let blink = 0.7 + 0.3 * (time * (0.6 + h(3)) + h(4) * TAU).sin();
            let l = (0.25 + 0.75 * h(5) * h(5)) * blink;
            splat(out, u, v, l, look, caps);
        }
    }

    /// Estrellas absorbidas: caen en espiral dejando una estela fina.
    fn stars(&self, time: f32, look: Look, caps: &[u32; W], out: &mut [u8]) {
        for i in 0..STARS as u32 {
            let life = 11. + 8. * hash(self.seed ^ 5, i, 0);
            let t = time / life + hash(self.seed ^ 5, i, 1);
            let (round, p) = (t.floor(), t.fract());
            let h = |n| hash(self.seed ^ 31, i.wrapping_add(round as u32 * 97), n);
            let (start, reach) = (h(0) * TAU, 3.0 + 1.3 * h(1));
            let (open, lean) = (0.22 + 0.36 * h(2), (h(3) - 0.5) * 0.7);
            let (ls, lc) = lean.sin_cos();
            for k in 0..TRAIL {
                // Pasos de un píxel más o menos: la estela no sale punteada.
                let pace = 5.5 + 22.5 * p.powi(4);
                let q = p - k as f32 * 0.9 / (UNIT * reach * pace);
                if q <= 0. {
                    break;
                }
                // El radio se cierra despacio y al final se desploma.
                let r = 1. + (reach - 1.) * (1. - q * q).sqrt();
                let a = start + 5.5 * q + 4.5 * q.powi(5);
                let (s, c) = a.sin_cos();
                let (x, y) = (c * r, s * r * (open + (1. - open) * (1. / r).powi(2)));
                let (u, v) = (x * lc - y * ls, x * ls + y * lc);
                if u * u + v * v < 1.03 {
                    continue;
                }
                let tail = 1. - k as f32 / TRAIL as f32;
                let l = smooth(0., 0.12, q) * (1. - smooth(0.96, 1., q)) * tail * tail;
                splat(out, u, v, l * 0.6, look, caps);
            }
        }
    }
}

impl Look {
    /// Tope de luz de la columna `x`, de 0 a 255.
    fn cap(self, x: usize) -> u32 {
        let [text, edge] = self.caps;
        let t = smooth(0.75, 0.90, x as f32 / W as f32);
        ((text + (edge - text) * t).clamp(0., 1.) * 255.) as u32
    }
}

/// Deja igual lo tenue y lleva lo más brillante (255) justo a `cap`.
fn shoulder(v: u32, cap: u32) -> u32 {
    v.min(cap * 408 * v / ((v + 153) * 255))
}

/// Suma un punto de luz dorada repartido entre los cuatro píxeles vecinos.
fn splat(out: &mut [u8], u: f32, v: f32, light: f32, look: Look, caps: &[u32; W]) {
    let (x, y) = (u * UNIT + HW as f32 - 0.5, v * UNIT + HH as f32 - 0.5);
    if !(x >= 1. && y >= 1. && x < (W - 2) as f32 && y < (H - 2) as f32) {
        return;
    }
    // Se apaga al acercarse al borde del búfer para que no se note.
    let edge = (y.min(H as f32 - y) / 14.)
        .min(x.min(W as f32 - x) / 14.)
        .min(1.);
    let (xi, yi) = (x as usize, y as usize);
    let (fx, fy) = (x - xi as f32, y - yi as f32);
    let k = light * edge * look.gain * 255.;
    for (dx, dy, part) in [
        (0, 0, (1. - fx) * (1. - fy)),
        (1, 0, fx * (1. - fy)),
        (0, 1, (1. - fx) * fy),
        (1, 1, fx * fy),
    ] {
        let at = ((yi + dy) * W + xi + dx) * 3;
        let cap = caps[xi + dx];
        for ((p, c), b) in out[at..at + 3]
            .iter_mut()
            .zip([1.0, 0.80, 0.50])
            .zip(look.bg)
        {
            let top = (u32::from(b) + cap).min(255) as u8;
            *p = (*p).max(p.saturating_add((c * part * k) as u8).min(top));
        }
    }
}

/// Giro diferencial: cada fila de la textura avanza a su velocidad, en dos
/// fases desfasadas medio ciclo que se funden entre sí.
struct Spin {
    offsets: [[u16; 64]; 2],
    mix: u32,
    size: (usize, usize),
}

impl Spin {
    fn new(time: f32, size: (usize, usize), speed: f32, falloff: f32) -> Spin {
        let mut offsets = [[0; 64]; 2];
        let mut mix = 0;
        for (n, rows) in offsets.iter_mut().enumerate() {
            let c = time / CYCLE + n as f32 * 0.5;
            let (round, p) = (c.floor(), c.fract());
            if n == 1 {
                mix = ((1. - (2. * p - 1.).abs()) * 256.) as u32;
            }
            for (j, o) in rows.iter_mut().enumerate() {
                let r = 1. + 2.6 * j as f32 / 63.;
                let swirl = speed / r.powf(falloff) * (p - 0.5) * CYCLE;
                // El conjunto gira siempre; cada ciclo cambia de sitio.
                let base = speed * 0.30 * time + round * 2.4 + n as f32 * PI;
                *o = turn(-(swirl + base));
            }
        }
        Spin { offsets, mix, size }
    }

    /// Brillo de 0 a 255 con interpolación en ángulo y radio.
    fn sample(&self, tex: &[u8], angle: u16, row: u16) -> u32 {
        let (w, h) = self.size;
        let (j, fr) = (usize::from(row >> 8), u32::from(row & 255));
        let shift = 16 - w.trailing_zeros();
        let one = |n: usize| {
            let line = |j: usize| {
                let a = u32::from(angle.wrapping_add(self.offsets[n][j]));
                let i = (a >> shift) as usize;
                let f = (a & ((1 << shift) - 1)) << 8 >> shift;
                let base = j * w;
                let p = u32::from(tex[base + i]);
                let q = u32::from(tex[base + ((i + 1) & (w - 1))]);
                p * (256 - f) + q * f
            };
            (line(j) * (256 - fr) + line((j + 1).min(h - 1)) * fr) >> 16
        };
        (one(0) * (256 - self.mix) + one(1) * self.mix) >> 8
    }
}
