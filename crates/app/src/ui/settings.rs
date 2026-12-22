//! «Ajustes de la app»: iniciar con Windows, arrancar en la bandeja,
//! tamaño del texto (también Ctrl +/−/0), mensajes compactos, reducir
//! movimiento y los avisos de la bandeja. Se muestran en la ventana de
//! Ajustes (páginas de la app y DisCol) a través del global `AppPrefs`;
//! `prefs` y `notify` son el único origen y cada cambio se guarda al
//! momento.

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;

use super::{Controller, current, show_main};
// El global de Slint; `prefs::AppPrefs` es lo guardado.
use crate::prefs::{self, AppPrefs};
use crate::{AppPrefs as PrefsUi, Theme};

thread_local! {
    /// Solo el arranque con el token guardado puede quedarse en la bandeja.
    static START_HIDDEN: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    apply(ctrl, prefs::get());
    let w = &ctrl.window;
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    w.on_open_settings(move || on(&open));
    let g = w.global::<PrefsUi>();
    let on = with.clone();
    g.on_toggle(move |k| on(&|c| toggle(c, &k)));
    g.on_zoom_step(move |d| with(&|c| zoom(c, d)));
    fill(ctrl);
}

/// Movimiento reducido: lo pide Windows o el ajuste.
pub(super) fn reduce_motion() -> bool {
    crate::system::reduce_motion() || prefs::get().reduce_motion
}

/// El próximo `open_app` viene del arranque con el token guardado.
pub(super) fn arm_start_hidden() {
    START_HIDDEN.with(|s| s.set(true));
}

/// ¿Arrancar en la bandeja? Solo una vez, con el ajuste puesto y el icono
/// de la bandeja ya creado (si no, no habría forma de abrir la ventana).
pub(super) fn take_start_hidden() -> bool {
    START_HIDDEN.with(|s| s.replace(false)) && prefs::get().start_in_tray && crate::tray::active()
}

/// «Ajustes de DisCol…» del menú de la bandeja.
pub fn open_from_tray() {
    show_main();
    if let Some(c) = current() {
        open(&c);
    }
}

fn apply(c: &Controller, p: AppPrefs) {
    let theme = c.window.global::<Theme>();
    theme.set_zoom(f32::from(p.zoom) / 100.0);
    theme.set_compact(p.compact);
    c.window
        .set_reduce_motion(crate::system::reduce_motion() || p.reduce_motion);
}

/// Un perfil de ajustes puso sus avisos y quita o devuelve las
/// animaciones.
pub(super) fn set_reduce_motion(c: &Controller, on: bool) {
    let mut p = prefs::get();
    if p.reduce_motion != on {
        p.reduce_motion = on;
        prefs::set(p);
        apply(c, p);
    }
    fill(c);
}

fn fill(c: &Controller) {
    let p = prefs::get();
    let n = crate::notify::prefs();
    let g = c.window.global::<PrefsUi>();
    g.set_autostart(prefs::autostart());
    g.set_start_in_tray(p.start_in_tray);
    g.set_zoom(i32::from(p.zoom));
    g.set_compact(p.compact);
    g.set_reduce_motion(p.reduce_motion);
    g.set_bubbles(p.bubbles);
    g.set_day_labels(p.day_labels);
    g.set_system_reduce_motion(crate::system::reduce_motion());
    g.set_windows_still(crate::system::windows_still());
    g.set_always_animate(p.always_animate);
    g.set_notify_desktop(n.desktop);
    g.set_notify_sound(n.sound);
}

/// Página «Apariencia» de la ventana de Ajustes.
const APPEARANCE_PAGE: i32 = 4;

/// Botón de reguladores del panel de usuario y «Ajustes de DisCol…» de la
/// bandeja: la ventana de Ajustes, en Apariencia.
fn open(c: &Controller) {
    c.window.set_status_open(false);
    c.window.set_menu_open(false);
    c.window.global::<PrefsUi>().set_notice("".into());
    fill(c);
    super::settings_script(APPEARANCE_PAGE);
}

fn toggle(c: &Controller, key: &str) {
    let mut p = prefs::get();
    match key {
        "autostart" => {
            let on = !prefs::autostart();
            if let Err(e) = prefs::set_autostart(on) {
                c.window
                    .global::<PrefsUi>()
                    .set_notice(tf!("No se pudo cambiar el inicio con Windows ({}).", e).into());
            }
        }
        "tray" => p.start_in_tray = !p.start_in_tray,
        "compact" => p.compact = !p.compact,
        "motion" => p.reduce_motion = !p.reduce_motion,
        "animate" => p.always_animate = !p.always_animate,
        "days" => p.day_labels = !p.day_labels,
        "bubbles" => p.bubbles = !p.bubbles,
        "desktop" | "sound" => {
            let mut n = crate::notify::prefs();
            if key == "desktop" {
                n.desktop = !n.desktop;
            } else {
                n.sound = !n.sound;
            }
            crate::notify::set(n);
        }
        _ => return,
    }
    if p != prefs::get() {
        prefs::set(p);
        apply(c, p);
    }
    fill(c);
}

fn zoom(c: &Controller, dir: i32) {
    let mut p = prefs::get();
    let z = prefs::zoom_step(p.zoom, dir);
    if z == p.zoom {
        return;
    }
    p.zoom = z;
    prefs::set(p);
    apply(c, p);
    c.window.global::<PrefsUi>().set_zoom(i32::from(z));
}
