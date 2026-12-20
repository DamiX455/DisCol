//! El vídeo de la llamada en su propia ventana (`call-popout.slint`).
//!
//! Hay un solo fotograma: mientras esta ventana existe, es ella quien lo
//! enseña y la principal lo suelta, así que el decodificador, el tamaño
//! pedido y la memoria del vídeo son los mismos. Lo único nuevo es el búfer
//! de esta ventana (ancho × alto × 4 bytes).

use std::cell::RefCell;

use slint::{ComponentHandle, Image};

use super::*;
use crate::CallPopout;

#[derive(Default)]
struct Popout {
    window: Option<CallPopout>,
    /// Dónde y cómo la dejó el usuario (físicos), para la próxima vez.
    place: Option<(slint::PhysicalPosition, slint::PhysicalSize)>,
}

thread_local! {
    static POPOUT: RefCell<Popout> = RefCell::default();
}

pub(super) fn open() -> bool {
    POPOUT.with_borrow(|p| p.window.is_some())
}

/// Pone el fotograma donde se esté viendo.
pub(super) fn show(main: &crate::AppWindow, image: Image) {
    POPOUT.with_borrow(|p| match &p.window {
        Some(w) => w.set_frame(image),
        None => main.set_video_frame(image),
    });
}

/// Lo que se lee sobre el vídeo, al día.
pub(super) fn fill(name: &str, stream: bool, notice: &str, label: &str) {
    POPOUT.with_borrow(|p| {
        if let Some(w) = &p.window {
            w.set_name(name.into());
            w.set_stream(stream);
            w.set_notice(notice.into());
            w.set_label(label.into());
        }
    });
}

pub(super) fn fill_label(label: &str) {
    POPOUT.with_borrow(|p| {
        if let Some(w) = &p.window {
            w.set_label(label.into());
        }
    });
}

pub(super) fn fill_sound(volume: u16, silent: bool) {
    POPOUT.with_borrow(|p| {
        if let Some(w) = &p.window {
            w.set_volume(i32::from(volume));
            w.set_silent(silent);
        }
    });
}

pub(super) fn refresh_colors(main: &crate::AppWindow) {
    POPOUT.with_borrow(|p| {
        if let Some(w) = &p.window {
            crate::plugins::inherit(main, &w.global::<crate::Theme>());
        }
    });
}

/// Saca el vídeo a su ventana. `false` si no se pudo crear.
pub(super) fn detach(ctrl: &Controller, topmost: bool) -> bool {
    let w = match CallPopout::new() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("ui: no se pudo crear la ventana del vídeo: {e}");
            return false;
        }
    };
    crate::plugins::inherit(&ctrl.window, &w.global::<crate::Theme>());
    w.set_topmost(topmost);
    let generation = ctrl.generation;
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            f(&c);
        }
    };
    w.on_set_volume(move |v| with(&|c| call_view::set_stream_volume(c, v)));
    w.on_toggle_silent(move || with(&|c| call_view::toggle_stream_silent(c)));
    w.on_back(move || {
        with(&|c| call_view::attach(c));
        show_main();
    });
    w.on_stop_watching(move || {
        with(&|c| {
            auto_camera::closed_by_hand(c);
            c.set_focus(None);
        });
    });
    let weak = w.as_weak();
    w.on_toggle_topmost(move || {
        if let Some(w) = weak.upgrade() {
            w.set_topmost(!w.get_topmost());
            call_view::set_topmost(w.get_topmost());
        }
    });
    let weak = w.as_weak();
    w.on_panel_resized(move |lw, lh| {
        with(&|c| {
            // `video_panel` usa la escala de la principal, que puede estar
            // en otro monitor.
            let own = weak.upgrade().map_or(1.0, |w| w.window().scale_factor());
            let k = own / c.scale();
            c.video_panel(lw * k, lh * k);
        });
    });
    // Cerrarla devuelve el vídeo a la principal, sin dejar de verlo.
    w.window().on_close_requested(move || {
        with(&|c| call_view::attach(c));
        slint::CloseRequestResponse::HideWindow
    });
    if let Some((at, size)) = POPOUT.with_borrow(|p| p.place) {
        w.window().set_position(at);
        w.window().set_size(size);
    }
    let image = ctrl.window.get_video_frame();
    w.set_frame(image);
    ctrl.window.set_video_frame(Image::default());
    if let Err(e) = w.show() {
        eprintln!("ui: no se pudo mostrar la ventana del vídeo: {e}");
        ctrl.window.set_video_frame(w.get_frame());
        return false;
    }
    POPOUT.with_borrow_mut(|p| p.window = Some(w));
    true
}

/// Cierra la ventana; el fotograma vuelve a la principal. `false`: no había.
pub(super) fn close(ctrl: &Controller) -> bool {
    let Some(w) = POPOUT.with_borrow_mut(|p| {
        let w = p.window.take()?;
        p.place = Some((w.window().position(), w.window().size()));
        Some(w)
    }) else {
        return false;
    };
    ctrl.window.set_video_frame(w.get_frame());
    w.set_frame(Image::default());
    let _ = w.hide();
    // Se suelta después del evento: puede venir de su propio botón.
    Timer::single_shot(Duration::ZERO, move || drop(w));
    true
}
