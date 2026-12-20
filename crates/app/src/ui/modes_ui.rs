//! Perfiles de ajustes en la interfaz: los botones (Ajustes, menú del estado
//! y atajos) y poner de verdad lo que dice `crate::modes`.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::{Controller, profile, settings};
use crate::modes::{self, Apply, Mode, Modes, Now};
use crate::{Backdrop, ModeRow, Modes as Ui, Settings};

/// Temas incluidos que se pueden elegir, en el orden de `Settings.palette`.
const THEMES: [&str; 6] = [
    "Medianoche",
    "Gótico rojo",
    "Aurora",
    "Cereza",
    "Bosque",
    "Neón",
];

thread_local! {
    static MODES: RefCell<Option<Modes>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Modes) -> R) -> R {
    MODES.with_borrow_mut(|m| f(m.get_or_insert_with(modes::load)))
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let g = ctrl.window.global::<Ui>();
    language_changed(ctrl);
    let weak = Rc::downgrade(ctrl);
    g.on_action(move |what, i, value| {
        if let Some(c) = weak.upgrade() {
            action(&c, &what, i, value);
        }
    });
    let b = ctrl.window.global::<Backdrop>();
    b.set_still(with(|m| m.still()));
    fill(ctrl);
}

pub(super) fn language_changed(c: &Controller) {
    let names = modes::NAMES.map(|n| SharedString::from(t!(n))).to_vec();
    c.window
        .global::<Ui>()
        .set_names(ModelRc::new(VecModel::from(names)));
}

/// Los colores de un tema incluido, como quedan guardados.
fn preset(c: &Controller, i: usize) -> String {
    let css = c
        .window
        .global::<Settings>()
        .invoke_palette(i32::try_from(i).unwrap_or(0));
    crate::plugins::normal_css(&css)
}

/// 0 no cambiarlo · 1–6 uno incluido · 7 el que había puesto al elegirlo.
fn theme_index(c: &Controller, m: &Mode) -> i32 {
    let Some(css) = &m.theme else { return 0 };
    (0..THEMES.len())
        .find(|&i| preset(c, i) == *css)
        .map_or(THEMES.len() as i32 + 1, |i| i as i32 + 1)
}

fn fill(c: &Controller) {
    let (rows, active) = with(|m| (m.list.clone(), m.active()));
    let g = c.window.global::<Ui>();
    g.set_active(active.map_or(-1, |i| i as i32));
    let rows: Vec<ModeRow> = rows
        .iter()
        .map(|m| ModeRow {
            desktop: m.desktop,
            sound: m.sound,
            cues: m.cues,
            moving: m.moving,
            animations: m.animations,
            theme: theme_index(c, m),
            status: m.status.map_or(0, |s| i32::from(s) + 1),
        })
        .collect();
    g.set_rows(ModelRc::new(VecModel::from(rows)));
}

fn now(c: &Controller) -> Now {
    let n = crate::notify::prefs();
    Now {
        desktop: n.desktop,
        sound: n.sound,
        cues: crate::audio_prefs::get().cues,
        reduce_motion: crate::prefs::get().reduce_motion,
        css: crate::plugins::css(),
        status: profile::status_index(c),
    }
}

/// Pone el perfil `i`; el que ya está puesto se quita.
pub(super) fn press(c: &Controller, i: usize) {
    if with(|m| m.active()) == Some(i) {
        back(c);
    } else {
        enter(c, i);
    }
}

fn enter(c: &Controller, i: usize) {
    let now = now(c);
    if let Some(a) = with(|m| m.enter(i, &now)) {
        // Primero lo de antes, al disco: si algo falla se puede volver.
        with(|m| modes::save(m));
        apply(c, &a);
    }
}

/// Vuelve a lo que había antes del perfil.
pub(super) fn back(c: &Controller) {
    if let Some(a) = with(|m| m.leave()) {
        apply(c, &a);
        with(|m| modes::save(m));
    }
}

fn apply(c: &Controller, a: &Apply) {
    let w = &c.window;
    let mut n = crate::notify::prefs();
    (n.desktop, n.sound) = (a.desktop, a.sound);
    crate::notify::set(n);
    let audio = crate::audio_prefs::get();
    if audio.cues != a.cues {
        crate::audio_prefs::set_cues(a.cues, audio.cue_volume);
        w.global::<crate::AudioSettings>().set_cues_on(a.cues);
    }
    settings::set_reduce_motion(c, a.reduce_motion);
    if let Some(css) = &a.css
        && *css != crate::plugins::css()
    {
        let s = w.global::<Settings>();
        s.invoke_action("css".into(), css.as_str().into(), "".into());
        if !s.get_error() {
            s.set_status("".into());
        }
    }
    if let Some(s) = a.status {
        profile::set_status_index(c, s);
    }
    let b = w.global::<Backdrop>();
    b.set_still(!a.moving);
    b.invoke_wake();
    fill(c);
}

fn action(c: &Controller, what: &str, i: i32, value: i32) {
    if what == "back" {
        return back(c);
    }
    let Some(i) = usize::try_from(i).ok().filter(|i| *i < modes::N) else {
        return;
    };
    if what == "press" {
        return press(c, i);
    }
    // Se edita un perfil.
    let theme = match usize::try_from(value).unwrap_or(0) {
        0 => None,
        n if n <= THEMES.len() => Some(preset(c, n - 1)),
        _ => Some(crate::plugins::css()).filter(|css| !css.is_empty()),
    };
    let active = with(|m| {
        let mode = &mut m.list[i];
        match what {
            "desktop" => mode.desktop = !mode.desktop,
            "sound" => mode.sound = !mode.sound,
            "cues" => mode.cues = !mode.cues,
            "moving" => mode.moving = !mode.moving,
            "animations" => mode.animations = !mode.animations,
            "theme" => mode.theme = theme,
            "status" => mode.status = u8::try_from(value - 1).ok().filter(|s| *s < 4),
            _ => {}
        }
        modes::save(m);
        m.active() == Some(i)
    });
    if active {
        enter(c, i);
    } else {
        fill(c);
    }
}

/// Para la app falsa: lo mismo que los botones.
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn modes_script(what: &str, i: i32, value: i32) {
    if let Some(c) = super::current() {
        action(&c, what, i, value);
    }
}
