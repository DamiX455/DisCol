//! El cristal: pinta cada panel una vez (`dl_home::glass`) y guarda la copia
//! pequeña y desenfocada de lo que hay detrás.
//!
//! El fondo de pantalla se copia a 180 píxeles de ancho. Con un vídeo, dos
//! veces por segundo; si no cambia, cada vez menos, hasta una cada ocho
//! segundos. Sin el foco no se copia nada.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use dl_home::glass::{Level, Painter, Spot, Tone, lamp};
use slint::{Color, ComponentHandle, Image, SharedPixelBuffer, Timer, TimerMode};

use super::super::{Controller, current};
use super::{Now, change, prefs};
use crate::{Backdrop, Liquid, Sidebar, Theme};

const SAMPLE: Duration = Duration::from_millis(500);
/// Lo que tarda el fondo en ajustarse tras un cambio (otro archivo, otra
/// atenuación).
const SETTLE: Duration = Duration::from_millis(80);
/// 500 ms · 2⁴ = 8 s.
const SLOWEST: u32 = 4;
/// Con «la luz sigue la hora» apagado, viene de la izquierda.
const STILL_LAMP: f32 = 0.2;

thread_local! {
    static PAINTER: RefCell<Painter> = RefCell::default();
    static TIMER: Timer = Timer::default();
    /// Copias seguidas sin cambios.
    static QUIET: Cell<u32> = const { Cell::new(0) };
}

fn rgb(c: Color) -> [u8; 3] {
    [c.red(), c.green(), c.blue()]
}

/// Cada panel vuelve a pedir su imagen.
fn repaint(c: &Controller) {
    let g = c.window.global::<Liquid>();
    g.set_tick(g.get_tick().wrapping_add(1));
}

pub(super) fn connect(c: &Rc<Controller>, first: bool) {
    TIMER.with(Timer::stop);
    PAINTER.with_borrow_mut(Painter::clear);
    let g = c.window.global::<Liquid>();
    prefs(|p| {
        g.set_level(p.level.index());
        g.set_ambient(p.ambient);
        g.set_sun(p.sun);
        c.window.global::<Sidebar>().set_floating(p.floating);
    });
    // La primera vez el cristal viene puesto; después manda lo guardado.
    if first {
        let t = c.window.global::<Theme>();
        t.set_glass(true);
        t.invoke_save_visual();
    }
    let weak = c.window.as_weak();
    // Los colores se leen aquí dentro a propósito: así cada panel depende de
    // ellos y se repinta solo al cambiar de tema.
    g.on_pane(move |x, y, w, h, radius, tint, _| {
        let Some(win) = weak.upgrade() else {
            return Image::default();
        };
        let (t, g) = (win.global::<Theme>(), win.global::<Liquid>());
        let base = rgb(t.get_surface_2());
        let tone = Tone {
            base,
            accent: if g.get_ambient() {
                rgb(t.get_accent())
            } else {
                base
            },
            text: rgb(t.get_text_muted()),
            light: t.get_light(),
            level: Level::from_index(g.get_level()),
        };
        let lamp = g.get_lamp();
        let size = win.window().size().to_logical(win.window().scale_factor());
        let pane = PAINTER.with_borrow_mut(|p| {
            p.set_tone(tone);
            p.set_lamp(lamp);
            p.paint(&Spot {
                x,
                y,
                w,
                h,
                window: (size.width.max(1.), size.height.max(1.)),
                radius,
                tint: rgb(tint),
            })
        });
        if pane.w == 0 || pane.h == 0 {
            return Image::default();
        }
        Image::from_rgb8(SharedPixelBuffer::clone_from_slice(
            &pane.rgb, pane.w, pane.h,
        ))
    });
    let weak = Rc::downgrade(c);
    g.on_act(move |what, _| {
        if let Some(c) = weak.upgrade() {
            act(&c, &what);
        }
    });
    light(c, &super::now());
}

/// Slint ya cambió el interruptor; aquí se guarda y se repinta.
fn act(c: &Controller, what: &str) {
    let g = c.window.global::<Liquid>();
    match what {
        "enabled" => {
            c.window.global::<Theme>().invoke_save_visual();
            wake(c);
        }
        // Otro fondo, otra atenuación o el cristal puesto desde otro sitio.
        "wall" => wake(c),
        "level" => change(|p| p.level = Level::from_index(g.get_level())),
        "ambient" => change(|p| p.ambient = g.get_ambient()),
        "sun" => {
            change(|p| p.sun = g.get_sun());
            super::tick(c);
        }
        "floating" => {
            let on = c.window.global::<Sidebar>().get_floating();
            change(|p| p.floating = on);
        }
        _ => return,
    }
    repaint(c);
}

pub(super) fn follows_sun(c: &Controller) -> bool {
    let g = c.window.global::<Liquid>();
    g.get_on() && g.get_sun()
}

/// La luz se mueve con la hora: un paso cada cuarto de hora, no cada minuto.
pub(super) fn light(c: &Controller, now: &Now) {
    let g = c.window.global::<Liquid>();
    let to = if g.get_sun() {
        lamp(now.hour, now.minute)
    } else {
        STILL_LAMP
    };
    if (g.get_lamp() - to).abs() > 0.021 {
        g.set_lamp(to);
    }
}

/// Copia el fondo ahora y, si se mueve, sigue haciéndolo.
pub(super) fn wake(c: &Controller) {
    QUIET.set(0);
    arm(c, SETTLE);
}

/// Sin el foco o escondida: la hoja se queda como está.
pub(super) fn sleep() {
    TIMER.with(Timer::stop);
}

fn arm(c: &Controller, after: Duration) {
    let generation = c.generation;
    TIMER.with(|t| {
        t.start(TimerMode::SingleShot, after, move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                sample(&c);
            }
        });
    });
}

/// Un fondo que aún se está abriendo se espera. El que se mueve se sigue
/// copiando con la ventana delante; el quieto, solo hasta que se repite.
fn again(ready: bool, changed: bool, moving: bool, front: bool) -> bool {
    !ready || if moving { front } else { changed }
}

fn sample(c: &Controller) {
    let w = &c.window;
    if !w.global::<Liquid>().get_on() {
        // Apagado no ocupa nada.
        PAINTER.with_borrow_mut(Painter::clear);
        return;
    }
    if !c.visible.get() || w.window().is_minimized() {
        return;
    }
    let b = w.global::<Backdrop>();
    if b.get_photo() == 0 {
        if PAINTER.with_borrow_mut(|p| p.set_wall(None)) {
            repaint(c);
        }
        return;
    }
    let copy = b.invoke_preview().to_rgb8();
    let ready = copy
        .as_ref()
        .is_some_and(|p| p.width() > 1 && p.height() > 1);
    let changed = ready
        && copy.is_some_and(|p| {
            let (w, h) = (p.width() as usize, p.height() as usize);
            let wall = Some((w, h, p.as_bytes().to_vec()));
            PAINTER.with_borrow_mut(|painter| painter.set_wall(wall))
        });
    if changed {
        repaint(c);
    }
    let quiet = if changed {
        0
    } else {
        (QUIET.get() + 1).min(SLOWEST)
    };
    QUIET.set(quiet);
    let front = crate::system::is_foreground(crate::system::native_hwnd(w.window()));
    if again(ready, changed, crate::animated_bg::moving(), front) {
        arm(c, SAMPLE * 2u32.pow(quiet));
    }
}

#[cfg(test)]
mod tests {
    use super::again;

    #[test]
    fn a_still_wallpaper_is_not_copied_again() {
        for front in [false, true] {
            assert!(again(false, false, false, front) && again(true, true, false, front));
            assert!(!again(true, false, false, front));
        }
        // Un vídeo: solo con la ventana delante, aunque la copia se repita.
        assert!(again(true, false, true, true) && !again(true, true, true, false));
    }
}
