//! Lily en la ventana y en el mini reproductor. Hay un solo fotograma en
//! memoria, del tamaño al que se ve, y el reloj solo corre si se la ve.

use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use dl_music::{
    lily::{self, Actor, Scene},
    pack::{self, EXTRAS, OUTFITS},
};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, PhysicalPosition, Rgba8Pixel,
    SharedPixelBuffer, VecModel,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};

use super::{Music, Status, later, with};
use crate::{Lily, LilyMini, Theme};

/// Lo que dura mirando al ratón cuando se queda quieto.
const GAZE: u64 = 4_000;
/// Alto de Lily en el mini reproductor, en unidades de Slint.
const MINI_TALL: f32 = 100.;
const PEEK: u64 = 4_200;
const VISIT: u64 = 7_500;

/// Lo último que se pintó: si no cambia, no se vuelve a hacer.
type Drawn = (&'static str, &'static str, &'static str, u16, [u32; 2]);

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
        // En la vuelta siguiente: así varios cambios juntos cuentan una vez.
        later(&self.timers.frame, 0, Self::frame);
    }

    fn frame(&mut self) {
        self.timers.frame.stop();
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
        let (outfit, extra) = self.wearing();
        let drawn = (outfit, extra, clip, frame, self.stage.tall);
        if self.stage.drawn == Some(drawn) {
            return;
        }
        // Un peinado que no tenga ese gesto usa el de siempre.
        let Some((pack, found)) = pack::find(outfit, extra, clip)
            .or_else(|| pack::find("base", "", clip))
            .or_else(|| pack::find("base", "", "quieta"))
        else {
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
    }

    pub(super) fn bind_bars(&self) {
        let bars = ModelRc::from(self.stage.bars.clone());
        self.main(|g| g.set_bands(bars));
    }

    /// El traje y el accesorio de ahora: lo automático, si se quiere, manda.
    pub(super) fn wearing(&self) -> (&'static str, &'static str) {
        let p = &self.prefs;
        let by_song = self
            .now
            .as_ref()
            .filter(|_| p.auto_genre)
            .and_then(|t| lily::dressed_for(&t.genre));
        let by_date = || {
            let (_, month, day, _) = local_date();
            lily::dressed_for_season(month, day).filter(|_| p.auto_season)
        };
        if let Some(outfit) = by_song.or_else(by_date) {
            return (outfit, "");
        }
        let outfit = OUTFITS
            .get(usize::from(p.outfit))
            .copied()
            .unwrap_or("base");
        let extra = usize::from(p.extra)
            .checked_sub(1)
            .and_then(|i| EXTRAS.get(i).copied())
            .filter(|_| outfit == "base")
            .unwrap_or("");
        (outfit, extra)
    }

    /// Cambió la ropa, o lo que decide cuál lleva.
    pub(super) fn dress(&mut self) {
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
        if let Some((x, y)) = place(&w, self.prefs.mini_at) {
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

/// Dónde ponerlo: donde se dejó, si esa pantalla sigue ahí; si no, abajo a
/// la derecha de la pantalla de DisCol.
fn place(w: &crate::AppWindow, saved: Option<(i32, i32)>) -> Option<(i32, i32)> {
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
            Some((
                at.x + size.width as i32 - (376. * scale) as i32,
                at.y + size.height as i32 - (200. * scale) as i32,
            ))
        })
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::civil;

    #[test]
    fn days_become_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_810), (2026, 12, 23));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }
}
