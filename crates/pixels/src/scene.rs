//! Una escena viva: una imagen fija nítida (`still`) y su movimiento, que se
//! calcula en cada paso en vez de leerse de un vídeo. Los efectos se evalúan
//! en una malla de nodos (uno cada 16×8 píxeles) y se interpolan: desplazan
//! de dónde se lee la imagen, cambian su luz o suman luz encima. No hay
//! fotogramas guardados y cualquier cadencia sale igual de suave.

use crate::still::{Cover, ceiling, chroma_stride, planes_len};
use crate::tiles::{Block, Source, TH, TW};

const NX: usize = 16;
const NY: usize = 8;
/// Nodos a lo ancho de una baldosa, con los dos bordes.
const ACROSS: usize = TW / NX + 1;
/// Lado del ruido, que se repite sin costura.
const NOISE: usize = 128;
/// Números de cada efecto.
pub const PARAMS: usize = 16;
/// Topes de un archivo ajeno.
pub const MAX_EFFECTS: usize = 24;
pub const MAX_MAPS: usize = 24;
const MAX_MOTES: usize = 200;

/// Un efecto tal como viene en el archivo. `a`, `b` y `p` son mapas (0 =
/// ninguno, 1 = el primero). Distancias en píxeles de una imagen de 1080 de
/// alto; frecuencias en vueltas por segundo; luces en niveles de 0 a 255 con
/// el oscurecido por defecto.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effect {
    pub kind: u8,
    pub a: u8,
    pub b: u8,
    pub p: u8,
    pub v: [f32; PARAMS],
}

/// Corriente continua por (a, b): `v[0]` px por vuelta, `v[1]` vueltas/s.
pub const FLOW: u8 = 1;
/// Vaivén: desplaza a·v[0] en x y a·v[1] en y, con la fase del mapa `p` ×
/// v[4]; v[2] vueltas/s, v[3] desfase de la y.
pub const SWAY: u8 = 2;
/// Luz que va y viene: a·v[0]·sen(p·v[4] + v[2]·t + v[3]).
pub const PULSE: u8 = 3;
/// Luz con ruido que se desplaza: a·v[0]; v[1] manchas por alto de imagen,
/// v[2] y v[3] manchas/s.
pub const DRIFT: u8 = 4;
/// Suma el color v[5..8] por el mapa, con el vaivén de `PULSE`.
pub const GLOW: u8 = 5;
/// Suma humo del color v[5..8]: v[0] fuerza, v[1..4] como `DRIFT`, v[4]
/// cuánto se retuerce, v[8] y v[9] umbral y blandura.
pub const SMOKE: u8 = 6;
/// Motas: v[0] cuántas, v[1..5] zona (0–1), v[5..8] color, v[8] y v[9] radio,
/// v[10] y v[11] subida en px/s, v[12] vaivén, v[13] viento en px/s, v[14]
/// vida en segundos, v[15] semilla. `a` dice dónde se ven.
pub const MOTES: u8 = 7;
/// Un brillo que recorre el mapa `p` de 0 a 1: a·v[0]; v[2] pasadas/s, v[1]
/// ancho; con color v[5..8] suma luz en vez de multiplicarla.
pub const SWEEP: u8 = 8;

impl Effect {
    /// `maps`: cuántos trae el archivo.
    pub fn valid(&self, maps: usize) -> bool {
        (FLOW..=SWEEP).contains(&self.kind)
            && [self.a, self.b, self.p]
                .iter()
                .all(|m| usize::from(*m) <= maps)
            && (self.a > 0 || self.kind == MOTES)
            && self.v.iter().all(|v| v.is_finite() && v.abs() <= 10_000.)
    }
}

/// Mapas de 8 bits, uno tras otro, todos de `width` × `height`.
#[derive(Clone, Default)]
pub struct Maps {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// `sen(2πx)`, con error menor del 0,1 %.
#[inline(always)]
fn wave(x: f32) -> f32 {
    let x = x - (x + 0.5).floor();
    let y = x * (8. - 16. * x.abs());
    y * (0.775 + 0.225 * y.abs())
}

#[inline(always)]
fn smooth(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

/// Cuánto se ve la primera de las dos copias de una corriente: cada una está
/// sola (nítida, y con una sola lectura) buena parte del tiempo.
#[inline(always)]
fn relay(phase: f32) -> f32 {
    ((1. - (2. * phase - 1.).abs()) * 2. - 0.5).clamp(0., 1.)
}

#[derive(Clone, Copy, Default)]
struct Mote {
    x: f32,
    y: f32,
    radius: f32,
    light: f32,
    color: [f32; 3],
}

/// Los valores de una fila de nodos.
#[derive(Default)]
struct Nodes {
    id: Option<usize>,
    gain: Vec<f32>,
    add: [Vec<f32>; 3],
    sway: [Vec<f32>; 2],
    flow: [Vec<f32>; 2],
    phase: Vec<f32>,
}

const MOVES: u8 = 1;
const FLOWS: u8 = 2;
const LIGHT: u8 = 4;
const ADDS: u8 = 8;

#[derive(Clone, Copy, Default)]
struct Info {
    flags: u8,
    every: u8,
}

/// Los planos de `still`, donde estén guardados.
pub type Planes = Box<dyn AsRef<[u8]>>;

pub struct Scene {
    effects: Vec<Effect>,
    maps: Maps,
    image: (usize, usize),
    gray: bool,
    noise: Box<[u8; NOISE * NOISE]>,
    time: f64,

    // De aquí abajo depende del tamaño de la ventana.
    width: usize,
    height: usize,
    cols: usize,
    planes: Option<Planes>,
    cover: Cover,
    ceiling: f32,
    /// Los mapas, en los nodos.
    grid: Vec<u8>,
    across: usize,
    down: usize,
    nodes: [Nodes; 3],
    info: Vec<Info>,
    motes: Vec<Mote>,
    /// Por fila de baldosas: las que tienen motas ahora y en el paso anterior.
    busy: Vec<[u128; 2]>,
}

impl Scene {
    /// `gray`: la imagen no tiene color.
    pub fn new(image: (usize, usize), gray: bool, maps: Maps, effects: Vec<Effect>) -> Scene {
        let tinted = |e: &Effect| {
            matches!(e.kind, GLOW | SMOKE | MOTES | SWEEP)
                && !(e.v[5] == e.v[6] && e.v[6] == e.v[7])
        };
        Scene {
            gray: gray && !effects.iter().any(tinted),
            effects,
            maps,
            image,
            noise: make_noise(),
            time: 0.,
            width: 0,
            height: 0,
            cols: 0,
            planes: None,
            cover: Cover::new((1, 1), (1, 1)),
            ceiling: 0.,
            grid: Vec::new(),
            across: 0,
            down: 0,
            nodes: Default::default(),
            info: Vec::new(),
            motes: Vec::new(),
            busy: Vec::new(),
        }
    }

    pub fn moves(&self) -> bool {
        !self.effects.is_empty()
    }

    /// La imagen ya preparada con `still::build` para esta ventana.
    pub fn set_still(&mut self, (w, h): (usize, usize), dim: u8, planes: Planes) {
        self.set_framed((w, h), dim, planes, crate::still::Framing::default());
    }

    pub fn set_framed(
        &mut self,
        (w, h): (usize, usize),
        dim: u8,
        planes: Planes,
        framing: crate::still::Framing,
    ) {
        let data = (*planes).as_ref();
        assert!(w > 1 && h > 1 && data.len() >= planes_len(w, h));
        (self.width, self.height) = (w, h);
        self.cols = w.div_ceil(TW);
        self.cover = Cover::framed(self.image, (w, h), framing);
        self.ceiling = ceiling(dim);
        let rows = h.div_ceil(TH);
        self.across = self.cols * (ACROSS - 1) + 1;
        self.down = rows * 2 + 1;
        self.place_maps();
        // Lo más claro de cada baldosa: el negro no se mueve.
        let mut top = vec![0u8; self.cols * rows];
        for y in 0..h {
            for (col, px) in data[y * w..][..w].chunks(TW).enumerate() {
                let t = &mut top[y / TH * self.cols + col];
                *t = px.iter().fold(*t, |a, b| a.max(*b));
            }
        }
        self.planes = Some(planes);
        self.info = (0..rows)
            .flat_map(|row| (0..self.cols).map(move |col| (col, row)))
            .map(|(col, row)| self.classify(col, row, &top))
            .collect();
        self.busy = vec![[0; 2]; rows];
        self.set_time(self.time);
    }

    /// Suelta la imagen; la escena sigue por donde iba.
    pub fn clear_still(&mut self) {
        self.planes = None;
        self.info = Vec::new();
        self.busy = Vec::new();
        self.grid = Vec::new();
        self.nodes = Default::default();
    }

    pub fn ready_for(&self, w: usize, h: usize) -> bool {
        self.planes.is_some() && (self.width, self.height) == (w, h)
    }

    pub fn time(&self) -> f64 {
        self.time
    }

    pub fn set_time(&mut self, time: f64) {
        self.time = time;
        for n in &mut self.nodes {
            n.id = None;
        }
        self.scatter();
    }

    /// Píxeles de ventana por cada uno de una imagen de 1080 de alto.
    fn unit(&self) -> f32 {
        self.image.1 as f32 * self.cover.scale / 1080.
    }

    /// Posición de un píxel de la ventana en la imagen, de 0 a 1.
    fn place(&self, x: f32, y: f32) -> (f32, f32) {
        let c = self.cover;
        (
            (x - c.x) / (self.image.0 as f32 * c.scale),
            (y - c.y) / (self.image.1 as f32 * c.scale),
        )
    }

    /// Lleva los mapas a los nodos de esta ventana.
    fn place_maps(&mut self) {
        let Maps { width, height, .. } = self.maps;
        let count = self
            .maps
            .data
            .len()
            .checked_div(width * height)
            .unwrap_or(0);
        let mut grid = Vec::with_capacity(count * self.across * self.down);
        for m in 0..count {
            // Un mapa de fase da la vuelta de 255 a 0.
            let turn = self.effects.iter().any(|e| usize::from(e.p) == m + 1);
            let map = &self.maps.data[m * width * height..][..width * height];
            for j in 0..self.down {
                for i in 0..self.across {
                    let (u, v) = self.place((i * NX) as f32, (j * NY) as f32);
                    let fx = (u * width as f32 - 0.5).clamp(0., width as f32 - 1.);
                    let fy = (v * height as f32 - 0.5).clamp(0., height as f32 - 1.);
                    let (x, y) = (fx as usize, fy as usize);
                    let (x1, y1) = ((x + 1).min(width - 1), (y + 1).min(height - 1));
                    let (fx, fy) = (fx - x as f32, fy - y as f32);
                    let a = f32::from(map[y * width + x]);
                    // Cada vecino, por el camino corto si es una fase.
                    let near = |v: u8| {
                        let d = f32::from(v) - a;
                        a + if turn && d > 128. {
                            d - 256.
                        } else if turn && d < -128. {
                            d + 256.
                        } else {
                            d
                        }
                    };
                    let up = a + (near(map[y * width + x1]) - a) * fx;
                    let low = near(map[y1 * width + x]);
                    let down = low + (near(map[y1 * width + x1]) - low) * fx;
                    let v = (up + (down - up) * fy + 0.5).floor() as i32;
                    grid.push(if turn {
                        v.rem_euclid(256)
                    } else {
                        v.clamp(0, 255)
                    } as u8);
                }
            }
        }
        self.grid = grid;
    }

    fn map(&self, m: u8, row: usize) -> &[u8] {
        let at = ((usize::from(m) - 1) * self.down + row) * self.across;
        &self.grid[at..][..self.across]
    }

    /// Qué le pasa a una baldosa y cada cuánto hace falta pintarla para que
    /// cada paso mueva menos de medio píxel o nivel y medio de luz.
    fn classify(&self, col: usize, row: usize, top: &[u8]) -> Info {
        let rows = top.len() / self.cols;
        let light = (row.saturating_sub(1)..(row + 2).min(rows))
            .flat_map(|r| (col.saturating_sub(1)..(col + 2).min(self.cols)).map(move |c| (c, r)))
            .map(|(c, r)| top[r * self.cols + c])
            .max()
            .unwrap_or(0);
        let lit = f32::from(light) / 255. * self.ceiling;
        let unit = self.unit();
        let peak = |m: u8, middle: i32| {
            if m == 0 {
                return 0.;
            }
            let mut best = 0;
            for j in row * 2..=row * 2 + 2 {
                for v in &self.map(m, j)[col * (ACROSS - 1)..][..ACROSS] {
                    best = best.max((i32::from(*v) - middle).abs());
                }
            }
            best as f32 / (255 - middle) as f32
        };
        let (mut flags, mut speed, mut change) = (0, 0f32, 0f32);
        for e in self.effects.iter().filter(|e| e.kind != MOTES) {
            let v = &e.v;
            if e.kind == FLOW {
                let most = peak(e.a, 128).max(peak(e.b, 128));
                if most > 0.01 && light > 2 {
                    flags |= FLOWS;
                    speed += most * (v[0] * v[1]).abs() * unit;
                }
                continue;
            }
            let most = peak(e.a, 0);
            if most < 0.01 {
                continue;
            }
            let color = v[5].max(v[6]).max(v[7]);
            let turn = std::f32::consts::TAU * v[2].abs();
            let pace = v[2].abs() + v[3].abs();
            match e.kind {
                SWAY if light > 2 => {
                    flags |= MOVES;
                    speed += most * v[0].abs().max(v[1].abs()) * unit * turn;
                }
                GLOW => {
                    flags |= ADDS;
                    change += most * v[0].abs() * turn * color;
                }
                SMOKE => {
                    flags |= ADDS;
                    change += most * v[0].abs() * color * 4. * pace;
                }
                SWEEP if color != 0. => {
                    flags |= ADDS;
                    change += 60.;
                }
                SWEEP if light > 2 => {
                    flags |= LIGHT;
                    change += 60.;
                }
                PULSE if light > 2 => {
                    flags |= LIGHT;
                    change += most * v[0].abs() * turn * lit;
                }
                DRIFT if light > 2 => {
                    flags |= LIGHT;
                    change += most * v[0].abs() * 3. * pace * lit;
                }
                _ => {}
            }
        }
        let every = if flags == 0 {
            0
        } else {
            let pixels = 30. / speed.max(0.01);
            let levels = 90. / change.max(0.01);
            pixels.min(levels).clamp(1., 4.) as u8
        };
        Info { flags, every }
    }

    /// Coloca las motas de este momento.
    fn scatter(&mut self) {
        let mut motes = std::mem::take(&mut self.motes);
        motes.clear();
        if self.planes.is_some() {
            for e in self.effects.iter().filter(|e| e.kind == MOTES) {
                self.scatter_one(e, &mut motes);
            }
        }
        self.motes = motes;
        for b in &mut self.busy {
            *b = [0, b[0]];
        }
        for m in &self.motes {
            if m.x + m.radius < 0. || m.y + m.radius < 0. {
                continue;
            }
            let cell = |v: f32, size: usize| (v.max(0.) / size as f32) as usize;
            let (c0, c1) = (cell(m.x - m.radius, TW), cell(m.x + m.radius, TW));
            for r in cell(m.y - m.radius, TH)..=cell(m.y + m.radius, TH) {
                if let Some(b) = self.busy.get_mut(r) {
                    for c in c0..=c1.min(127) {
                        b[0] |= 1 << c;
                    }
                }
            }
        }
    }

    fn scatter_one(&self, e: &Effect, motes: &mut Vec<Mote>) {
        let v = &e.v;
        let unit = self.unit();
        let c = self.cover;
        let (iw, ih) = (self.image.0 as f32 * c.scale, self.image.1 as f32 * c.scale);
        let mut seed = (v[15] as i32 as u32).wrapping_mul(0x9e37_79b9) | 1;
        let mut rand = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        for _ in 0..(v[0].max(0.) as usize).min(MAX_MOTES) {
            let r: [f32; 8] = std::array::from_fn(|_| rand());
            let life = v[14].max(0.5) * (0.7 + 0.6 * r[0]);
            let age = self.time / f64::from(life) + f64::from(r[1]);
            let (turn, age) = (age.floor(), age.fract() as f32);
            // Cada vida empieza en otro sitio.
            let hop = |k: f64, r: f32| (f64::from(r) + turn * k).fract() as f32;
            let near = r[4] * r[4];
            let u = v[1] + (v[3] - v[1]) * hop(0.618_034, r[2]);
            let w = v[2] + (v[4] - v[2]) * hop(0.754_878, r[3]);
            let seconds = (age - 0.5) * life;
            let rise = v[10] + (v[11] - v[10]) * r[5];
            let sway = v[12] * wave(age * (1. + r[6]) + r[7]);
            let x = u * iw + c.x + unit * (v[13] * seconds + sway);
            let y = w * ih + c.y - unit * rise * seconds;
            let fade = smooth(age * 5.) * smooth((1. - age) * 3.);
            let mut light = fade * (0.45 + 0.55 * r[5]) * (0.8 + 0.2 * wave(age * 7. + r[0]));
            if e.a > 0 {
                let i = (x / NX as f32 + 0.5).clamp(0., self.across as f32 - 1.);
                let j = (y / NY as f32 + 0.5).clamp(0., self.down as f32 - 1.);
                light *= f32::from(self.map(e.a, j as usize)[i as usize]) / 255.;
            }
            if light > 0.01 {
                motes.push(Mote {
                    x,
                    y,
                    radius: ((v[8] + (v[9] - v[8]) * near) * unit).clamp(1.2, 60.),
                    light: light * 64. * self.ceiling / 76.,
                    color: [v[5], v[6], v[7]],
                });
            }
        }
    }

    /// Los valores de la fila de nodos `j`, si no están ya.
    fn evaluate(&mut self, j: usize) {
        if self.nodes[j % 3].id == Some(j) {
            return;
        }
        let mut n = std::mem::take(&mut self.nodes[j % 3]);
        n.id = Some(j);
        for v in [&mut n.gain, &mut n.phase]
            .into_iter()
            .chain(&mut n.add)
            .chain(&mut n.sway)
            .chain(&mut n.flow)
        {
            v.clear();
            v.resize(self.across, 0.);
        }
        #[cfg(target_arch = "x86_64")]
        if fast_cpu() {
            // SAFETY: acaba de comprobarse que la CPU tiene lo que pide.
            unsafe { self.evaluate_avx2(j, &mut n) };
            self.nodes[j % 3] = n;
            return;
        }
        self.evaluate_impl(j, &mut n);
        self.nodes[j % 3] = n;
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    fn evaluate_avx2(&self, j: usize, n: &mut Nodes) {
        self.evaluate_impl(j, n);
    }

    #[inline(always)]
    fn evaluate_impl(&self, j: usize, n: &mut Nodes) {
        let unit = self.unit();
        // Posición de los nodos en altos de imagen: las manchas son redondas.
        let tall = self.image.1 as f32 * self.cover.scale;
        let x0 = -self.cover.x / tall;
        let y = ((j * NY) as f32 - self.cover.y) / tall;
        let dx = NX as f32 / tall;
        // La luz que se suma se oscurece como la imagen.
        let shade = self.ceiling / 76.;
        let full = 1. / 255.;
        let turn = |f: f32| (self.time * f64::from(f)).fract() as f32;
        for e in self.effects.iter().filter(|e| e.kind != MOTES) {
            let v = &e.v;
            let a = self.map(e.a, j);
            if e.kind != FLOW && a.iter().all(|v| *v == 0) {
                continue;
            }
            let color = [v[5] * shade, v[6] * shade, v[7] * shade];
            let phase = (e.p > 0).then(|| self.map(e.p, j));
            let (time, spread) = (turn(v[2]), v[4] / 256.);
            match e.kind {
                FLOW => {
                    let time = turn(v[1]);
                    let half = |v: u8| (f32::from(v) - 128.) / 127.;
                    for (o, a) in n.flow[0].iter_mut().zip(a) {
                        *o = half(*a) * v[0] * unit;
                    }
                    if e.b > 0 {
                        for (o, b) in n.flow[1].iter_mut().zip(self.map(e.b, j)) {
                            *o = half(*b) * v[0] * unit;
                        }
                    }
                    // Cada zona se releva en otro momento: sin un latido.
                    for (i, o) in n.phase.iter_mut().enumerate() {
                        *o = time + 0.6 * self.noise((x0 + dx * i as f32) * 1.5, y * 1.5);
                    }
                }
                SWAY => {
                    let [sx, sy] = &mut n.sway;
                    for i in 0..self.across {
                        let m = f32::from(a[i]) * full * unit;
                        let p = phase.map_or(0., |p| f32::from(p[i]) * spread) + time;
                        sx[i] += m * v[0] * wave(p);
                        sy[i] += m * v[1] * wave(p + v[3]);
                    }
                }
                PULSE => {
                    for i in 0..self.across {
                        let p = phase.map_or(0., |p| f32::from(p[i]) * spread) + time + v[3];
                        n.gain[i] += f32::from(a[i]) * full * v[0] * wave(p);
                    }
                }
                GLOW => {
                    for i in 0..self.across {
                        let p = phase.map_or(0., |p| f32::from(p[i]) * spread) + time + v[3];
                        let light = f32::from(a[i]) * full * (1. + v[0] * wave(p));
                        for (add, c) in n.add.iter_mut().zip(color) {
                            add[i] += light * c;
                        }
                    }
                }
                SWEEP => {
                    let at = time * 1.5 - 0.25;
                    for i in 0..self.across {
                        let p = phase.map_or(0., |p| f32::from(p[i]) * full);
                        let d = (p - at) / v[1].max(0.01);
                        let k = (1. - d * d).max(0.);
                        let light = k * k * f32::from(a[i]) * full * v[0];
                        if color == [0.; 3] {
                            n.gain[i] += light;
                            continue;
                        }
                        for (add, c) in n.add.iter_mut().zip(color) {
                            add[i] += light * c;
                        }
                    }
                }
                _ => {
                    // El ruido se repite cada `NOISE / 8` manchas.
                    let far = |k: f64, f: f32| {
                        (self.time * f64::from(f) * k).rem_euclid((NOISE / 8) as f64) as f32
                    };
                    for (i, m) in a.iter().enumerate() {
                        if *m == 0 {
                            continue;
                        }
                        let m = f32::from(*m) * full * v[0];
                        let (x, y) = ((x0 + dx * i as f32) * v[1], y * v[1]);
                        if e.kind == DRIFT {
                            let s = self.noise(x - far(1., v[2]), y - far(1., v[3]))
                                + self.noise(
                                    x * 0.7 + far(1., v[3]) + 5.,
                                    y * 0.7 - far(1., v[2]) + 9.,
                                );
                            n.gain[i] += m * (s - 1.) * 2.;
                            continue;
                        }
                        // Humo: un ruido cuya lectura retuercen otros dos.
                        let w = self.noise(x * 0.5 - far(0.6, v[2]) + 7., y * 0.5 - far(0.6, v[3]));
                        let z = self.noise(x * 0.5 + far(0.5, v[2]), y * 0.5 - far(0.5, v[3]) + 3.);
                        let s =
                            0.72 * self.noise(
                                x - far(1., v[2]) + v[4] * (w - 0.5),
                                y - far(1., v[3]) + v[4] * (z - 0.5),
                            ) + 0.28
                                * self.noise(
                                    x * 2.3 - far(1.4, v[2]) + v[4] * w,
                                    y * 2.3 - far(1.5, v[3]) + v[4] * z,
                                );
                        let light = m * smooth((s - v[8]) / v[9].max(0.02));
                        for (add, c) in n.add.iter_mut().zip(color) {
                            add[i] += light * c;
                        }
                    }
                }
            }
        }
    }

    /// Ruido suave de 0 a 1; 1 de distancia es una mancha.
    #[inline(always)]
    fn noise(&self, x: f32, y: f32) -> f32 {
        let (x, y) = (x * 8., y * 8.);
        let (fx, fy) = (x.floor(), y.floor());
        let (ix, iy) = (fx as i32 as usize, fy as i32 as usize);
        let (fx, fy) = (x - fx, y - fy);
        let at = |x: usize, y: usize| f32::from(self.noise[(y % NOISE) * NOISE + x % NOISE]);
        let (x1, y1) = (ix.wrapping_add(1), iy.wrapping_add(1));
        let up = at(ix, iy) + (at(x1, iy) - at(ix, iy)) * fx;
        let down = at(ix, y1) + (at(x1, y1) - at(ix, y1)) * fx;
        (up + (down - up) * fy) / 255.
    }

    /// Como `tile_slow`, de 16 en 16 píxeles: entre dos nodos todo es una
    /// recta, así que basta su comienzo y su paso.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    fn tile_avx2(&self, col: usize, row: usize, out: &mut Block) {
        use std::arch::x86_64::*;
        let Some(planes) = &self.planes else {
            return;
        };
        let pic = Picture {
            data: (**planes).as_ref(),
            width: self.width,
            height: self.height,
            gray: self.gray,
        };
        let eye = Eye::new(&pic);
        let flags = self.info[row * self.cols + col].flags;
        let channels = if self.gray { 1 } else { 3 };
        let base = self.ceiling / 255. * 16384.;
        let plain = _mm256_set1_epi16(base as i16);
        let cap = _mm256_set1_epi16((self.ceiling * 64.) as i16);
        let (zero, full) = (_mm256_setzero_si256(), _mm256_set1_epi16(16320));
        let first = col * (ACROSS - 1);
        for (j, line) in out.0.iter_mut().enumerate() {
            let y = row * TH + j;
            let at = row * 2 + j / NY;
            let (a, b) = (&self.nodes[at % 3], &self.nodes[(at + 1) % 3]);
            let fy = (j % NY) as f32 / NY as f32;
            for k in 0..ACROSS - 1 {
                let n = first + k;
                let x = col * TW + k * NX;
                let node = |a: &[f32], b: &[f32], i: usize| a[i] + (b[i] - a[i]) * fy;
                let slope = |a: &[f32], b: &[f32]| {
                    let from = node(a, b, n);
                    (from, (node(a, b, n + 1) - from) / NX as f32)
                };
                let (luma, [cb, cr]) = if flags & (MOVES | FLOWS) == 0 {
                    eye.still(x, y.min(self.height - 1))
                } else {
                    let (sx, dx) = slope(&a.sway[0], &b.sway[0]);
                    let (sy, dy) = slope(&a.sway[1], &b.sway[1]);
                    let (px, dx) = (x as f32 - sx, 1. - dx);
                    let (py, dy) = (y as f32 - sy, -dy);
                    if flags & FLOWS == 0 {
                        eye.look(ramp(px, dx), ramp(py, dy))
                    } else {
                        let (vx, dvx) = slope(&a.flow[0], &b.flow[0]);
                        let (vy, dvy) = slope(&a.flow[1], &b.flow[1]);
                        let (p, dp) = slope(&a.phase, &b.phase);
                        let (px, py) = (ramp(px, dx), ramp(py, dy));
                        let (vx, vy) = (ramp(vx, dvx), ramp(vy, dvy));
                        let phase = ramp(p, dp);
                        let half = _mm256_set1_ps(0.5);
                        // Dos copias que avanzan; cada una vuelve a empezar
                        // cuando solo se ve la otra.
                        let one = phase.map(|p| _mm256_sub_ps(p, _mm256_floor_ps(p)));
                        let two = one.map(|p| {
                            let p = _mm256_add_ps(p, half);
                            _mm256_sub_ps(p, _mm256_floor_ps(p))
                        });
                        let copy = |phase: [__m256; 2]| {
                            let go = |p: [__m256; 2], v: [__m256; 2]| {
                                [0, 1].map(|i| {
                                    _mm256_fnmadd_ps(v[i], _mm256_sub_ps(phase[i], half), p[i])
                                })
                            };
                            eye.look(go(px, vx), go(py, vy))
                        };
                        let ends = [p, p + dp * 15.].map(|p| relay(p - p.floor()));
                        // La fase apenas cambia en 16 píxeles: si los dos
                        // extremos ven una sola copia, los demás también.
                        if ends == [1., 1.] {
                            copy(one)
                        } else if ends == [0., 0.] {
                            copy(two)
                        } else {
                            let weight = one.map(|p| {
                                let far = _mm256_sub_ps(_mm256_add_ps(p, p), _mm256_set1_ps(1.));
                                let far = _mm256_andnot_ps(_mm256_set1_ps(-0.), far);
                                let w =
                                    _mm256_fnmadd_ps(far, _mm256_set1_ps(2.), _mm256_set1_ps(1.5));
                                let w = _mm256_max_ps(_mm256_setzero_ps(), w);
                                let w = _mm256_min_ps(_mm256_set1_ps(1.), w);
                                _mm256_cvttps_epi32(_mm256_mul_ps(w, _mm256_set1_ps(32767.)))
                            });
                            let weight = join(weight[0], weight[1]);
                            let ((l0, c0), (l1, c1)) = (copy(one), copy(two));
                            let mix = |a, b| {
                                let d = _mm256_sub_epi16(
                                    _mm256_srai_epi16::<1>(a),
                                    _mm256_srai_epi16::<1>(b),
                                );
                                let part = _mm256_mulhi_epi16(d, weight);
                                _mm256_adds_epi16(b, _mm256_slli_epi16::<2>(part))
                            };
                            (mix(l0, l1), [mix(c0[0], c1[0]), mix(c0[1], c1[1])])
                        }
                    }
                };
                let gain = if flags & LIGHT == 0 {
                    plain
                } else {
                    let (from, step) = slope(&a.gain, &b.gain);
                    let [l, h] =
                        ramp((1. + from) * base, step * base).map(|v| _mm256_cvttps_epi32(v));
                    _mm256_permute4x64_epi64::<0b1101_1000>(_mm256_packus_epi32(l, h))
                };
                let part = |c, k: i16| _mm256_mulhi_epi16(c, _mm256_set1_epi16(k));
                for (c, px) in line.iter_mut().enumerate().take(channels) {
                    let v = match c {
                        _ if self.gray => luma,
                        0 => _mm256_adds_epi16(luma, part(cr, 22970)),
                        1 => _mm256_subs_epi16(
                            _mm256_subs_epi16(luma, part(cr, 11700)),
                            part(cb, 5638),
                        ),
                        _ => _mm256_adds_epi16(luma, part(cb, 29032)),
                    };
                    let v = _mm256_min_epi16(_mm256_max_epi16(v, zero), full);
                    let mut v = _mm256_mulhi_epu16(_mm256_slli_epi16::<2>(v), gain);
                    if flags & ADDS != 0 {
                        let (from, step) = slope(&a.add[c], &b.add[c]);
                        let [l, h] = ramp(from * 64., step * 64.).map(|v| _mm256_cvttps_epi32(v));
                        let add =
                            _mm256_permute4x64_epi64::<0b1101_1000>(_mm256_packus_epi32(l, h));
                        v = _mm256_adds_epu16(v, add);
                    }
                    let v = _mm256_min_epu16(v, cap);
                    let to = &mut px[k * NX..][..NX];
                    // SAFETY: `to` son 16 números de 16 bits.
                    unsafe { _mm256_storeu_si256(to.as_mut_ptr().cast(), v) };
                }
            }
            if self.gray {
                line[1] = line[0];
                line[2] = line[0];
            }
        }
    }

    fn tile_slow(&self, col: usize, row: usize, out: &mut Block) {
        let Some(planes) = &self.planes else {
            out.0 = [[[0; TW]; 3]; TH];
            return;
        };
        let pic = Picture {
            data: (**planes).as_ref(),
            width: self.width,
            height: self.height,
            gray: self.gray,
        };
        let flags = self.info[row * self.cols + col].flags;
        let left = (col * TW) as f32;
        let base = self.ceiling / 255. * 16384.;
        let cap = (self.ceiling * 64.) as u16;
        let first = col * (ACROSS - 1);
        for (j, line) in out.0.iter_mut().enumerate() {
            let y = row * TH + j;
            let at = row * 2 + j / NY;
            let (a, b) = (&self.nodes[at % 3], &self.nodes[(at + 1) % 3]);
            let fy = (j % NY) as f32 / NY as f32;
            // Interpola un valor de los nodos en los 64 píxeles de la fila.
            let spread = |a: &[f32], b: &[f32]| {
                let mut out = [0f32; TW];
                let node = |i: usize| a[first + i] + (b[first + i] - a[first + i]) * fy;
                for (i, px) in out.as_chunks_mut::<NX>().0.iter_mut().enumerate() {
                    let (from, to) = (node(i), node(i + 1));
                    let step = (to - from) / NX as f32;
                    for (k, v) in px.iter_mut().enumerate() {
                        *v = from + step * k as f32;
                    }
                }
                out
            };
            let mut luma = [0i16; TW];
            let mut chroma = [[0i16; TW]; 2];
            if flags & (MOVES | FLOWS) == 0 {
                pic.row(col * TW, y.min(self.height - 1), &mut luma, &mut chroma);
            } else {
                let mut p = [[0f32; TW]; 2];
                if flags & MOVES != 0 {
                    p = [
                        spread(&a.sway[0], &b.sway[0]),
                        spread(&a.sway[1], &b.sway[1]),
                    ];
                }
                for x in 0..TW {
                    p[0][x] = left + x as f32 - p[0][x];
                    p[1][x] = y as f32 - p[1][x];
                }
                if flags & FLOWS == 0 {
                    fetch_slow(&pic, &p, &mut luma, &mut chroma);
                } else {
                    let vx = spread(&a.flow[0], &b.flow[0]);
                    let vy = spread(&a.flow[1], &b.flow[1]);
                    let phase = spread(&a.phase, &b.phase);
                    let mut weight = [0i16; TW];
                    let mut q = [[0f32; TW]; 2];
                    for x in 0..TW {
                        // Dos copias que avanzan; cada una vuelve a empezar
                        // cuando solo se ve la otra.
                        let one = phase[x] - phase[x].floor();
                        let two = one + 0.5 - (one + 0.5).floor();
                        weight[x] = (relay(one) * 32767.) as i32 as i16;
                        q[0][x] = p[0][x] - vx[x] * (two - 0.5);
                        q[1][x] = p[1][x] - vy[x] * (two - 0.5);
                        p[0][x] -= vx[x] * (one - 0.5);
                        p[1][x] -= vy[x] * (one - 0.5);
                    }
                    let mut luma1 = [0i16; TW];
                    let mut chroma1 = [[0i16; TW]; 2];
                    fetch_slow(&pic, &p, &mut luma, &mut chroma);
                    fetch_slow(&pic, &q, &mut luma1, &mut chroma1);
                    mix(&mut luma, &luma1, &weight);
                    if !self.gray {
                        mix(&mut chroma[0], &chroma1[0], &weight);
                        mix(&mut chroma[1], &chroma1[1], &weight);
                    }
                }
            }
            let channels = if self.gray { 1 } else { 3 };
            if self.gray {
                for x in 0..TW {
                    line[0][x] = luma[x].clamp(0, 16320) as u16;
                }
            } else {
                to_rgb(&luma, &chroma, line);
            }
            let mut gain = [base as u16; TW];
            if flags & LIGHT != 0 {
                let g = spread(&a.gain, &b.gain);
                for x in 0..TW {
                    gain[x] = ((1. + g[x]) * base).clamp(0., 65535.) as i32 as u16;
                }
            }
            for (c, px) in line.iter_mut().enumerate().take(channels) {
                for x in 0..TW {
                    px[x] = ((u32::from(px[x] << 2) * u32::from(gain[x])) >> 16) as u16;
                }
                if flags & ADDS != 0 {
                    let add = spread(&a.add[c], &b.add[c]);
                    for x in 0..TW {
                        px[x] = px[x].saturating_add((add[x] * 64.).clamp(0., 16320.) as u16);
                    }
                }
                for v in px.iter_mut() {
                    *v = (*v).min(cap);
                }
            }
            if self.gray {
                line[1] = line[0];
                line[2] = line[0];
            }
        }
    }

    fn draw_motes(&self, col: usize, row: usize, out: &mut Block) {
        let cap = (self.ceiling * 64.) as u16;
        let (left, up) = ((col * TW) as f32, (row * TH) as f32);
        for m in &self.motes {
            let (x, y, r) = (m.x - left, m.y - up, m.radius);
            if x + r < 0. || x - r >= TW as f32 || y + r < 0. || y - r >= TH as f32 {
                continue;
            }
            let span = |v: f32, len: usize| {
                ((v - r).ceil().max(0.) as usize)..((v + r).floor() as usize + 1).min(len)
            };
            let scale = 1. / (r * r);
            for j in span(y, TH) {
                let dy = (j as f32 - y) * (j as f32 - y);
                for i in span(x, TW) {
                    let d = ((i as f32 - x) * (i as f32 - x) + dy) * scale;
                    if d < 1. {
                        // Un centro vivo y un halo que se apaga sin borde.
                        let k = (1. - d) * (1. - d);
                        let light = m.light * (0.35 * k + 0.65 * k * k * k);
                        for c in 0..3 {
                            let v = &mut out.0[j][c][i];
                            *v = v.saturating_add((light * m.color[c]) as u16).min(cap);
                        }
                    }
                }
            }
        }
    }
}

impl Source for Scene {
    fn every(&self, col: usize, row: usize) -> u32 {
        let Some(info) = self.info.get(row * self.cols + col) else {
            return 0;
        };
        let [now, before] = self.busy[row];
        if (now | before) & (1u128 << col.min(127)) != 0 {
            return 1;
        }
        info.every.into()
    }

    fn tile(&mut self, col: usize, row: usize, out: &mut Block) {
        // Slint pinta un tamaño nuevo antes de que su imagen esté lista.
        if self.planes.is_none() || self.info.len() <= row * self.cols + col || col >= self.cols {
            out.0 = [[[0; TW]; 3]; TH];
            return;
        }
        for j in row * 2..=row * 2 + 2 {
            self.evaluate(j);
        }
        #[cfg(target_arch = "x86_64")]
        if fast_cpu() {
            // SAFETY: acaba de comprobarse que la CPU tiene lo que pide.
            unsafe { self.tile_avx2(col, row, out) };
        } else {
            self.tile_slow(col, row, out);
        }
        #[cfg(not(target_arch = "x86_64"))]
        self.tile_slow(col, row, out);
        if self.busy[row][0] & (1u128 << col.min(127)) != 0 {
            self.draw_motes(col, row, out);
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn fast_cpu() -> bool {
    std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma")
}

/// `b` hacia `a` según el peso (32767 = todo `a`).
#[inline(always)]
fn mix(a: &mut [i16; TW], b: &[i16; TW], weight: &[i16; TW]) {
    for x in 0..TW {
        // A la mitad: la diferencia de dos colores opuestos cabe.
        let d = (a[x] >> 1) - (b[x] >> 1);
        let part = ((i32::from(d) * i32::from(weight[x])) >> 16) as i16;
        a[x] = b[x].saturating_add(part << 2);
    }
}

#[inline(always)]
fn to_rgb(luma: &[i16; TW], [cb, cr]: &[[i16; TW]; 2], out: &mut [[u16; TW]; 3]) {
    let part = |c: i16, k: i32| ((i32::from(c) * k) >> 16) as i16;
    for x in 0..TW {
        let l = luma[x];
        out[0][x] = (l + part(cr[x], 22970)).clamp(0, 16320) as u16;
        out[1][x] = (l - part(cr[x], 11700) - part(cb[x], 5638)).clamp(0, 16320) as u16;
        out[2][x] = (l + part(cb[x], 29032)).clamp(0, 16320) as u16;
    }
}

struct Picture<'a> {
    data: &'a [u8],
    width: usize,
    height: usize,
    gray: bool,
}

impl Picture<'_> {
    /// 64 píxeles seguidos, sin mover.
    #[inline(always)]
    fn row(&self, x: usize, y: usize, luma: &mut [i16; TW], chroma: &mut [[i16; TW]; 2]) {
        let w = self.width;
        let line = &self.data[y * w + x..(y + 1) * w];
        let n = line.len().min(TW);
        for (o, v) in luma.iter_mut().zip(&line[..n]) {
            *o = i16::from(*v) << 6;
        }
        let edge = luma[n - 1];
        luma[n..].fill(edge);
        if self.gray {
            return;
        }
        let stride = chroma_stride(w);
        let line = &self.data[w * self.height + y / 2 * stride..][x..stride];
        for (i, uv) in line.as_chunks::<2>().0.iter().enumerate().take(TW / 2) {
            for c in 0..2 {
                let v = signed(uv[c]);
                chroma[c][i * 2] = v;
                chroma[c][i * 2 + 1] = v;
            }
        }
        let n = n.next_multiple_of(2);
        for c in chroma {
            let edge = c[n - 1];
            c[n..].fill(edge);
        }
    }
}

/// Un color de 0 a 255 centrado en 128, al byte alto de un `i16`.
#[inline(always)]
fn signed(v: u8) -> i16 {
    (u16::from(v ^ 0x80) << 8) as i16
}

/// Lee 64 píxeles en posiciones cualesquiera: luz con filtro bilineal (1/64
/// de píxel) y color al más cercano.
fn fetch_slow(
    p: &Picture,
    [xs, ys]: &[[f32; TW]; 2],
    luma: &mut [i16; TW],
    chroma: &mut [[i16; TW]; 2],
) {
    let (w, h) = (p.width, p.height);
    let stride = chroma_stride(w);
    let fixed = |v: f32, len: usize| (v * 64.).clamp(0., (len * 64 - 65) as f32) as usize;
    for i in 0..TW {
        let (x, y) = (fixed(xs[i], w), fixed(ys[i], h));
        let (fx, fy) = ((x & 63) as i32, (y & 63) as i32);
        let (x, y) = (x >> 6, y >> 6);
        let at = |x: usize, y: usize| i32::from(p.data[y * w + x]);
        let up = at(x, y) * (64 - fx) + at(x + 1, y) * fx;
        let down = at(x, y + 1) * (64 - fx) + at(x + 1, y + 1) * fx;
        luma[i] = ((up * (64 - fy) + down * fy) >> 6) as i16;
        if !p.gray {
            // Uno por cada dos píxeles, como en la imagen.
            let (x, y) = (fixed(xs[i & !1], w) >> 6, fixed(ys[i & !1], h) >> 6);
            let uv = &p.data[w * h + y / 2 * stride + (x & !1)..][..2];
            chroma[0][i] = signed(uv[0]);
            chroma[1][i] = signed(uv[1]);
        }
    }
}

#[cfg(target_arch = "x86_64")]
use fast::{Eye, join, ramp};

/// Las lecturas de la imagen de `tile_avx2`.
#[cfg(target_arch = "x86_64")]
mod fast {
    use super::{Picture, chroma_stride, planes_len};
    use std::arch::x86_64::*;

    /// 16 valores en línea recta.
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    pub fn ramp(from: f32, step: f32) -> [__m256; 2] {
        let k = _mm256_setr_ps(0., 1., 2., 3., 4., 5., 6., 7.);
        let step = _mm256_set1_ps(step);
        let low = _mm256_fmadd_ps(step, k, _mm256_set1_ps(from));
        [low, _mm256_fmadd_ps(step, _mm256_set1_ps(8.), low)]
    }

    /// Dos de 32 bits a uno de 16, en orden.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub fn join(a: __m256i, b: __m256i) -> __m256i {
        _mm256_permute4x64_epi64::<0b1101_1000>(_mm256_packs_epi32(a, b))
    }

    pub struct Eye<'a> {
        luma: &'a [u8],
        width: usize,
        /// Dónde empieza el color y lo que mide cada fila suya.
        chroma: usize,
        stride: usize,
        gray: bool,
        top_x: f32,
        top_y: f32,
    }

    impl<'a> Eye<'a> {
        pub fn new(p: &Picture<'a>) -> Eye<'a> {
            let (w, h) = (p.width, p.height);
            // Con esto, ninguna lectura de abajo sale de los planos: `x`
            // puede pasarse del ancho menos de una baldosa y `planes_len`
            // deja 64 bytes tras el último dato.
            assert!(w > 1 && h > 1 && p.data.len() >= planes_len(w, h) && p.data.len() < 1 << 30);
            Eye {
                luma: p.data,
                width: w,
                chroma: w * h,
                stride: chroma_stride(w),
                gray: p.gray,
                top_x: (w * 64 - 65) as f32,
                top_y: (h * 64 - 65) as f32,
            }
        }

        /// 16 píxeles seguidos, sin mover. `x` es múltiplo de 16.
        #[inline]
        #[target_feature(enable = "avx2")]
        pub fn still(&self, x: usize, y: usize) -> (__m256i, [__m256i; 2]) {
            let sixteen = |at: usize| {
                let px = &self.luma[at..][..16];
                // SAFETY: `px` son 16 bytes.
                unsafe { _mm_loadu_si128(px.as_ptr().cast()) }
            };
            let l = _mm256_slli_epi16::<6>(_mm256_cvtepu8_epi16(sixteen(y * self.width + x)));
            if self.gray {
                return (l, [_mm256_setzero_si256(); 2]);
            }
            let uv = sixteen(self.chroma + y / 2 * self.stride + x);
            let uv = _mm_xor_si128(uv, _mm_set1_epi8(-128));
            let uv = _mm256_permute4x64_epi64::<0b0101_0000>(_mm256_castsi128_si256(uv));
            // Cada color, al byte alto de sus dos píxeles.
            let spread = |c: i8| {
                let z = -1;
                #[rustfmt::skip]
                let m = _mm256_setr_epi8(
                    z, c, z, c, z, 2 + c, z, 2 + c, z, 4 + c, z, 4 + c, z, 6 + c, z, 6 + c,
                    z, c, z, c, z, 2 + c, z, 2 + c, z, 4 + c, z, 4 + c, z, 6 + c, z, 6 + c,
                );
                _mm256_shuffle_epi8(uv, m)
            };
            (l, [spread(0), spread(1)])
        }

        /// 16 píxeles en posiciones cualesquiera: luz con filtro bilineal
        /// (1/64 de píxel) y color al más cercano, uno por cada dos.
        #[inline]
        #[target_feature(enable = "avx2,fma")]
        pub fn look(&self, xs: [__m256; 2], ys: [__m256; 2]) -> (__m256i, [__m256i; 2]) {
            let (one, low6) = (_mm256_set1_epi32(1), _mm256_set1_epi32(63));
            let c64 = _mm256_set1_epi32(64);
            let width = _mm256_set1_epi32(self.width as i32);
            // `max` y `min` también quitan los NaN.
            let clip = |v: __m256, top: f32| {
                let v = _mm256_mul_ps(v, _mm256_set1_ps(64.));
                let v = _mm256_min_ps(_mm256_max_ps(v, _mm256_setzero_ps()), _mm256_set1_ps(top));
                _mm256_cvttps_epi32(v)
            };
            let data = self.luma.as_ptr();
            let mut luma = [_mm256_setzero_si256(); 2];
            let mut place = luma;
            for i in 0..2 {
                let (x, y) = (clip(xs[i], self.top_x), clip(ys[i], self.top_y));
                let (fx, fy) = (_mm256_and_si256(x, low6), _mm256_and_si256(y, low6));
                let (x, y) = (_mm256_srli_epi32::<6>(x), _mm256_srli_epi32::<6>(y));
                let at = _mm256_add_epi32(_mm256_mullo_epi32(y, width), x);
                // SAFETY: filas y columnas llegan hasta la penúltima; los 4
                // bytes desde la última caben en el margen (ver `new`).
                let (g0, g1) = unsafe {
                    (
                        _mm256_i32gather_epi32::<1>(data.cast(), at),
                        _mm256_i32gather_epi32::<1>(data.add(self.width).cast(), at),
                    )
                };
                let wx = _mm256_or_si256(_mm256_sub_epi32(c64, fx), _mm256_slli_epi32::<8>(fx));
                let wy = _mm256_or_si256(_mm256_sub_epi32(c64, fy), _mm256_slli_epi32::<16>(fy));
                let up = _mm256_maddubs_epi16(g0, wx);
                let down = _mm256_maddubs_epi16(g1, wx);
                let both = _mm256_blend_epi16::<0b1010_1010>(up, _mm256_slli_epi32::<16>(down));
                luma[i] = _mm256_srli_epi32::<6>(_mm256_madd_epi16(both, wy));
                let wide = _mm256_set1_epi32(self.stride as i32);
                let row = _mm256_mullo_epi32(_mm256_srli_epi32::<1>(y), wide);
                place[i] = _mm256_add_epi32(row, _mm256_andnot_si256(one, x));
            }
            let l = join(luma[0], luma[1]);
            if self.gray {
                return (l, [_mm256_setzero_si256(); 2]);
            }
            let even = _mm256_shuffle_ps::<0b1000_1000>(
                _mm256_castsi256_ps(place[0]),
                _mm256_castsi256_ps(place[1]),
            );
            let at = _mm256_permute4x64_epi64::<0b1101_1000>(_mm256_castps_si256(even));
            // SAFETY: `place` cae dentro del plano de color (ver `new`).
            let uv = unsafe { _mm256_i32gather_epi32::<1>(data.add(self.chroma).cast(), at) };
            // De 0–255 a −128–127, en el byte alto de cada 16 bits.
            let uv = _mm256_xor_si256(uv, _mm256_set1_epi32(0x8080));
            let u = _mm256_and_si256(_mm256_slli_epi32::<8>(uv), _mm256_set1_epi32(0xff00));
            let v = _mm256_and_si256(uv, _mm256_set1_epi32(0xff00));
            let twice = |c: __m256i| _mm256_or_si256(c, _mm256_slli_epi32::<16>(c));
            (l, [twice(u), twice(v)])
        }
    }
}

/// Ruido de valor en tres octavas (manchas de 8, 4 y 2 muestras), de 0 a 1 y
/// sin costura.
fn make_noise() -> Box<[u8; NOISE * NOISE]> {
    let mut sum = vec![0f32; NOISE * NOISE];
    let mut seed = 0x2545_f491u32;
    for (cell, strength) in [(8usize, 1.0f32), (4, 0.45), (2, 0.2)] {
        let side = NOISE / cell;
        let points: Vec<f32> = (0..side * side)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        for y in 0..NOISE {
            for x in 0..NOISE {
                let (cx, cy) = (x / cell, y / cell);
                let s = |v: usize| smooth((v % cell) as f32 / cell as f32);
                let at = |x: usize, y: usize| points[(y % side) * side + x % side];
                let up = at(cx, cy) + (at(cx + 1, cy) - at(cx, cy)) * s(x);
                let down = at(cx, cy + 1) + (at(cx + 1, cy + 1) - at(cx, cy + 1)) * s(x);
                sum[y * NOISE + x] += (up + (down - up) * s(y)) * strength;
            }
        }
    }
    let mut out = Box::new([0; NOISE * NOISE]);
    for (o, v) in out.iter_mut().zip(sum) {
        *o = ((v * 1.15 + 0.5).clamp(0., 1.) * 255.) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::still;

    const SIZE: (usize, usize) = (200, 120);

    /// Una escena de franjas con un mapa lleno y otro de fase en diagonal.
    fn scene(effects: &[(u8, &[f32])], dim: u8) -> Scene {
        let image = (320, 192);
        let mut maps = Maps {
            width: 32,
            height: 20,
            data: vec![255; 640],
        };
        maps.data
            .extend((0..640).map(|i| ((i % 32) * 8 + i / 32 * 3) as u8));
        let effects = effects
            .iter()
            .map(|(kind, values)| {
                let mut v = [0.; PARAMS];
                v[..values.len()].copy_from_slice(values);
                let e = Effect {
                    kind: *kind,
                    a: 1,
                    b: 0,
                    p: 2,
                    v,
                };
                assert!(e.valid(2));
                e
            })
            .collect();
        let mut s = Scene::new(image, false, maps, effects);
        let mut planes = vec![0; still::planes_len(SIZE.0, SIZE.1)];
        let mut y = 0;
        assert!(still::build(image, SIZE, dim, &mut planes, |raw| {
            raw.extend(
                (0..image.0).flat_map(|x| [(60 + (x * 5 + y * 3) % 160) as u8, (40 + y) as u8, 90]),
            );
            y += 1;
            true
        }));
        s.set_still(SIZE, dim, Box::new(planes));
        s
    }

    fn each_tile(mut f: impl FnMut(usize, usize)) {
        for row in 0..SIZE.1.div_ceil(TH) {
            for col in 0..SIZE.0.div_ceil(TW) {
                f(col, row);
            }
        }
    }

    fn values(b: &Block) -> impl Iterator<Item = u16> + '_ {
        b.0.iter().flatten().flatten().copied()
    }

    fn paint(s: &mut Scene, t: f64) -> Vec<u16> {
        s.set_time(t);
        let mut out = Block::default();
        let mut all = Vec::new();
        each_tile(|col, row| {
            s.tile(col, row, &mut out);
            all.extend(values(&out));
        });
        all
    }

    const ALL: &[(u8, &[f32])] = &[
        (FLOW, &[60., 0.25]),
        (SWAY, &[6., 4., 0.2, 0.25, 3.]),
        (PULSE, &[0.3, 0., 0.1]),
        (DRIFT, &[0.4, 3., 0.2, 0.1]),
        (GLOW, &[0.5, 0., 0.2, 0., 0., 9., 5., 2.]),
        (SMOKE, &[1., 3., 0.1, -0.3, 1., 10., 12., 15., 0.4, 0.4]),
        (
            MOTES,
            &[
                30., 0., 0., 1., 1., 60., 40., 20., 3., 9., 10., 40., 8., 5., 4., 3.,
            ],
        ),
        (SWEEP, &[0.8, 0.2, 0.2]),
    ];

    #[test]
    fn bright_pulse_and_glow_saturate_without_wrapping() {
        let mut s = scene(
            &[
                (PULSE, &[4., 0., 1.]),
                (GLOW, &[0., 0., 0., 0., 0., 255., 255., 255.]),
            ],
            0,
        );
        let mut planes = vec![128; still::planes_len(SIZE.0, SIZE.1)];
        planes[..SIZE.0 * SIZE.1].fill(255);
        s.set_still(SIZE, 0, Box::new(planes));
        s.set_time(0.25);
        let mut out = Block::default();
        s.tile(0, 0, &mut out);
        s.tile_slow(0, 0, &mut out);
        assert!(values(&out).all(|v| v == 255 * 64));
    }

    #[test]
    fn the_fast_path_matches_the_slow_one() {
        let mut s = scene(ALL, 70);
        s.set_time(12.3);
        let (mut fast, mut slow) = (Block::default(), Block::default());
        each_tile(|col, row| {
            s.tile(col, row, &mut fast);
            s.tile_slow(col, row, &mut slow);
            s.draw_motes(col, row, &mut slow);
            let worst = values(&fast)
                .zip(values(&slow))
                .map(|(a, b)| a.abs_diff(b))
                .max();
            assert!(worst <= Some(8), "{col},{row}: {worst:?}");
        });
    }

    #[test]
    fn moves_smoothly_at_any_rate_and_stays_under_the_ceiling() {
        let mut s = scene(ALL, 70);
        for t in [0., 7.77, 3601.5, 400_000.2] {
            let a = paint(&mut s, t);
            let mut gap = |dt: f64| {
                let b = paint(&mut s, t + dt);
                let d = a.iter().zip(&b).map(|(a, b)| f32::from(a.abs_diff(*b)));
                d.sum::<f32>() / 64. / a.len() as f32
            };
            let (near, far) = (gap(1. / 60.), gap(1.5));
            assert!(near > 0.01 && near < 1.5, "{t}: {near}");
            assert!(far > near * 3., "{t}: {near} {far}");
            assert!(a.iter().all(|v| *v <= 76 * 64));
        }
    }

    #[test]
    fn a_still_scene_is_the_picture() {
        let mut s = scene(&[], 0);
        assert!(!s.moves());
        let px = paint(&mut s, 5.);
        each_tile(|col, row| assert_eq!(s.every(col, row), 0));
        let red = f32::from(px[0]) / 64.;
        assert!((40. ..=230.).contains(&red), "{red}");
        assert_eq!(px, paint(&mut s, 9.));
    }

    #[test]
    fn black_areas_rest() {
        let mut s = scene(&[(PULSE, &[0.3, 0., 0.1])], 70);
        assert!((1..=4).contains(&s.every(0, 0)));
        let black = vec![0u8; planes_len(SIZE.0, SIZE.1)];
        s.set_still(SIZE, 70, Box::new(black));
        assert_eq!(s.every(0, 0), 0);
        s.clear_still();
        assert_eq!(s.every(0, 0), 0);
        s.tile(0, 0, &mut Block::default());
    }

    #[test]
    fn foreign_effects_are_checked() {
        let good = Effect {
            kind: SWAY,
            a: 1,
            b: 0,
            p: 2,
            v: [1.; PARAMS],
        };
        assert!(good.valid(2) && !good.valid(1));
        assert!(!Effect { kind: 99, ..good }.valid(2));
        assert!(!Effect { a: 0, ..good }.valid(2));
        for v in [f32::NAN, f32::INFINITY, 1e9] {
            let v = [v; PARAMS];
            assert!(!Effect { v, ..good }.valid(2));
        }
        // Valores raros pero admitidos: pinta sin entrar en pánico.
        for big in [-10_000., 10_000.] {
            for kind in FLOW..=SWEEP {
                paint(&mut scene(&[(kind, &[big; PARAMS])], 70), 9.);
            }
        }
    }
}
