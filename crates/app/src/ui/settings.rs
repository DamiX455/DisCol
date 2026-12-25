//! «Ajustes de la app»: iniciar con Windows, arrancar en la bandeja,
//! tamaño del texto (también Ctrl +/−/0), mensajes compactos, reducir
//! movimiento y los avisos de la bandeja. Se muestran en la ventana de
//! Ajustes (páginas de la app y DisCol) a través del global `AppPrefs`;
//! `prefs` y `notify` son el único origen y cada cambio se guarda al
//! momento.

use std::cell::Cell;
use std::rc::Rc;

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::{Controller, current, show_main};
// El global de Slint; `prefs::AppPrefs` es lo guardado.
use crate::prefs::{self, AppPrefs};
use crate::theme_image;
use crate::{AppPrefs as PrefsUi, AppWindow, Settings, Theme};

#[path = "settings_search.rs"]
mod search;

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
    search_and_image(w);
    fill(ctrl);
}

/// Buscador de opciones y «Tema desde una imagen» (global `Settings`;
/// guardar y deshacer los temas los pone `plugins/themes.rs`).
fn search_and_image(w: &AppWindow) {
    let g = w.global::<Settings>();
    let weak = w.as_weak();
    g.on_find(move |query, entries| {
        let Some(w) = weak.upgrade() else { return };
        let rows: Vec<(SharedString, SharedString)> = entries
            .iter()
            .map(|e| {
                (
                    e.row_data(0).unwrap_or_default(),
                    e.row_data(1).unwrap_or_default(),
                )
            })
            .collect();
        let rows: Vec<(&str, &str)> = rows.iter().map(|(n, m)| (n.as_str(), m.as_str())).collect();
        let found = search::rank(&query, &rows);
        w.global::<Settings>()
            .set_found(ModelRc::new(VecModel::from(found)));
    });
    let weak = w.as_weak();
    g.on_image_pick(move || {
        if let Some(w) = weak.upgrade() {
            pick_theme_image(&w);
        }
    });
}

fn pick_theme_image(w: &AppWindow) {
    let owner = crate::system::native_hwnd(w.window());
    let weak = w.as_weak();
    let opened = crate::files::pick_image(owner, t!("Elegir una imagen"), move |path| {
        let Some(path) = path else { return };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let _ = weak.upgrade_in_event_loop(move |w| {
            let s = w.global::<Settings>();
            s.set_image_name(name.into());
            s.set_image_state(1);
        });
        // Aquí, en el hilo del selector: nunca en el de la interfaz.
        let result = crate::images::catch_decode(|| theme_image::from_file(&path))
            .unwrap_or(Err(theme_image::Error::Decode));
        let _ = weak.upgrade_in_event_loop(move |w| show_theme(&w, result));
    });
    if !opened {
        show_theme(w, Err(theme_image::Error::Open));
    }
}

fn show_theme(w: &AppWindow, result: Result<theme_image::Pair, theme_image::Error>) {
    use theme_image::Error;
    let s = w.global::<Settings>();
    match result {
        Ok(pair) => {
            let sample = |colors: [theme_image::Rgb; 8]| {
                let colors = colors.map(|[r, g, b]| slint::Color::from_rgb_u8(r, g, b));
                ModelRc::new(VecModel::from(colors.to_vec()))
            };
            s.set_image_dark_swatch(sample(pair.dark.swatch));
            s.set_image_light_swatch(sample(pair.light.swatch));
            s.set_image_dark(pair.dark.css.into());
            s.set_image_light(pair.light.css.into());
            s.set_image_state(2);
        }
        Err(e) => {
            let text = match e {
                Error::Open => t!("No se pudo abrir la imagen."),
                Error::TooBig => {
                    t!("La imagen es demasiado grande: como mucho 20 MB y 20 megapíxeles.")
                }
                Error::Decode => t!("Ese archivo no es una imagen que DisCol pueda leer."),
            };
            s.set_image_error(text.into());
            s.set_image_state(3);
        }
    }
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
