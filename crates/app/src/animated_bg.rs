//! Fondos animados de Ajustes > Temas (agujero negro, nebulosa, lluvia y
//! aurora), procedurales y a pocos fotogramas por segundo. El agujero negro
//! (`hole`) se pinta en un único búfer RGB pequeño que se reutiliza; los
//! demás son degradados de `backdrop.slint` y `MOTES` motas.
//!
//! Ningún fotograma pide memoria. La animación se para del todo (sin
//! temporizador) sin tema, en «Quieta», con el «reducir movimiento» de
//! DisCol, y con la ventana sin foco, minimizada u oculta; en los dos
//! últimos casos también se suelta el búfer. El ajuste de animaciones de
//! Windows es independiente del ajuste de DisCol.
//!
//! El elegido vive en `%LOCALAPPDATA%\DiscordLigero\fondo.ini`
//! (`tema=`, `donde=`, `intensidad=`, `velocidad=`); app_mock y las pruebas no lo
//! leen ni lo escriben.

#[path = "animated_bg/wallpaper.rs"]
mod wallpaper;
pub(crate) use wallpaper::{apply_download, bucle, download_dir, escena};

use crate::{AppPrefs, AppWindow, Backdrop, Mote, Theme};
use dl_pixels::hole::{self, Hole, Look};
use slint::{
    ComponentHandle, Image, Model, ModelRc, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode,
    VecModel, Weak,
};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Motas por tema: gotas o estrellas de fondo.
pub const MOTES: usize = 40;
/// Segundo en que arranca el agujero negro: ya con estrellas cayendo.
const START: f32 = 40.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// OLED estático (por defecto).
    #[default]
    None,
    BlackHole,
    Nebula,
    Rain,
    Aurora,
    Snow,
    Sakura,
    Stars,
    Ash,
}

const KINDS: [(Kind, &str); 9] = [
    (Kind::None, "ninguno"),
    (Kind::BlackHole, "agujero"),
    (Kind::Nebula, "nebulosa"),
    (Kind::Rain, "lluvia"),
    (Kind::Aurora, "aurora"),
    (Kind::Snow, "nieve"),
    (Kind::Sakura, "sakura"),
    (Kind::Stars, "estrellas"),
    (Kind::Ash, "ceniza"),
];

impl Kind {
    pub fn index(self) -> i32 {
        KINDS.iter().position(|(k, _)| *k == self).unwrap_or(0) as i32
    }
    pub fn from_index(i: i32) -> Kind {
        usize::try_from(i)
            .ok()
            .and_then(|i| KINDS.get(i))
            .map_or(Kind::None, |(k, _)| *k)
    }
    /// Fotogramas por segundo. La nebulosa y la aurora ocupan todo el chat
    /// y apenas se mueven: con 5 basta y cuestan un tercio.
    fn fps(self) -> u64 {
        match self {
            Kind::BlackHole => 8,
            Kind::Rain => 15,
            Kind::Snow | Kind::Sakura | Kind::Stars | Kind::Ash => 10,
            Kind::None | Kind::Nebula | Kind::Aurora => 5,
        }
    }
    pub fn key(self) -> &'static str {
        KINDS[self.index() as usize].1
    }
    pub fn from_key(s: &str) -> Option<Kind> {
        KINDS.iter().find(|(_, key)| *key == s).map(|(k, _)| *k)
    }
}

// ------------------------------------------------------------- ajustes

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub kind: Kind,
    /// 0 solo MD, 1 en todas partes, 2 en ninguna.
    pub scope: u8,
    /// 0 suave · 1 media · 2 intensa.
    pub intensity: u8,
    /// 0 quieta · 1 lenta · 2 normal · 3 rápida.
    pub speed: u8,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            kind: Kind::BlackHole,
            scope: 0,
            intensity: 1,
            speed: 2,
        }
    }
}

impl Prefs {
    /// Lo desconocido o roto deja el valor por defecto.
    pub fn parse(s: &str) -> Prefs {
        let mut p = Prefs::default();
        let mut scope = None;
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            let level = v.parse::<u8>().ok().filter(|n| *n <= 3);
            match (k.trim(), level) {
                ("tema", _) => {
                    if let Some(kind) = Kind::from_key(v) {
                        // Antes, cualquier tema elegido era global.
                        p.kind = kind;
                        p.scope = 1;
                    }
                }
                ("donde", Some(n @ 0..=2)) => scope = Some(n),
                ("intensidad", Some(n @ 0..=2)) => p.intensity = n,
                ("velocidad", Some(n)) => p.speed = n,
                _ => {}
            }
        }
        p.scope = scope.unwrap_or(p.scope);
        p
    }

    pub fn to_text(self) -> String {
        format!(
            "tema={}\ndonde={}\nintensidad={}\nvelocidad={}\n",
            self.kind.key(),
            self.scope,
            self.intensity,
            self.speed
        )
    }

    /// Brillo del agujero negro y tope de luz tras el texto. Con estos
    /// topes el texto cumple 4,5:1 en la columna de los mensajes hasta
    /// sobre la veta más clara (en «Suave», también el atenuado).
    fn look(self, bg: slint::Color) -> Look {
        let (gain, caps) = [
            (0.5, [0.20, 0.30]),
            (0.97, [0.35, 0.95]),
            (1.0, [0.41, 1.0]),
        ][usize::from(self.intensity.min(2))];
        Look {
            bg: [bg.red(), bg.green(), bg.blue()],
            gain,
            caps,
        }
    }

    /// Multiplicador del paso del tiempo.
    pub fn time_scale(self) -> f32 {
        [0., 0.5, 1.0, 1.7][usize::from(self.speed.min(3))]
    }
}

fn path() -> Option<PathBuf> {
    if crate::prefs::is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordLigero").join("fondo.ini"))
}

fn load() -> Prefs {
    path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| Prefs::parse(&s))
        .unwrap_or_default()
}

fn save(p: Prefs) {
    let Some(path) = path() else { return };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, p.to_text()));
    if let Err(e) = saved {
        eprintln!("fondo: no se pudo guardar: {e}");
    }
}

// ----------------------------------------------------------- generador

#[derive(Clone, Copy, Default, Debug)]
struct Particle {
    /// Posición x/y de 0 a 1.
    a: f32,
    b: f32,
    /// Velocidad propia y fase del parpadeo.
    v: f32,
    twinkle: f32,
    size: f32,
    len: f32,
    /// Segundos desde que nació (fundido de entrada).
    age: f32,
}

/// Estado determinista de un tema: misma semilla y mismos pasos, mismas
/// motas. Solo arreglos fijos: `step` y `mote` no piden memoria.
pub struct Field {
    kind: Kind,
    rng: u32,
    time: f32,
    parts: [Particle; MOTES],
}

impl Field {
    pub fn new(kind: Kind, seed: u32) -> Field {
        let mut f = Field {
            kind,
            rng: seed | 1,
            time: 0.,
            parts: [Particle::default(); MOTES],
        };
        for i in 0..MOTES {
            f.spawn(i, true);
        }
        f
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// Generador xorshift32: un número de 0 a 1.
    fn rand(&mut self) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x >> 8) as f32 / (1u32 << 24) as f32
    }

    /// Nace una mota. `first`: al empezar, repartidas por todo su recorrido.
    fn spawn(&mut self, i: usize, first: bool) {
        let (r0, r1, r2, r3) = (self.rand(), self.rand(), self.rand(), self.rand());
        let mut p = Particle {
            twinkle: r3 * std::f32::consts::TAU,
            age: if first { 10. } else { 0. },
            ..Particle::default()
        };
        match self.kind {
            Kind::Rain => {
                p.a = r0;
                p.b = if first {
                    r1 * 1.2 - 0.2
                } else {
                    -0.1 - r1 * 0.1
                };
                p.v = 0.35 + r2 * 0.35;
                p.size = 1.5 + r2;
                p.len = 22. + r2 * 26.;
            }
            Kind::Snow | Kind::Sakura | Kind::Ash => {
                p.a = r0;
                p.b = if first {
                    r1
                } else if self.kind == Kind::Ash {
                    1.02
                } else {
                    -0.02
                };
                p.v = (0.035 + 0.055 * r2) * if self.kind == Kind::Ash { -1. } else { 1. };
                p.size = if self.kind == Kind::Sakura {
                    4. + 3. * r2
                } else {
                    1.5 + 2. * r2
                };
            }
            Kind::Stars | Kind::Nebula | Kind::Aurora | Kind::BlackHole | Kind::None => {
                p.a = r0;
                p.b = if self.kind == Kind::Aurora {
                    0.05 + r1 * 0.9
                } else {
                    r1
                };
                p.v = 0.6 + r2 * 1.4;
                p.size = 1. + r2 * 1.5;
            }
        }
        self.parts[i] = p;
    }

    /// Avanza `dt` segundos (ya multiplicados por la velocidad elegida).
    pub fn step(&mut self, dt: f32) {
        let dt = dt.clamp(0., 0.25);
        self.time += dt;
        for i in 0..MOTES {
            let p = &mut self.parts[i];
            p.age += dt;
            let respawn = match self.kind {
                Kind::Rain => {
                    p.b += dt * p.v;
                    p.b > 1.05
                }
                Kind::Snow | Kind::Sakura | Kind::Ash => {
                    p.b += dt * p.v;
                    p.a = (p.a + dt * 0.025 * (self.time * 1.8 + p.twinkle).sin()).rem_euclid(1.);
                    !(-0.025..=1.025).contains(&p.b)
                }
                _ => false,
            };
            if respawn {
                self.spawn(i, false);
            }
        }
    }

    pub fn time(&self) -> f32 {
        self.time
    }

    /// Lo que pinta la mota `i`.
    pub fn mote(&self, i: usize) -> Mote {
        let p = &self.parts[i];
        let fade_in = (p.age / 1.5).min(1.);
        let twinkle = 0.65 + 0.35 * (self.time * p.v * 1.7 + p.twinkle).sin();
        match self.kind {
            Kind::Rain => Mote {
                x: p.a,
                y: p.b,
                size: p.size,
                len: p.len,
                alpha: fade_in * (0.58 + 0.55 * p.v),
            },
            _ => Mote {
                x: p.a,
                y: p.b,
                size: p.size,
                len: 0.,
                alpha: fade_in * 0.55 * twinkle,
            },
        }
    }
}

// ------------------------------------------------------------- motor

/// El agujero negro y su único búfer. Se crea al elegirlo y se suelta al
/// cambiar de tema, minimizar u ocultar la ventana.
struct Canvas {
    hole: Hole,
    pixels: SharedPixelBuffer<Rgb8Pixel>,
}

impl Canvas {
    fn new() -> Canvas {
        Canvas {
            hole: Hole::new(7),
            pixels: SharedPixelBuffer::new(hole::W as u32, hole::H as u32),
        }
    }
}

struct Driver {
    canvas: RefCell<Option<Canvas>>,
    window: Weak<AppWindow>,
    field: RefCell<Field>,
    model: Rc<VecModel<Mote>>,
    timer: Timer,
    prefs: Cell<Prefs>,
    focused: Cell<bool>,
    last: Cell<Option<Instant>>,
    fade: Cell<f32>,
    /// app_mock: anima sin foco (las medidas se toman desde otra ventana).
    ignore_focus: Cell<bool>,
}

thread_local! {
    static DRIVER: RefCell<Option<Rc<Driver>>> = const { RefCell::new(None) };
}

fn driver() -> Option<Rc<Driver>> {
    DRIVER.with_borrow(|d| d.clone())
}

impl Driver {
    fn should_run(&self, w: &AppWindow) -> bool {
        self.should_show(w)
            && self.prefs.get().speed > 0
            && !w.global::<AppPrefs>().get_reduce_motion()
            && !w.global::<Theme>().get_low_power()
            && !w.global::<crate::Resources>().get_saving()
            && !w.global::<Backdrop>().get_still()
            && (self.focused.get() || self.ignore_focus.get())
    }

    fn should_show(&self, w: &AppWindow) -> bool {
        let p = self.prefs.get();
        p.kind != Kind::None
            && (w.global::<Backdrop>().get_photo() == 0
                || matches!(p.kind, Kind::Snow | Kind::Sakura | Kind::Stars | Kind::Ash))
            && (p.scope == 1 || (p.scope == 0 && w.get_dm_open()))
            && w.window().is_visible()
            && !w.window().is_minimized()
    }

    fn release(&self, w: &AppWindow) {
        self.timer.stop();
        let g = w.global::<Backdrop>();
        g.set_active(false);
        g.set_frame(Image::default());
        w.invoke_release_backdrop();
        self.canvas.take();
    }

    /// También restaura un fotograma estático en «Quieta» o sin movimiento.
    fn wake(self: &Rc<Self>) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        wallpaper::wake(&w, self.focused.get() || self.ignore_focus.get());
        if !self.should_show(&w) {
            self.release(&w);
            return;
        }
        let g = w.global::<Backdrop>();
        let run = self.should_run(&w);
        if !g.get_active() {
            self.fade.set(if run { 0.15 } else { 1. });
            g.set_active(true);
        }
        if !run {
            self.timer.stop();
            self.fade.set(1.);
        }
        self.push(&w, &self.field.borrow());
        if !run || self.timer.running() {
            return;
        }
        self.last.set(None);
        let weak = Rc::downgrade(self);
        self.timer.start(
            TimerMode::Repeated,
            Duration::from_millis(1000 / self.prefs.get().kind.fps()),
            move || {
                if let Some(d) = weak.upgrade() {
                    d.tick();
                }
            },
        );
    }

    fn tick(&self) {
        let Some(w) = self.window.upgrade() else {
            self.timer.stop();
            return;
        };
        if !self.should_run(&w) {
            // Se queda el último fotograma, quieto; si no se ve, ni eso.
            self.timer.stop();
            if !self.should_show(&w) {
                self.release(&w);
            }
            return;
        }
        let now = Instant::now();
        let dt = self
            .last
            .replace(Some(now))
            .map_or(0.07, |t| (now - t).as_secs_f32());
        let mut field = self.field.borrow_mut();
        self.fade.set((self.fade.get() + dt * 4.).min(1.));
        field.step(dt * self.prefs.get().time_scale());
        self.push(&w, &field);
    }

    fn push(&self, w: &AppWindow, field: &Field) {
        let g = w.global::<Backdrop>();
        if g.get_fade() != self.fade.get() {
            g.set_fade(self.fade.get());
        }
        if field.kind() == Kind::BlackHole {
            let px = 1. / w.window().scale_factor();
            if g.get_px() != px {
                g.set_px(px);
            }
            let mut slot = self.canvas.borrow_mut();
            let canvas = slot.get_or_insert_with(Canvas::new);
            // La ventana suelta el búfer antes de escribir en él: así se
            // reutiliza en vez de copiarse.
            g.set_frame(Image::default());
            w.invoke_release_backdrop();
            let mut look = self.prefs.get().look(w.global::<Theme>().get_surface_2());
            look.gain *= self.fade.get();
            canvas
                .hole
                .render(START + field.time(), look, canvas.pixels.make_mut_bytes());
            g.set_frame(Image::from_rgb8(canvas.pixels.clone()));
            return;
        }
        // Lo grande (nebulosas, auroras) cambia 4 veces por segundo.
        let drift = (field.time() * 4.).floor() / 4.;
        if g.get_drift() != drift {
            g.set_drift(drift);
        }
        for i in 0..MOTES.min(self.model.row_count()) {
            self.model.set_row_data(i, field.mote(i));
        }
    }

    /// Aplica un tema nuevo: motas nuevas y un primer fotograma ya puesto.
    fn apply(self: &Rc<Self>, p: Prefs) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let old = self.prefs.replace(p);
        let g = w.global::<Backdrop>();
        g.set_kind(p.kind.index());
        g.set_scope(i32::from(p.scope));
        g.set_intensity(i32::from(p.intensity));
        g.set_speed(i32::from(p.speed));
        if old.kind != p.kind {
            // Cada tema tiene su ritmo.
            self.release(&w);
            let field = Field::new(p.kind, 0x9e37_79b9);
            let rows = match p.kind {
                Kind::None | Kind::BlackHole => 0,
                Kind::Snow | Kind::Sakura | Kind::Stars | Kind::Ash => 16,
                _ => MOTES,
            };
            if self.model.row_count() != rows {
                self.model
                    .set_vec((0..rows).map(|i| field.mote(i)).collect::<Vec<_>>());
            }
            self.field.replace(field);
        }
        self.wake();
    }
}

/// Engancha el fondo a la ventana principal (una vez, tras crearla).
pub fn connect(w: &AppWindow) {
    wallpaper::connect(w);
    let d = Rc::new(Driver {
        canvas: RefCell::new(None),
        window: w.as_weak(),
        field: RefCell::new(Field::new(Kind::None, 1)),
        model: Rc::new(VecModel::default()),
        timer: Timer::default(),
        prefs: Cell::new(Prefs {
            kind: Kind::None,
            ..Prefs::default()
        }),
        fade: Cell::new(1.),
        focused: Cell::new(true),
        last: Cell::new(None),
        ignore_focus: Cell::new(false),
    });
    let g = w.global::<Backdrop>();
    g.set_motes(ModelRc::from(d.model.clone()));
    g.on_choose(|kind, intensity, speed, scope| {
        let level = |n: i32, max| n.clamp(0, max) as u8;
        let p = Prefs {
            kind: Kind::from_index(kind),
            scope: level(scope, 2),
            intensity: level(intensity, 2),
            speed: level(speed, 3),
        };
        save(p);
        if let Some(d) = driver() {
            d.apply(p);
        }
    });
    g.on_wake(|| {
        if let Some(d) = driver() {
            d.wake();
        }
    });
    DRIVER.with_borrow_mut(|slot| *slot = Some(d.clone()));
    d.apply(load());
}

/// La bandeja también suelta el fotograma si ya estaba en pausa.
pub fn hidden() {
    if let Some(d) = driver()
        && let Some(w) = d.window.upgrade()
    {
        wallpaper::release(&w);
        d.release(&w);
    }
}

/// La ventana principal ganó o perdió el foco (también al minimizarla u
/// ocultarla en la bandeja).
pub fn set_focused(focused: bool) {
    if let Some(d) = driver() {
        d.focused.set(focused);
        d.wake();
    }
}

/// Solo app_mock: elige un tema por su clave («agujero» o, con intensidad,
/// «agujero,2») y, si se pide, lo anima aunque la ventana no tenga el foco.
/// «bucle:3» o «bucle:ruta.bucle» (con «,70», el oscurecido) pone un fondo
/// de ventana.
#[allow(dead_code)]
pub fn mock(key: &str, ignore_focus: bool) {
    if let (Some(d), Some(what)) = (driver(), key.strip_prefix("bucle:")) {
        let (what, dim) = what.split_once(',').unwrap_or((what, "70"));
        d.ignore_focus.set(ignore_focus);
        if let Some(w) = d.window.upgrade() {
            wallpaper::mock(&w, what, dim.parse().unwrap_or(70), ignore_focus);
        }
        d.wake();
        return;
    }
    let (key, level) = key.split_once(',').unwrap_or((key, "1"));
    if let (Some(d), Some(kind)) = (driver(), Kind::from_key(key)) {
        d.ignore_focus.set(ignore_focus);
        d.apply(Prefs {
            kind,
            intensity: level.parse().map_or(1, |n: u8| n.min(2)),
            ..d.prefs.get()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};

    const FPS: u64 = 15;

    // Cuenta las peticiones de memoria del hilo actual mientras `ARMED`.
    struct Counting;
    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static COUNT: Cell<usize> = const { Cell::new(0) };
    }
    // SAFETY: delega en `System`; solo suma en celdas de hilo sin memoria.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if ARMED.try_with(Cell::get).unwrap_or(false) {
                let _ = COUNT.try_with(|c| c.set(c.get() + 1));
            }
            // SAFETY: mismo contrato que `GlobalAlloc::alloc`.
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: `ptr` salió de `System.alloc` con este `layout`.
            unsafe { System.dealloc(ptr, layout) }
        }
    }
    #[global_allocator]
    static ALLOC: Counting = Counting;

    fn frames(f: &mut Field, n: usize) -> Vec<Mote> {
        for _ in 0..n {
            f.step(1. / FPS as f32);
        }
        (0..MOTES).map(|i| f.mote(i)).collect()
    }

    #[test]
    fn same_seed_same_frames() {
        for (kind, _) in KINDS {
            let a = frames(&mut Field::new(kind, 7), 300);
            let b = frames(&mut Field::new(kind, 7), 300);
            assert_eq!(a, b, "{kind:?}");
            let c = frames(&mut Field::new(kind, 8), 300);
            assert_ne!(a, c, "{kind:?}");
        }
    }

    #[test]
    fn frames_do_not_allocate() {
        let mut f = Field::new(Kind::Rain, 3);
        let mut out: [Mote; MOTES] = std::array::from_fn(|_| Mote::default());
        let hole = Hole::new(7);
        let mut pixels = vec![0; hole::W * hole::H * 3];
        let look = Prefs::default().look(slint::Color::default());
        ARMED.with(|a| a.set(true));
        for i in 0..30 {
            hole.render(i as f32 * 1.7, look, &mut pixels);
        }
        for _ in 0..2000 {
            f.step(1. / FPS as f32);
            for (i, m) in out.iter_mut().enumerate() {
                *m = f.mote(i);
            }
        }
        ARMED.with(|a| a.set(false));
        assert_eq!(COUNT.with(Cell::get), 0);
        assert!(out.iter().all(|m| m.alpha.is_finite()));
        // Todo el estado cabe en unos pocos KiB.
        assert!(std::mem::size_of::<Field>() < 2048);
    }

    fn paint(hole: &Hole, time: f32, look: Look) -> Vec<u8> {
        let mut out = vec![9; hole::W * hole::H * 3];
        hole.render(time, look, &mut out);
        out
    }

    #[test]
    fn hole_is_deterministic_and_moves() {
        let look = Prefs::default().look(slint::Color::default());
        let (a, b) = (Hole::new(7), Hole::new(7));
        assert!(paint(&a, 12., look) == paint(&b, 12., look));
        assert!(paint(&a, 12., look) != paint(&a, 12.2, look));
        // Horas después sigue siendo una imagen parecida, no negro.
        let sum = |v: Vec<u8>| v.iter().map(|b| u64::from(*b)).sum::<u64>();
        let (early, late) = (sum(paint(&a, 12., look)), sum(paint(&a, 50_000., look)));
        assert!(late * 10 > early * 8 && late * 8 < early * 10);
    }

    #[test]
    fn hole_keeps_the_shadow_and_the_edges_in_the_chat_color() {
        let hole = Hole::new(7);
        for bg in [[0, 0, 0], [20, 30, 40]] {
            let look = Look {
                bg,
                gain: 1.,
                caps: [1., 1.],
            };
            let out = paint(&hole, 30., look);
            let at = |x: usize, y: usize| &out[(y * hole::W + x) * 3..][..3];
            // Centro de la sombra, por encima del frente del disco.
            assert_eq!(at(hole::W / 2, hole::H / 2 - 10), bg);
            for x in 0..hole::W {
                for y in [0, hole::H - 1] {
                    let d = at(x, y).iter().zip(bg).map(|(a, b)| a - b).max();
                    assert!(d <= Some(8), "borde visible en {x},{y}: {d:?}");
                }
            }
            for y in 0..hole::H {
                for x in [0, hole::W - 1] {
                    let d = at(x, y).iter().zip(bg).map(|(a, b)| a - b).max();
                    assert!(d <= Some(8), "borde visible en {x},{y}: {d:?}");
                }
            }
        }
    }

    /// Contraste WCAG entre un color de texto y el peor píxel de la columna
    /// de los mensajes (tres cuartos del ancho).
    fn worst_contrast(hole: &Hole, p: Prefs, text: [u8; 3]) -> f32 {
        let lum = |c: &[u8]| {
            let l = |v: u8| {
                let v = f32::from(v) / 255.;
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * l(c[0]) + 0.7152 * l(c[1]) + 0.0722 * l(c[2])
        };
        let mut worst = 0f32;
        for t in [5., 40., 90.] {
            let out = paint(hole, t, p.look(slint::Color::default()));
            for (i, px) in out.as_chunks::<3>().0.iter().enumerate() {
                if i % hole::W < hole::W * 3 / 4 {
                    worst = worst.max(lum(px));
                }
            }
        }
        (lum(&text) + 0.05) / (worst + 0.05)
    }

    #[test]
    fn messages_stay_readable() {
        // `Theme.text` y `Theme.text-muted`.
        let (text, muted) = ([0xe6, 0xe8, 0xeb], [0x9a, 0xa1, 0xab]);
        let hole = Hole::new(7);
        let at = |intensity| Prefs {
            intensity,
            ..Prefs::default()
        };
        let ratios = [0, 1, 2].map(|i| {
            (
                worst_contrast(&hole, at(i), text),
                worst_contrast(&hole, at(i), muted),
            )
        });
        println!("contraste (texto, atenuado): {ratios:?}");
        assert!(ratios[0].0 >= 7. && ratios[0].1 >= 4.5, "{ratios:?}");
        assert!(ratios[1].0 >= 4.5 && ratios[2].0 >= 4.5, "{ratios:?}");
    }

    #[test]
    fn the_veil_dims_the_text_column_more_than_the_edge() {
        let hole = Hole::new(7);
        let look = Prefs::default().look(slint::Color::default());
        let bare = Look {
            caps: [1., 1.],
            ..look
        };
        // Parte de la luz que deja pasar el velo entre dos columnas.
        let kept = |from: usize, to: usize| {
            let sum = |look| {
                paint(&hole, 30., look)
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| (from..to).contains(&(i % hole::W)))
                    .map(|(_, px)| px.iter().map(|b| f32::from(*b)).sum::<f32>())
                    .sum::<f32>()
            };
            sum(look) / sum(bare)
        };
        let (text, edge) = (kept(0, hole::W * 3 / 4), kept(hole::W * 19 / 20, hole::W));
        assert!(text < 0.8 && edge > text, "texto {text}, borde {edge}");
    }

    #[test]
    fn particles_wrap_and_remain_visible() {
        for kind in [Kind::Snow, Kind::Sakura, Kind::Stars, Kind::Ash] {
            assert_eq!(Kind::from_key(kind.key()), Some(kind));
            let mut field = Field::new(kind, 42);
            let before = field.mote(0);
            for _ in 0..600 {
                field.step(0.1);
            }
            let after = field.mote(0);
            assert!((0.0..=1.0).contains(&after.x));
            assert!((-0.025..=1.025).contains(&after.y));
            assert!(after.y != before.y || after.alpha != before.alpha);
        }
    }

    #[test]
    fn regression_rain_visible() {
        let f = Field::new(Kind::Rain, 1);
        assert!((0..MOTES).all(|i| f.mote(i).size >= 1.5 && f.mote(i).len >= 20.));
    }

    #[test]
    fn rain_falls_and_wraps() {
        let mut f = Field::new(Kind::Rain, 5);
        for _ in 0..(FPS as usize * 60) {
            f.step(1. / FPS as f32);
            for i in 0..MOTES {
                let m = f.mote(i);
                assert!((-0.25..=1.05).contains(&m.y) && (0. ..=1.).contains(&m.x));
            }
        }
    }

    #[test]
    fn huge_steps_are_clamped() {
        let mut a = Field::new(Kind::Rain, 2);
        let mut b = Field::new(Kind::Rain, 2);
        a.step(1000.);
        b.step(0.25);
        assert_eq!(a.mote(0), b.mote(0));
    }

    #[test]
    fn prefs_round_trip_and_bad_lines() {
        assert_eq!(Prefs::parse(""), Prefs::default());
        let p = Prefs {
            kind: Kind::Aurora,
            scope: 2,
            intensity: 2,
            speed: 0,
        };
        assert_eq!(Prefs::parse(&p.to_text()), p);
        let q = Prefs::parse("basura\ntema=volcán\nintensidad=9\nvelocidad = 3\r\n");
        assert_eq!(q.kind, Kind::BlackHole);
        assert_eq!(q.scope, 0);
        assert_eq!(Prefs::parse("tema=lluvia").scope, 1);
        assert_eq!(Prefs::parse("tema=ninguno").kind, Kind::None);
        assert_eq!(Prefs::parse("donde=2\ntema=aurora").scope, 2);
        assert_eq!(q.intensity, 1);
        assert_eq!(q.speed, 3);
        for (kind, key) in KINDS {
            assert_eq!(Kind::from_key(key), Some(kind));
            assert_eq!(Kind::from_index(kind.index()), kind);
        }
        assert_eq!(Kind::from_index(-1), Kind::None);
        assert_eq!(Kind::from_index(99), Kind::None);
    }

    #[test]
    fn pauses_without_theme_focus_or_with_reduce_motion() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        w.show().unwrap();
        connect(&w);
        let d = driver().unwrap();
        let g = w.global::<Backdrop>();
        assert_eq!(g.get_kind(), 1);
        assert!(!d.timer.running() && d.canvas.borrow().is_none());
        w.set_dm_open(true);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(16);
        assert!(d.timer.running() && g.get_fade() < 1.);
        w.set_dm_open(false);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(16);
        assert!(!d.timer.running() && d.canvas.borrow().is_none());
        assert_eq!(w.invoke_release_backdrop(), 0);
        g.invoke_choose(1, 2, 1, 2);
        assert!(!g.get_active());
        g.invoke_choose(1, 2, 1, 1);
        assert_eq!(g.get_kind(), 1);
        assert_eq!(g.get_motes().row_count(), 0);
        assert_eq!(g.get_frame().size().width as usize, hole::W);
        assert!(d.timer.running());
        set_focused(false);
        d.tick();
        assert!(!d.timer.running());
        set_focused(true);
        assert!(d.timer.running());
        // El ajuste de Windows no lo para; el de DisCol, sí.
        w.global::<Theme>().set_reduce_motion(true);
        d.tick();
        assert!(d.timer.running());
        w.global::<Theme>().set_reduce_motion(false);
        w.global::<AppPrefs>().set_reduce_motion(true);
        d.tick();
        assert!(!d.timer.running());
        w.global::<AppPrefs>().set_reduce_motion(false);
        g.invoke_wake();
        assert!(d.timer.running());
        let before = d.field.borrow().time();
        // Cada fotograma escribe en el mismo búfer, sin copiarlo.
        let address = || {
            d.canvas
                .borrow()
                .as_ref()
                .unwrap()
                .pixels
                .as_bytes()
                .as_ptr()
        };
        let pixels = address();
        for _ in 0..3 {
            // Como al pintar: las dos Image leen y retienen el fotograma.
            assert_eq!(w.invoke_release_backdrop() as usize, 2 * hole::W);
            d.tick();
            assert_eq!(pixels, address());
        }
        assert!(d.field.borrow().time() > before);
        g.invoke_choose(1, 1, 0, 1);
        d.tick();
        assert!(!d.timer.running() && d.canvas.borrow().is_some());
        hidden();
        assert!(d.canvas.borrow().is_none());
        g.invoke_wake();
        assert!(!d.timer.running() && d.canvas.borrow().is_some());
        g.invoke_choose(1, 1, 2, 1);
        assert!(d.timer.running());
        // Oculta: sin temporizador ni búfer; al volver, otra vez.
        w.hide().unwrap();
        d.tick();
        assert!(!d.timer.running() && d.canvas.borrow().is_none());
        w.show().unwrap();
        set_focused(true);
        assert!(d.timer.running() && d.canvas.borrow().is_some());
        g.invoke_choose(3, 1, 1, 1);
        assert_eq!(g.get_motes().row_count(), MOTES);
        assert!(d.canvas.borrow().is_none());
        for i in 5..=8 {
            g.invoke_choose(i, 1, 2, 1);
            assert_eq!(g.get_motes().row_count(), 16);
            assert!(d.timer.running());
            set_focused(false);
            assert!(!d.timer.running());
            set_focused(true);
            assert!(d.timer.running());
        }
        g.invoke_choose(0, 1, 1, 1);
        assert!(!d.timer.running());
        assert_eq!(g.get_motes().row_count(), 0);
        DRIVER.with_borrow_mut(|slot| *slot = None);
    }
}
