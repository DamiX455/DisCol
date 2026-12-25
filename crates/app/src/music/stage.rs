//! Lily en la ventana y en el mini reproductor, lo que se mueve en «Sonando» y
//! la letra en el escritorio. Hay un solo fotograma de Lily en memoria, del
//! tamaño al que se ve, y el reloj solo corre si se la ve.

use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use dl_music::{
    lily::{self, Actor, Scene},
    pack,
    proto::{Source, Track},
};
use slint::{
    CloseRequestResponse, Color, ComponentHandle, Image, Model, ModelRc, PhysicalPosition,
    Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer, Timer, VecModel,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};

use super::{
    Music, Status, later, library,
    palette::{self, Art, Cover, Look, Rgb},
    verse_fx::{Feel, Pulse},
    with,
    words::refresh,
};
use crate::{Lily, LilyCard, LilyDesk, LilyMini, Theme};

/// Lo que dura mirando al ratón cuando se queda quieto.
const GAZE: u64 = 4_000;
/// Alto de Lily en el mini reproductor, en unidades de Slint.
const MINI_TALL: f32 = 100.;
const PEEK: u64 = 4_200;
const VISIT: u64 = 7_500;
/// Carátulas listas a cada lado de la que suena: se ven dos, y la tercera
/// entra al moverse.
const REACH: i32 = 3;
/// Al irse de «Sonando», lo que tarda en soltar sus imágenes.
const LINGER: u64 = 1_500;
/// Cada paso del fondo repinta la ventana: con uno por segundo ya se mueve.
const SWAY: u64 = 1_000;
/// Cada cuánto se mira si algo ocupa la pantalla entera.
const WATCH: u64 = 3_000;
/// Los colores de `Lily` sin ninguna carátula.
const BRAND: [Rgb; 3] = [[0xef, 0x7d, 0x92], [0x93, 0x42, 0x8d], [0x1f, 0x12, 0x30]];

/// Lo último que se pintó: si no cambia, no se vuelve a hacer.
type Drawn = (&'static str, u16, [u32; 2]);

pub(super) struct Stage {
    actor: Actor,
    born: Instant,
    /// Alto en píxeles en la ventana y en el mini reproductor.
    tall: [u32; 2],
    /// Un fotograma entero, mientras se la ve.
    full: Vec<u8>,
    drawn: Option<Drawn>,
    gaze: Option<(f32, f32)>,
    gaze_at: Instant,
    bars: Rc<VecModel<f32>>,
    /// Bailaba en el último fotograma.
    dancing: bool,
    show: Show,
    desk: Option<Desk>,
    /// La letra del escritorio está suelta, para llevarla a su sitio.
    loose: bool,
    /// Algo ocupa la pantalla entera.
    busy: bool,
    watch: Timer,
}

type Key = (Source, String);

/// Lo que se ve en «Sonando» y «Ambiente». Solo ocupa mientras se miran.
#[derive(Default)]
struct Show {
    /// Cambió algo: toca ponerlo al día.
    stale: bool,
    /// Lado de la carátula de delante, en píxeles.
    side: usize,
    deck: Rc<VecModel<LilyCard>>,
    seats: Vec<Seat>,
    cards: Vec<Card>,
    /// Las que se están abriendo.
    flying: Vec<Key>,
    /// La baraja que se ve es la que toca.
    dealt: bool,
    /// Desde cuándo se desliza, y a cuántos puestos empezó.
    slide: Option<(Instant, f32)>,
    /// Con qué se pintó el fondo, y para qué tamaño de ventana.
    painted: Option<(Paint, [f32; 2])>,
    pulse: Pulse,
    drift: f32,
    sliding: Timer,
    sway: Timer,
    minute: Timer,
    rest: Timer,
}

/// Un puesto de la baraja: 0 es la que suena.
#[derive(Clone, Debug, PartialEq)]
struct Seat {
    slot: i32,
    key: Key,
    /// Dónde está en la cola; -1 si no está.
    song: i32,
    name: String,
    tint: Rgb,
}

struct Card {
    key: Key,
    cover: Cover,
    colors: [Rgb; 3],
    /// Con qué lado se pidió; 0, aún no ha contestado nadie.
    asked: usize,
    /// Es la suya, y no un relleno.
    real: bool,
}

type Paint = ([Rgb; 3], bool, f32);

/// La letra en el escritorio. Se esconde al soltarla.
struct Desk {
    window: LilyDesk,
    tint: Option<Color>,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = self.window.hide();
    }
}

impl Stage {
    pub fn new() -> Self {
        Self {
            actor: Actor::new(0),
            born: Instant::now(),
            tall: [180, 100],
            full: Vec::new(),
            drawn: None,
            gaze: None,
            gaze_at: Instant::now(),
            bars: Rc::new(VecModel::from(vec![0.; 16])),
            dancing: false,
            show: Show::default(),
            desk: None,
            loose: false,
            busy: false,
            watch: Timer::default(),
        }
    }

    fn now(&self) -> u64 {
        self.born.elapsed().as_millis() as u64
    }

    pub fn new_song(&mut self) {
        let now = self.now();
        self.actor.new_song(now);
    }
}

/// Año, mes, día y hora de ahora, en hora local.
pub(super) fn local_date() -> (i32, u32, u32, u32) {
    let minutes = i64::from(crate::system::utc_offset_minutes());
    let secs = (super::unix_ms() / 1000) as i64 + minutes * 60;
    let (year, month, day) = civil(secs.div_euclid(86_400));
    (year, month, day, (secs.rem_euclid(86_400) / 3600) as u32)
}

/// Días desde 1970 → año, mes y día (algoritmo de Howard Hinnant).
fn civil(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year as i32, month, day)
}

/// Otra ventana está encima de ese punto (en píxeles de la nuestra).
#[cfg(windows)]
fn covered(hwnd: isize, x: i32, y: i32) -> bool {
    use windows_sys::Win32::{
        Foundation::POINT,
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint},
    };
    let mut p = POINT { x, y };
    // SAFETY: `p` es nuestro y vive durante la llamada; las demás solo
    // consultan, y un identificador que ya no exista da cero.
    unsafe {
        if ClientToScreen(hwnd as _, &raw mut p) == 0 {
            return false;
        }
        let top = GetAncestor(WindowFromPoint(p), GA_ROOT);
        !top.is_null() && top as isize != hwnd
    }
}

#[cfg(not(windows))]
fn covered(_hwnd: isize, _x: i32, _y: i32) -> bool {
    false
}

impl Music {
    /// Lily sale en algún sitio a la vista.
    pub(super) fn lily_seen(&self) -> bool {
        self.prefs.shown && (self.mini.is_some() || self.on_stage())
    }

    /// Sale en la ventana: el reproductor, el inicio, una visita o el armario.
    fn on_stage(&self) -> bool {
        self.visible
            && !self.veiled
            && (self.lily(false, |g| {
                g.get_opened()
                    || g.get_cinema()
                    || g.get_visiting()
                    || g.get_peeking()
                    || g.get_at_home()
            }) || self.prefs_tab() == Some(3))
    }

    /// Sin el foco, otra ventana puede estar tapándola.
    fn hidden_behind(&self) -> bool {
        if self.focused {
            return false;
        }
        let Some(w) = self.w.upgrade() else {
            return true;
        };
        if w.window().is_minimized() {
            return true;
        }
        let scale = w.window().scale_factor();
        let g = w.global::<Lily>();
        let (x, y) = (g.get_face_x() * scale, g.get_face_y() * scale);
        crate::system::native_hwnd(w.window()).is_some_and(|hwnd| covered(hwnd, x as i32, y as i32))
    }

    /// Algo cambió: se vuelve a mirar si hay que moverla.
    pub(super) fn wake_lily(&mut self) {
        self.stage.show.stale = true;
        // En la vuelta siguiente: así varios cambios juntos cuentan una vez.
        later(&self.timers.frame, 0, Self::frame);
    }

    fn frame(&mut self) {
        self.timers.frame.stop();
        if std::mem::take(&mut self.stage.show.stale) {
            self.tend_stage();
        }
        if !self.lily_seen() {
            // Fuera el fotograma: medio mega que nadie mira.
            if !self.stage.full.is_empty() {
                self.stage.full = Vec::new();
                self.stage.drawn = None;
                self.both(|g| g.set_frame(Image::default()));
            }
            return;
        }
        let window = self.on_stage() && !self.hidden_behind();
        if !window && self.mini.is_none() {
            // Tapada: se mira de vez en cuando si ya no lo está.
            return later(&self.timers.frame, 1_000, Self::frame);
        }
        let now = self.stage.now();
        let gazing = self.stage.gaze_at.elapsed() < Duration::from_millis(GAZE);
        // Entre una canción y otra sigue bailando, salvo que tarde mucho.
        let between = self.stage.dancing
            && self.status == Status::Loading
            && !self.lily(false, |g| g.get_slow());
        // De visita, asomada o en el armario no hay carátula donde sentarse.
        let afloat = self.lily(false, |g| {
            g.get_visiting()
                || g.get_peeking()
                || (g.get_at_home() && !g.get_opened() && !g.get_cinema())
        }) || (self.prefs_tab() == Some(3) && self.mini.is_none());
        let scene = Scene {
            playing: self.playing || between,
            track: self.now.is_some() && !afloat,
            karaoke: self.lily(false, |g| g.get_karaoke() && g.get_cinema()),
            still: self.prefs.still || self.calm() || (self.playing && !self.prefs.dances),
            gaze: self.stage.gaze.filter(|_| gazing && self.prefs.looks),
        };
        self.stage.dancing = scene.playing;
        let pose = self.stage.actor.pose(now, &scene);
        self.draw(pose.clip, pose.frame);
        match self.stage.actor.next_in(&scene) {
            Some(ms) => later(&self.timers.frame, ms, Self::frame),
            // Mirando: cuando el ratón se canse, vuelve a lo suyo.
            None if !scene.still => later(&self.timers.frame, GAZE, Self::frame),
            None => {}
        }
    }

    fn draw(&mut self, clip: &'static str, frame: u16) {
        let drawn = (clip, frame, self.stage.tall);
        if self.stage.drawn == Some(drawn) {
            return;
        }
        let Some((pack, found)) = pack::find(clip) else {
            return;
        };
        self.stage.full.resize(pack::BYTES, 0);
        let frame = frame.min(found.count.saturating_sub(1));
        if pack.paint(found, frame, &mut self.stage.full).is_none() {
            return;
        }
        self.stage.drawn = Some(drawn);
        let asleep = clip == "dormida";
        let place = |g: &Lily<'_>, tall: u32| {
            let (w, h) = ((tall * 2).div_ceil(3), tall);
            let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
            let small = pack::shrink(
                &self.stage.full,
                out.make_mut_bytes(),
                w as usize,
                h as usize,
            );
            if small {
                g.set_frame(Image::from_rgba8_premultiplied(out));
                g.set_sitting(found.seated);
                g.set_asleep(asleep);
            }
        };
        if self.on_stage() {
            self.main(|g| place(g, self.stage.tall[0]));
        }
        if let Some(mini) = &self.mini {
            place(&mini.global::<Lily>(), self.stage.tall[1]);
        }
    }

    pub(super) fn resize_lily(&mut self, dots: i32, mini: bool) {
        let tall = u32::try_from(dots)
            .unwrap_or(0)
            .clamp(32, pack::HEIGHT as u32);
        self.stage.tall[usize::from(mini)] = tall;
        self.wake_lily();
    }

    pub(super) fn poke(&mut self) {
        let now = self.stage.now();
        self.stage.actor.click(now);
        self.wake_lily();
    }

    /// El ratón, para seguirlo con la mirada.
    pub(super) fn gaze(&mut self, x: f32, y: f32) {
        // Bailando no mira: ni se calcula.
        if self.playing || !self.prefs.looks || !self.lily_seen() {
            return;
        }
        let (fx, fy) = self.lily((0., 0.), |g| (g.get_face_x(), g.get_face_y()));
        // A partir de medio reproductor de distancia, ya mira del todo.
        let far = |d: f32| (d / 260.).clamp(-1., 1.);
        let at = (far(x - fx), far(y - fy));
        let old = self.stage.gaze.replace(at).map(lily::look);
        let rested = self.stage.gaze_at.elapsed() >= Duration::from_millis(GAZE);
        self.stage.gaze_at = Instant::now();
        if rested || old != Some(lily::look(at)) {
            self.wake_lily();
        }
    }

    pub(super) fn beat(&mut self, bpm: f32, phase: f32, energy: f32) {
        let now = self.stage.now();
        self.stage.actor.beat(now, bpm, phase, energy);
        let bpm = bpm.round() as i32;
        if (40..=220).contains(&bpm) && self.staged() {
            // Escrito, que no baile por uno arriba o abajo.
            self.main(|g| {
                if (g.get_bpm() - bpm).abs() > 1 {
                    g.set_bpm(bpm);
                }
            });
        }
    }

    pub(super) fn bands(&mut self, bands: &[f32; 16]) {
        let bars = &self.stage.bars;
        for (i, v) in bands.iter().enumerate() {
            let v = if v.is_finite() { v.clamp(0., 1.) } else { 0. };
            // En pasos de un 2 %: menos que eso no se ve y repinta igual.
            let v = (v * 50.).round() / 50.;
            if bars.row_data(i) != Some(v) {
                bars.set_row_data(i, v);
            }
        }
        if self.prefs.edges && !self.calm() && self.staged() && !self.under_another() {
            let bass = (bands[0] + bands[1] + bands[2]) / 3.;
            let now = self.stage.now();
            let level = self.stage.show.pulse.step(bass, now);
            self.main(|g| g.set_pulse(level));
        }
    }

    pub(super) fn bind_bars(&self) {
        let bars = ModelRc::from(self.stage.bars.clone());
        let deck = ModelRc::from(self.stage.show.deck.clone());
        self.main(|g| {
            g.set_bands(bars);
            g.set_deck(deck);
        });
        self.show_now_prefs();
    }

    /// Cambió la canción o el estilo elegido: cómo baila desde ahora.
    pub(super) fn dress(&mut self) {
        let genre = self.now.as_ref().map_or("", |t| t.genre.as_str());
        self.stage.actor.style(self.prefs.style, genre);
        self.wake_lily();
    }

    /// Canción nueva: se asoma desde la isla.
    pub(super) fn peek_out(&mut self) {
        let p = &self.prefs;
        if !p.shown || !p.peek || p.still || self.calm() || !self.visible || self.in_view() {
            return;
        }
        let now = self.stage.now();
        self.stage.actor.peek(now);
        self.main(|g| {
            g.set_visiting(false);
            g.set_peeking(true);
        });
        self.wake_lily();
        later(&self.timers.peek, PEEK, |m| {
            m.main(|g| g.set_peeking(false));
            m.wake_lily();
        });
    }

    /// Al abrir DisCol, saluda según la hora.
    pub(super) fn welcome(&mut self) {
        let p = &self.prefs;
        if self.fake || !p.shown || !p.greets || p.still || self.calm() || !self.visible {
            return;
        }
        self.greet();
    }

    pub(super) fn greet(&mut self) {
        let (_, _, _, hour) = local_date();
        let gesture = lily::greeting(hour);
        let text = match gesture {
            "saluda-manana" => t!("¡Buenos días! ¿Ponemos música?"),
            "saluda-tarde" => t!("¡Buenas tardes! ¿Qué te apetece oír?"),
            _ => t!("¡Buenas noches! ¿Algo tranquilo?"),
        };
        let now = self.stage.now();
        self.stage.actor.act(now, gesture);
        self.main(|g| {
            g.set_visit_text(text.into());
            g.set_visiting(true);
        });
        self.wake_lily();
        later(&self.timers.visit, VISIT, |m| {
            m.main(|g| g.set_visiting(false));
            m.wake_lily();
        });
    }
}

// ---------------------------------------------------- sonando y ambiente

fn key(track: &Track) -> Key {
    (track.source, track.id.clone())
}

fn rgb(c: Color) -> Rgb {
    [c.red(), c.green(), c.blue()]
}

fn color([r, g, b]: Rgb) -> Color {
    Color::from_rgb_u8(r, g, b)
}

/// Los colores de una canción de la que solo se sabe el suyo.
fn family(tint: Rgb) -> [Rgb; 3] {
    let dots = palette::blank(tint, 28);
    Art::new(&dots, 28, 28).map_or(BRAND, |art| palette::colors(&art))
}

/// Abre una carátula y saca sus colores. Bloquea.
fn open(path: &str, side: usize) -> Option<(Cover, [Rgb; 3])> {
    let pixels = library::open_cover(path, side as u32)?;
    let (w, h) = (pixels.width() as usize, pixels.height() as usize);
    let art = Art::new(pixels.as_bytes(), w, h)?;
    Some((Cover::new(&art, side), palette::colors(&art)))
}

/// Dónde está en la cola la que suena: su índice puede llegar un poco después
/// que ella.
fn front(queue: &[Track], index: Option<usize>, now: &Track) -> Option<usize> {
    let index = index.unwrap_or(0);
    (0..queue.len())
        .filter(|i| queue[*i].same(now))
        .min_by_key(|i| i.abs_diff(index))
}

/// Cuántos puestos avanza la baraja de una fila a la otra. Si la que suena no
/// se veía, da una vuelta entera hacia su lado.
fn step(old: &[Seat], new: &[Seat]) -> i32 {
    let front = |row: &[Seat]| row.iter().find(|s| s.slot == 0).cloned();
    let (Some(was), Some(is)) = (front(old), front(new)) else {
        return 0;
    };
    let near = new.iter().filter(|s| s.key == was.key);
    match near.min_by_key(|s| s.slot.abs()) {
        Some(seat) => -seat.slot,
        None if is.song < was.song => -2 * REACH - 1,
        None => 2 * REACH + 1,
    }
}

impl Card {
    /// Para mientras llega la carátula, o si no tiene.
    fn blank(seat: &Seat, side: usize, asked: usize) -> Option<Self> {
        let dots = palette::blank(seat.tint, side);
        let art = Art::new(&dots, side, side)?;
        Some(Self {
            key: seat.key.clone(),
            cover: Cover::new(&art, side),
            colors: palette::colors(&art),
            asked,
            real: false,
        })
    }
}

impl Show {
    /// El lado con el que se abre la carátula de un puesto: a los lados se ven
    /// de canto y con tres quintos les sobra. De 60 en 60, para no abrirla otra
    /// vez por cada píxel que cambie la ventana.
    fn size(&self, slot: i32) -> usize {
        let whole = self.side.max(120).next_multiple_of(60);
        if slot == 0 { whole } else { whole * 3 / 5 }
    }

    /// A cuántos puestos de su sitio está la baraja; `None`, ya llegó. `time`
    /// es lo que dura el viaje, en milisegundos.
    fn offset(&self, time: f32) -> Option<f32> {
        let (begun, from) = self.slide?;
        let t = begun.elapsed().as_secs_f32() * 1_000. / time;
        (t < 1.).then(|| from * (1. - palette::settle(t)))
    }

    /// Ya no se mueve: fuera lo que no hace falta.
    fn settle(&mut self) {
        self.slide = None;
        self.seats.retain(|s| s.slot.abs() <= REACH);
        let small = self.size(1);
        let slot = |key: &Key| {
            let same = self.seats.iter().filter(|s| s.key == *key);
            same.map(|s| s.slot.abs()).min()
        };
        let cards = std::mem::take(&mut self.cards).into_iter();
        let cards = cards.filter_map(|mut card| {
            if slot(&card.key)? > 0 && card.cover.side > small {
                card.cover = card.cover.shrunk(small);
                card.asked = card.asked.min(small);
            }
            Some(card)
        });
        self.cards = cards.collect();
    }
}

impl Music {
    /// «Sonando» (página 6) o «Ambiente» (13) están a la vista.
    pub(super) fn staged(&self) -> bool {
        self.lily(false, |g| {
            g.get_seen() && g.get_opened() && !g.get_cinema() && matches!(g.get_page(), 6 | 13)
        })
    }

    /// Otra ventana le tapa el centro.
    fn under_another(&self) -> bool {
        if self.focused {
            return false;
        }
        self.w.upgrade().is_none_or(|w| {
            let size = w.window().size();
            let (x, y) = (size.width / 2, size.height / 2);
            let hwnd = crate::system::native_hwnd(w.window());
            hwnd.is_some_and(|hwnd| covered(hwnd, x as i32, y as i32))
        })
    }

    /// El aspecto del género de lo que suena.
    fn feel(&self) -> Feel {
        let track = self.now.as_ref();
        let track = track.filter(|_| self.prefs.by_genre && !self.veiled());
        track.map_or(Feel::PLAIN, |t| Feel::of(&t.genre))
    }

    /// Pone al día «Sonando» y «Ambiente». Si no cambió nada, no cuesta.
    fn tend_stage(&mut self) {
        self.tend_singing();
        if !self.staged() {
            let show = &self.stage.show;
            let full = show.painted.is_some() || !show.cards.is_empty();
            if full && !show.rest.running() {
                later(&show.rest, LINGER, Self::strike);
            }
            return;
        }
        self.stage.show.rest.stop();
        let feel = self.feel();
        self.main(|g| {
            g.set_feel_weight(feel.weight);
            g.set_feel_grow(feel.grow);
            g.set_feel_pace(feel.pace);
            g.set_feel_beat(feel.beat);
        });
        if !self.playing {
            self.stage.show.pulse = Pulse::default();
            self.main(|g| g.set_pulse(0.));
        }
        if self.sways() && !self.stage.show.sway.running() {
            later(&self.stage.show.sway, SWAY, Self::sway);
        }
        self.tick();
        self.deal();
        self.paint();
    }

    /// Nadie las mira: fuera las carátulas y el fondo.
    fn strike(&mut self) {
        if self.staged() {
            return;
        }
        let old = std::mem::take(&mut self.stage.show);
        old.deck.set_vec(Vec::new());
        self.stage.show = Show {
            side: old.side,
            drift: old.drift,
            deck: old.deck.clone(),
            ..Default::default()
        };
        self.main(|g| {
            g.set_backdrop(Image::default());
            g.set_blot(Image::default());
            g.set_pulse(0.);
        });
    }

    fn sways(&self) -> bool {
        self.prefs.living && self.playing && !self.calm() && self.staged()
    }

    /// Un paso del fondo.
    fn sway(&mut self) {
        if !self.sways() {
            return;
        }
        if !self.under_another() {
            self.stage.show.drift += 0.018 * self.feel().drift;
            let drift = self.stage.show.drift;
            self.main(|g| g.set_drift(drift));
        }
        later(&self.stage.show.sway, SWAY, Self::sway);
    }

    /// El reloj de «Ambiente», hasta el minuto siguiente.
    fn tick(&mut self) {
        let Some(w) = self.w.upgrade().filter(|_| self.staged()) else {
            return;
        };
        let g = w.global::<Lily>();
        if g.get_page() != 13 {
            return;
        }
        let ms = super::unix_ms();
        let minutes = (ms / 60_000) as i64 + i64::from(crate::system::utc_offset_minutes());
        let (hour, minute) = (minutes.rem_euclid(1_440) / 60, minutes.rem_euclid(60));
        // Sin «AM» ni «PM»: en grande estorban.
        let mode = match w.global::<Theme>().get_clock_format() {
            0 => 0,
            _ => 2,
        };
        let clock = crate::season::titlebar::clock(hour as u16, minute as u16, mode);
        g.set_time_now(clock.into());
        g.set_date_now(long_date(minutes.div_euclid(1_440)).into());
        let left = 60_000 - ms % 60_000;
        later(&self.stage.show.minute, left + 20, Self::tick);
    }

    /// Los puestos de la baraja. Adivinando, la cola sería la respuesta.
    fn seats(&self) -> Vec<Seat> {
        let Some(now) = self.now.as_ref().filter(|_| !self.veiled()) else {
            return Vec::new();
        };
        let front = front(&self.queue, self.index, now);
        let seat = |slot: i32| {
            let at = front.and_then(|i| i.checked_add_signed(slot as isize));
            let track = match at {
                Some(i) => self.queue.get(i)?,
                None if slot == 0 => now,
                None => return None,
            };
            let name = if track.artist.is_empty() {
                track.title.clone()
            } else {
                format!("{} · {}", track.title, track.artist)
            };
            Some(Seat {
                slot,
                key: key(track),
                song: at.map_or(-1, |i| i as i32),
                name,
                tint: rgb(library::tint(track)),
            })
        };
        // «Ambiente» solo necesita los colores de la que suena.
        let reach = if self.lily(0, |g| g.get_page()) == 6 {
            REACH
        } else {
            0
        };
        (-reach..=reach).filter_map(seat).collect()
    }

    /// Reparte la baraja alrededor de la que suena, la desliza si cambió y pide
    /// las carátulas que falten.
    fn deal(&mut self) {
        let row = self.seats();
        let time = self.slide_time();
        let show = &mut self.stage.show;
        let Some(front) = row.iter().find(|s| s.slot == 0) else {
            show.seats.clear();
            show.cards.clear();
            show.slide = None;
            return show.deck.set_vec(Vec::new());
        };
        let ready = show.cards.iter().any(|c| c.key == front.key);
        // La primera vez se espera a su carátula: hay otra puesta debajo.
        if ready || !show.seats.is_empty() {
            if !ready {
                let blank = Card::blank(front, show.size(0), 0);
                show.cards.extend(blank);
            }
            let step = step(&show.seats, &row);
            if step != 0 && time > 0. {
                let from = show.offset(time).unwrap_or(0.) + step as f32;
                show.slide = Some((Instant::now(), from));
            }
            let mut seats = row.clone();
            if show.slide.is_some() {
                // Las que se van, siguen hasta salir de la vista.
                let gone = show.seats.iter().map(|s| Seat {
                    slot: s.slot - step,
                    ..s.clone()
                });
                seats.extend(gone.filter(|s| row.iter().all(|r| r.slot != s.slot)));
            }
            if seats != show.seats || !show.dealt {
                show.seats = seats;
                self.turn_deck();
            }
        }
        self.fetch_cards(&row);
    }

    /// Lo que tarda la baraja en llegar, en milisegundos; 0, sin movimiento.
    fn slide_time(&self) -> f32 {
        self.w.upgrade().map_or(0., |w| {
            let theme = w.global::<Theme>();
            let soft = theme.get_low_power() || theme.get_motion_level() == 1;
            let time = match (theme.get_reduce_motion(), soft) {
                (true, _) => 0.,
                (_, true) => 220.,
                _ => 700.,
            };
            time * 100. / theme.get_speed_percent().max(1) as f32
        })
    }

    /// Gira las carátulas a donde toca, hasta que llegan a su sitio.
    fn turn_deck(&mut self) {
        let begun = Instant::now();
        let time = self.slide_time();
        let page = self.lily(0, |g| g.get_page());
        let seen = self.staged() && page == 6 && self.stage.show.side > 0;
        let show = &mut self.stage.show;
        let offset = show.offset(time).filter(|_| seen);
        if offset.is_none() {
            show.settle();
        }
        let mut drawn = Vec::new();
        for seat in show.seats.iter().filter(|_| seen) {
            let d = seat.slot as f32 + offset.unwrap_or(0.);
            let card = show.cards.iter().find(|c| c.key == seat.key);
            let Some(turned) = card.and_then(|c| palette::turn(&c.cover, show.side, d)) else {
                continue;
            };
            let (w, h) = (turned.w as u32, turned.h as u32);
            let dots = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&turned.rgba, w, h);
            let card = LilyCard {
                art: Image::from_rgba8_premultiplied(dots),
                x: turned.x,
                y: turned.y,
                song: seat.song,
                name: seat.name.as_str().into(),
                front: seat.slot == 0,
            };
            drawn.push((d.abs(), card));
        }
        // De atrás adelante.
        drawn.sort_by(|a, b| b.0.total_cmp(&a.0));
        refresh(&show.deck, drawn.into_iter().map(|(_, c)| c).collect());
        show.dealt = true;
        if offset.is_some() {
            // Un equipo lento da menos pasos, pero tarda lo mismo.
            let spent = begun.elapsed().as_millis() as u64;
            later(&show.sliding, (spent * 3).clamp(16, 40), Self::turn_deck);
        }
    }

    /// Pide las carátulas que faltan, de dos en dos y la de delante primero.
    fn fetch_cards(&mut self, row: &[Seat]) {
        #[cfg(feature = "mock")]
        if self.fake {
            return self.demo_cards(row);
        }
        // El motor no se abre solo para esto.
        if self.engine.is_none() {
            return;
        }
        for slot in [0, 1, -1, 2, -2, 3, -3] {
            let show = &mut self.stage.show;
            let side = show.size(slot);
            let Some(seat) = row.iter().find(|s| s.slot == slot) else {
                continue;
            };
            let have = show
                .cards
                .iter()
                .any(|c| c.key == seat.key && c.asked >= side);
            if have || show.flying.contains(&seat.key) {
                continue;
            }
            if show.flying.len() == 2 {
                return;
            }
            let queued = usize::try_from(seat.song).ok();
            let track = queued.map_or(self.now.as_ref(), |i| self.queue.get(i));
            if let Some(track) = track.cloned() {
                show.flying.push(seat.key.clone());
                self.fetch_card(track, side);
            }
        }
    }

    /// Las carátulas inventadas de la app falsa.
    #[cfg(feature = "mock")]
    fn demo_cards(&mut self, row: &[Seat]) {
        let show = &mut self.stage.show;
        let mut more = false;
        for seat in row {
            let asked = show.size(seat.slot);
            let have = |c: &Card| c.key == seat.key && c.asked >= asked;
            let dots = Self::demo_art(seat.song.max(0) as usize, asked as u32);
            let Some(art) = Art::new(dots.as_bytes(), asked, asked) else {
                continue;
            };
            if show.cards.iter().any(have) {
                continue;
            }
            show.cards.retain(|c| c.key != seat.key);
            show.cards.push(Card {
                key: seat.key.clone(),
                cover: Cover::new(&art, asked),
                colors: palette::colors(&art),
                asked,
                real: true,
            });
            more = true;
        }
        if more {
            show.dealt = false;
            self.wake_lily();
        }
    }

    fn fetch_card(&mut self, track: Track, side: usize) {
        let key = key(&track);
        self.art_path(track, move |m, path| {
            let Some(path) = path else {
                return m.card_here(&key, side, None);
            };
            let lost = key.clone();
            let work = move || {
                let made = open(&path, side);
                let _ = slint::invoke_from_event_loop(move || {
                    with(move |m| m.card_here(&key, side, made));
                });
            };
            let spawned = std::thread::Builder::new()
                .name("lily-carrusel".into())
                .stack_size(512 * 1024)
                .spawn(work);
            if spawned.is_err() {
                m.card_here(&lost, side, None);
            }
        });
    }

    fn card_here(&mut self, key: &Key, side: usize, made: Option<(Cover, [Rgb; 3])>) {
        let seat = self.seats().into_iter().find(|s| s.key == *key);
        let show = &mut self.stage.show;
        let asked = show.flying.iter().position(|k| k == key);
        if let Some(i) = asked {
            show.flying.swap_remove(i);
        }
        // Mientras llegaba, se pasó de canción o se cerró la página.
        let Some(seat) = seat.filter(|_| asked.is_some()) else {
            return self.wake_lily();
        };
        let old = show.cards.iter().position(|c| c.key == *key);
        let old = old.map(|i| show.cards.swap_remove(i));
        let card = match (made, old) {
            (Some((cover, colors)), _) => Some(Card {
                key: seat.key,
                cover,
                colors,
                asked: side,
                real: true,
            }),
            // Falló la grande: vale la pequeña que ya había.
            (None, Some(old)) if old.real => Some(Card { asked: side, ..old }),
            _ => Card::blank(&seat, show.size(0), side),
        };
        show.cards.extend(card);
        show.dealt = false;
        self.wake_lily();
    }

    /// Pinta el fondo con los colores de la carátula: una vez por canción, y
    /// otra si la ventana cambia mucho de tamaño o de forma.
    fn paint(&mut self) {
        let Some(w) = self.w.upgrade() else { return };
        let size = w.window().size();
        let size = [size.width as f32, size.height as f32];
        if size.contains(&0.) {
            return;
        }
        let song = self.now.as_ref().filter(|_| !self.veiled());
        let show = &self.stage.show;
        let colors = match song {
            None => BRAND,
            Some(track) => {
                let key = key(track);
                let answered = |c: &&Card| c.key == key && c.asked > 0;
                match show.cards.iter().find(answered) {
                    Some(card) => card.colors,
                    // Hasta que llegue, sigue el de antes.
                    None if show.painted.is_some() => return,
                    None => family(rgb(library::tint(track))),
                }
            }
        };
        let paint: Paint = (colors, w.global::<Theme>().get_light(), self.feel().vivid);
        let near = |a: f32, b: f32, off: f32| (a / b).max(b / a) < off;
        if show.painted.is_some_and(|(old, [wide, tall])| {
            old == paint && near(wide, size[0], 1.1) && near(tall / wide, size[1] / size[0], 1.3)
        }) {
            return;
        }
        let look = Look::new(colors, paint.1, paint.2);
        let small = (size[0] / 5.).ceil().min(320.);
        let tall = size[1] / size[0];
        let part = |of: f32| (small * (of + 2. * palette::SPARE)) as usize;
        let (wide, high, spot) = (part(1.), part(tall), small as usize * 2 / 3);
        let field = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
            &palette::backdrop(&look, wide, high, tall),
            wide as u32,
            high as u32,
        );
        let blot = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &palette::spot(&look, spot, tall),
            spot as u32,
            spot as u32,
        );
        let g = w.global::<Lily>();
        g.set_glow(color(look.accent));
        g.set_shade(color(look.second));
        g.set_ground(color(look.flat()));
        // El fundido empieza con `backdrop`: la mancha, antes.
        g.set_blot(Image::from_rgba8_premultiplied(blot));
        g.set_backdrop(Image::from_rgb8(field));
        self.stage.show.painted = Some((paint, size));
    }

    /// Las órdenes de estas pantallas. `false`: no es de aquí.
    pub(super) fn now_act(&mut self, name: &str, n: i32, text: &str) -> bool {
        match name {
            // El lado de la carátula de delante, al cambiar la ventana.
            "deck" => {
                self.stage.show.side = n.clamp(64, 720) as usize;
                self.stage.show.dealt = false;
                self.wake_lily();
            }
            "desk" => self.set_desk(n == 1),
            _ => return self.words_act(name, n, text),
        }
        true
    }

    /// Los ajustes de estas pantallas. `false`: no es de aquí.
    pub(super) fn now_pref(&mut self, key: &str) -> bool {
        let flag = match key {
            "living" => &mut self.prefs.living,
            "edges" => &mut self.prefs.edges,
            "by-genre" => &mut self.prefs.by_genre,
            _ => return false,
        };
        *flag = !*flag;
        self.keep();
        self.show_now_prefs();
        self.wake_lily();
        true
    }

    fn show_now_prefs(&self) {
        let p = &self.prefs;
        self.main(|g| {
            g.set_living(p.living);
            g.set_edges(p.edges);
            g.set_by_genre(p.by_genre);
            g.set_verse_style(i32::from(p.verse_style));
            g.set_translate(p.translate);
            g.set_desk(p.desk);
            g.set_desk_locked(!self.stage.loose);
        });
    }
}

/// «Jueves, 24 de diciembre», de los días desde 1970.
fn long_date(days: i64) -> String {
    let (_, month, day) = civil(days);
    let weekday = [
        t!("jueves"),
        t!("viernes"),
        t!("sábado"),
        t!("domingo"),
        t!("lunes"),
        t!("martes"),
        t!("miércoles"),
    ][days.rem_euclid(7) as usize];
    let month = [
        t!("enero"),
        t!("febrero"),
        t!("marzo"),
        t!("abril"),
        t!("mayo"),
        t!("junio"),
        t!("julio"),
        t!("agosto"),
        t!("septiembre"),
        t!("octubre"),
        t!("noviembre"),
        t!("diciembre"),
    ][month.clamp(1, 12) as usize - 1];
    let text = tf!("{}, {} de {}", weekday, day, month);
    let mut chars = text.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).collect()
}

// ------------------------------------------------- letra en el escritorio

impl Music {
    pub(super) fn has_desk(&self) -> bool {
        self.stage.desk.is_some()
    }

    /// Se quiere la letra en el escritorio, y se puede enseñar.
    pub(super) fn desk_on(&self) -> bool {
        self.prefs.desk && !self.veiled && !self.silent() && !self.stage.busy
    }

    /// Ponerla, suelta para llevarla a su sitio, o quitarla.
    fn set_desk(&mut self, on: bool) {
        self.prefs.desk = on;
        self.stage.loose = on;
        self.keep();
        self.show_now_prefs();
        self.verse(true);
    }

    /// Su ventana existe solo cuando hace falta: con un juego delante no basta
    /// con esconderla, se quita del todo.
    pub(super) fn tend_desk(&mut self) {
        let ready = self.engine.is_some() && !self.words.is_empty();
        let want = self.desk_on() && (self.stage.loose || ready);
        if want && !self.has_desk() {
            self.stage.busy = full_screen();
            if !self.stage.busy {
                self.open_desk();
            }
        } else if !want && let Some(desk) = self.stage.desk.take() {
            let _ = desk.window.hide();
            // Fuera de aquí dentro: puede estar en medio de su propio clic.
            Timer::single_shot(Duration::ZERO, move || drop(desk));
        }
        if let Some(Desk { window, .. }) = &self.stage.desk
            && window.get_locked() == self.stage.loose
        {
            window.set_locked(!self.stage.loose);
            see_through(window.window(), !self.stage.loose);
        }
        self.mirror();
        let watched = self.prefs.desk && (self.playing || self.stage.loose);
        if watched && !self.stage.watch.running() {
            later(&self.stage.watch, WATCH, |m| {
                let busy = full_screen();
                if std::mem::replace(&mut m.stage.busy, busy) == busy {
                    m.tend_desk();
                } else {
                    m.verse(true);
                }
            });
        }
    }

    fn open_desk(&mut self) {
        let Some(w) = self.w.upgrade() else { return };
        let window = match crate::ui::floating(LilyDesk::new) {
            Ok(window) => window,
            Err(e) => {
                eprintln!("lily: no se pudo crear la letra del escritorio: {e}");
                return;
            }
        };
        let weak = window.as_weak();
        window.on_drag(move || {
            if let Some(window) = weak.upgrade() {
                window.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        });
        window.on_lock(|| {
            with(|m| {
                m.stage.loose = false;
                m.show_now_prefs();
                m.tend_desk();
            });
        });
        window.on_quit(|| with(|m| m.set_desk(false)));
        window.on_resized(|size| {
            with(move |m| {
                m.prefs.desk_size = size.clamp(0, 2) as u8;
                m.keep();
            });
        });
        window.window().on_winit_window_event(|_, event| {
            if let WindowEvent::Moved(p) = event {
                let at = (p.x, p.y);
                // Al esconderla, Windows la manda a un sitio imposible.
                if at.0 > -30_000 && at.1 > -30_000 {
                    with(move |m| {
                        if m.stage.desk.is_some() && m.prefs.desk_at != Some(at) {
                            m.prefs.desk_at = Some(at);
                            m.keep();
                        }
                    });
                }
            }
            EventResult::Propagate
        });
        window.window().on_close_requested(|| {
            with(|m| m.set_desk(false));
            CloseRequestResponse::HideWindow
        });
        let size = self.prefs.desk_size;
        window.set_size(i32::from(size));
        window.set_locked(!self.stage.loose);
        // Lo que mide en `lily-verse-desk.slint`, y un margen por debajo.
        let letters = [32., 46., 62.][usize::from(size.min(2))];
        let room = (letters * 17., letters * 2.5 + 172.);
        if let Some((x, y)) = place(&w, self.prefs.desk_at, room, true) {
            window.window().set_position(PhysicalPosition::new(x, y));
        }
        if let Err(e) = window.show() {
            eprintln!("lily: no se pudo mostrar la letra del escritorio: {e}");
            return;
        }
        // Antes de que se pinte por primera vez.
        see_through(window.window(), !self.stage.loose);
        self.stage.desk = Some(Desk { window, tint: None });
    }

    /// Lleva su propio `Lily`: se le copia lo que enseña. Siempre es oscura.
    pub(super) fn mirror(&mut self) {
        let feel = self.feel();
        let (Some(w), Some(desk)) = (self.w.upgrade(), &mut self.stage.desk) else {
            return;
        };
        let (from, to) = (w.global::<Theme>(), desk.window.global::<Theme>());
        to.set_reduce_motion(from.get_reduce_motion());
        to.set_motion_level(from.get_motion_level());
        to.set_ultra(from.get_low_power());
        to.set_contrast(from.get_contrast());
        to.set_speed_percent(from.get_speed_percent());
        to.set_font_family(from.get_font_family());
        let (from, to) = (w.global::<Lily>(), desk.window.global::<Lily>());
        to.set_title(from.get_title());
        to.set_lines(from.get_lines());
        to.set_verses(from.get_verses());
        to.set_word(from.get_word());
        to.set_line_index(from.get_line_index());
        to.set_resting(from.get_resting());
        to.set_verse_style(from.get_verse_style());
        to.set_translate(from.get_translate());
        to.set_feel_weight(feel.weight);
        to.set_feel_grow(feel.grow);
        to.set_feel_pace(feel.pace);
        let tint = from.get_tint();
        if desk.tint.replace(tint) != Some(tint) {
            let look = Look::new(family(rgb(tint)), false, feel.vivid);
            to.set_glow(color(look.accent));
            to.set_shade(color(look.second));
        }
    }
}

/// Hay un juego, un vídeo o una presentación a pantalla completa. Lo dice
/// Windows, sin mirar ningún programa.
#[cfg(windows)]
fn full_screen() -> bool {
    use windows_sys::Win32::UI::Shell::{
        QUNS_APP, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
        SHQueryUserNotificationState,
    };
    let mut state = 0;
    // SAFETY: solo escribe el estado en `state`.
    let known = unsafe { SHQueryUserNotificationState(&raw mut state) } >= 0;
    let full = [
        QUNS_BUSY,
        QUNS_RUNNING_D3D_FULL_SCREEN,
        QUNS_PRESENTATION_MODE,
        QUNS_APP,
    ];
    known && full.contains(&state)
}

#[cfg(not(windows))]
fn full_screen() -> bool {
    false
}

/// Bloqueada solo quedan las letras: el ratón la atraviesa y Windows no pinta
/// el color de su fondo. Suelta es una tarjeta normal.
#[cfg(windows)]
fn see_through(window: &slint::Window, on: bool) {
    use slint::winit_030::winit::platform::windows::WindowExtWindows;
    use windows_sys::Win32::{
        Graphics::Dwm::{
            DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
            DWMWCP_DONOTROUND, DwmSetWindowAttribute,
        },
        UI::WindowsAndMessaging::{LWA_COLORKEY, SetLayeredWindowAttributes},
    };
    /// `#120c1d`, el fondo de `LilyDesk` bloqueada, como lo escribe Windows.
    const KEY: u32 = 0x001d_0c12;
    window.with_winit_window(|w| {
        w.set_undecorated_shadow(!on);
        // winit pone y quita él WS_EX_LAYERED, que hace falta para `KEY`.
        let _ = w.set_cursor_hittest(!on);
    });
    let Some(hwnd) = crate::system::native_hwnd(window) else {
        return;
    };
    if !on {
        return crate::system::round_window(hwnd, Color::from_rgb_u8(0x4a, 0x3d, 0x68));
    }
    // SAFETY: ventana nuestra, y valores de 4 bytes vivos en cada llamada.
    unsafe {
        SetLayeredWindowAttributes(hwnd as _, KEY, 0, LWA_COLORKEY);
        for (what, value) in [
            (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND as u32),
            (DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE),
        ] {
            DwmSetWindowAttribute(hwnd as _, what as u32, (&raw const value).cast(), 4);
        }
    }
}

#[cfg(not(windows))]
fn see_through(_window: &slint::Window, _on: bool) {}

// ------------------------------------------------------ mini reproductor

impl Music {
    /// Abre el mini reproductor, si el usuario lo quiere.
    pub(super) fn open_mini(&mut self) {
        if !self.prefs.mini || self.mini.is_some() || self.veiled || self.silent() {
            return;
        }
        let Some(w) = self.w.upgrade() else { return };
        // Encima de las demás, sin quitar el foco ni salir en la barra.
        let mini = match crate::ui::floating(LilyMini::new) {
            Ok(mini) => mini,
            Err(e) => {
                eprintln!("lily: no se pudo crear el mini reproductor: {e}");
                return;
            }
        };
        crate::plugins::inherit(&w, &mini.global::<Theme>());
        super::connect(&mini.global::<Lily>(), true);
        let weak = mini.as_weak();
        mini.on_drag(move || {
            if let Some(mini) = weak.upgrade() {
                mini.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        });
        mini.window().on_winit_window_event(|_, event| {
            if let WindowEvent::Moved(p) = event {
                let at = (p.x, p.y);
                // Al esconderla, Windows la manda a un sitio imposible.
                if at.0 > -30_000 && at.1 > -30_000 {
                    with(move |m| {
                        if m.mini.is_some() && m.prefs.mini_at != Some(at) {
                            m.prefs.mini_at = Some(at);
                            m.keep();
                        }
                    });
                }
            }
            EventResult::Propagate
        });
        mini.window().on_close_requested(|| {
            with(|m| {
                m.prefs.mini = false;
                m.keep();
                m.close_mini();
            });
            CloseRequestResponse::HideWindow
        });
        if let Some((x, y)) = place(&w, self.prefs.mini_at, (376., 200.), false) {
            mini.window().set_position(PhysicalPosition::new(x, y));
        }
        if let Err(e) = mini.show() {
            eprintln!("lily: no se pudo mostrar el mini reproductor: {e}");
            return;
        }
        if let Some(hwnd) = crate::system::native_hwnd(mini.window()) {
            let color = w.global::<Theme>().get_divider();
            crate::system::round_window(hwnd, color);
        }
        let main = w.global::<Lily>();
        let g = mini.global::<Lily>();
        g.set_art(main.get_art());
        g.set_tint(main.get_tint());
        g.set_shown(self.prefs.shown);
        g.set_scale(f32::from(self.prefs.size) / 100.);
        let tall = MINI_TALL * mini.window().scale_factor() * g.get_scale().min(1.1);
        self.stage.tall[1] = (tall.round() as u32).clamp(32, pack::HEIGHT as u32);
        self.stage.drawn = None;
        self.mini = Some(mini);
        self.main(|g| g.set_mini(true));
        self.show();
        self.wake_lily();
        self.listen();
    }

    /// Lo cierra sin cambiar lo que el usuario eligió.
    pub(super) fn close_mini(&mut self) {
        if let Some(mini) = self.mini.take() {
            let _ = mini.hide();
            // Fuera de aquí dentro: puede estar en medio de su propio clic.
            slint::Timer::single_shot(Duration::ZERO, move || drop(mini));
        }
        let on = self.prefs.mini;
        self.main(|g| g.set_mini(on));
        self.wake_lily();
    }

    /// Cambió el tema de la ventana principal.
    pub(super) fn recolor_mini(&self) {
        if let (Some(mini), Some(w)) = (&self.mini, self.w.upgrade()) {
            crate::plugins::inherit(&w, &mini.global::<Theme>());
        }
    }
}

/// Dónde poner una ventana pequeña: donde se dejó, si esa pantalla sigue ahí;
/// si no, abajo a la derecha de la pantalla de DisCol, o en el medio. `room` es
/// lo que ocupa, con su margen.
fn place(
    w: &crate::AppWindow,
    saved: Option<(i32, i32)>,
    room: (f64, f64),
    middle: bool,
) -> Option<(i32, i32)> {
    w.window()
        .with_winit_window(|w| {
            let inside = |(x, y): &(i32, i32)| {
                w.available_monitors().any(|m| {
                    let (at, size) = (m.position(), m.size());
                    // Que asome lo bastante para poder agarrarlo.
                    *x > at.x - 300
                        && *y >= at.y - 10
                        && *x < at.x + size.width as i32 - 60
                        && *y < at.y + size.height as i32 - 40
                })
            };
            if let Some(saved) = saved.filter(inside) {
                return Some(saved);
            }
            let m = w.current_monitor().or_else(|| w.primary_monitor())?;
            let scale = m.scale_factor();
            let (at, size) = (m.position(), m.size());
            let left = size.width as i32 - (room.0 * scale) as i32;
            Some((
                at.x + if middle { left / 2 } else { left },
                at.y + size.height as i32 - (room.1 * scale) as i32,
            ))
        })
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_become_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_810), (2026, 12, 23));
        assert_eq!(civil(11_016), (2000, 2, 29));
        assert_eq!(long_date(20_811), "Jueves, 24 de diciembre");
    }

    fn row(songs: impl IntoIterator<Item = i32>, front: i32) -> Vec<Seat> {
        let seat = |song: i32| Seat {
            slot: song - front,
            key: (Source::Local, song.to_string()),
            song,
            name: String::new(),
            tint: [0; 3],
        };
        songs.into_iter().map(seat).collect()
    }

    #[test]
    fn the_deck_moves_the_short_way() {
        let old = row(2..=8, 5);
        assert_eq!(step(&old, &row(2..=8, 5)), 0);
        assert_eq!(step(&old, &row(3..=9, 6)), 1);
        assert_eq!(step(&old, &row(1..=7, 4)), -1);
        assert_eq!(step(&old, &row(5..=11, 8)), 3);
        // Lejos, una vuelta: ninguna de las viejas queda en medio.
        assert_eq!(step(&old, &row(27..=33, 30)), 7);
        assert_eq!(step(&old, &row(0..=3, 0)), -7);
        assert_eq!((step(&[], &old), step(&old, &[])), (0, 0));
    }

    #[test]
    fn the_front_card_is_the_one_that_sounds() {
        let song = |id: &str| Track {
            source: Source::Local,
            id: id.into(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            dur_ms: 0,
            art: String::new(),
            genre: String::new(),
            link: String::new(),
        };
        let queue = ["a", "b", "a", "c"].map(song);
        assert_eq!(front(&queue, Some(1), &song("b")), Some(1));
        // El índice llega después que la canción.
        assert_eq!(front(&queue, Some(1), &song("c")), Some(3));
        assert_eq!(front(&queue, Some(3), &song("a")), Some(2));
        assert_eq!(front(&queue, None, &song("z")), None);
    }
}
