//! La cámara de los demás se ve sola: si en la llamada alguien la tiene
//! encendida y no se está viendo nada, se enfoca. Un directo o una cámara
//! que ya se ve no se quitan; si la enfocada se apaga, pasa a otra; y lo que
//! el usuario cierra a mano no vuelve hasta que esa persona la apague y la
//! encienda.
//!
//! Solo decide; el vídeo lo pide `Controller::set_focus` y hay un único
//! decodificador, así que nunca se ve más de una a la vez.

use super::*;

#[derive(Default)]
struct AutoCamera {
    call: Option<u64>,
    /// Cámaras encendidas cuando el usuario cerró el vídeo.
    closed: Vec<u64>,
    /// Ya hay una comprobación pedida para después del evento actual.
    queued: bool,
}

impl AutoCamera {
    /// Qué enfocar ahora: `None`, nada que cambiar; `Some(None)`, cerrar el
    /// vídeo. `on`: los demás con la cámara encendida.
    fn next(&mut self, call: Option<u64>, on: &[u64], focus: Option<Focus>) -> Option<Option<u64>> {
        if self.call != call {
            self.call = call;
            self.closed.clear();
        }
        self.closed.retain(|u| on.contains(u));
        let pick = on.iter().copied().find(|u| !self.closed.contains(u));
        match focus {
            Some(f) if f.stream || on.contains(&f.user) => None,
            Some(_) => Some(pick),
            None => pick.map(Some),
        }
    }
}

thread_local! {
    static AUTO: RefCell<AutoCamera> = RefCell::default();
}

/// Los demás con la cámara encendida en la llamada `ch`.
fn cameras(c: &Controller, ch: Option<u64>) -> Vec<u64> {
    let Some(ch) = ch else {
        return Vec::new();
    };
    let s = lock(&c.store);
    let me = s.me().id;
    s.voice()
        .in_channel(ch)
        .filter(|v| v.video && v.user != me)
        .map(|v| v.user)
        .collect()
}

fn wanted(c: &Controller) -> Option<Option<u64>> {
    let (channel, connected) = {
        let p = c.panel.borrow();
        (p.channel, p.connected)
    };
    // Conectando: `VoiceConnected` lo vuelve a mirar. Con la ventana oculta
    // o minimizada no se decodifica nada nuevo.
    if channel.is_some() && (!connected || !c.visible.get() || c.window.window().is_minimized()) {
        return None;
    }
    // Bloqueada, la llamada es solo de voz; al quitarla se vuelve a mirar.
    if space::locked(c) {
        return None;
    }
    let on = cameras(c, channel);
    let focus = c.video.borrow().focus;
    AUTO.with_borrow_mut(|a| a.next(channel, &on, focus))
}

/// Tras cualquier cambio de la llamada. El cambio de foco va después del
/// evento: aquí puede haber estado prestado.
pub(super) fn check(c: &Controller) {
    if wanted(c).is_none() || AUTO.with_borrow_mut(|a| std::mem::replace(&mut a.queued, true)) {
        return;
    }
    let generation = c.generation;
    Timer::single_shot(Duration::ZERO, move || {
        AUTO.with_borrow_mut(|a| a.queued = false);
        if let Some(c) = current().filter(|c| c.generation == generation)
            && let Some(user) = wanted(&c)
        {
            c.set_focus(user.map(|user| Focus {
                user,
                stream: false,
            }));
        }
    });
}

/// «Dejar de ver»: las cámaras encendidas ahora no vuelven solas.
pub(super) fn closed_by_hand(c: &Controller) {
    let channel = c.panel.borrow().channel;
    let on = cameras(c, channel);
    AUTO.with_borrow_mut(|a| a.closed = on);
}

/// El usuario eligió la cámara de `user`: ya no cuenta como cerrada.
pub(super) fn chosen(user: u64) {
    AUTO.with_borrow_mut(|a| a.closed.retain(|&u| u != user));
}

/// ¿La lista de canales enseña otra cosa que el Store sobre quién tiene la
/// cámara o un directo en `channel`? `VoiceStates` solo cuenta quién habla.
pub(super) fn flags_changed(c: &Controller, channel: u64) -> bool {
    let models = c.voice_models.borrow();
    let Some(rows) = models.get(&channel) else {
        return false;
    };
    let s = lock(&c.store);
    rows.iter().any(|row| {
        s.voice()
            .in_channel(channel)
            .find(|v| row.id == v.user.to_string())
            .is_some_and(|v| (v.video, v.stream) != (row.camera, row.stream))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALL: Option<u64> = Some(1);

    fn camera(user: u64) -> Option<Focus> {
        Some(Focus {
            user,
            stream: false,
        })
    }

    #[test]
    fn a_camera_shows_by_itself() {
        let mut a = AutoCamera::default();
        assert_eq!(a.next(CALL, &[], None), None);
        assert_eq!(a.next(CALL, &[7, 8], None), Some(Some(7)));
        // Ya se ve: otra cámara no la quita, ni la quita un directo.
        assert_eq!(a.next(CALL, &[6, 7, 8], camera(7)), None);
        let live = Some(Focus {
            user: 9,
            stream: true,
        });
        assert_eq!(a.next(CALL, &[7], live), None);
    }

    #[test]
    fn the_next_camera_follows_when_one_turns_off() {
        let mut a = AutoCamera::default();
        assert_eq!(a.next(CALL, &[8], camera(7)), Some(Some(8)));
        assert_eq!(a.next(CALL, &[], camera(8)), Some(None));
    }

    #[test]
    fn closed_by_hand_stays_closed_until_it_restarts() {
        let mut a = AutoCamera::default();
        a.next(CALL, &[7], None);
        a.closed = vec![7];
        assert_eq!(a.next(CALL, &[7], None), None);
        // Otra persona la enciende: esa sí.
        assert_eq!(a.next(CALL, &[7, 8], None), Some(Some(8)));
        // La 7 la apaga y la enciende.
        assert_eq!(a.next(CALL, &[], None), None);
        assert_eq!(a.next(CALL, &[7], None), Some(Some(7)));
    }

    #[test]
    fn another_call_starts_clean() {
        let mut a = AutoCamera::default();
        a.next(CALL, &[7], None);
        a.closed = vec![7];
        assert_eq!(a.next(Some(2), &[7], None), Some(Some(7)));
        a.closed = vec![7];
        assert_eq!(a.next(None, &[], None), None);
        assert!(a.closed.is_empty());
    }
}
