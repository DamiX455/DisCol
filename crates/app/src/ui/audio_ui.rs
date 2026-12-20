//! Lo que se oye en la llamada, en la interfaz: supresión de ruido (cuatro
//! niveles), volumen general, sonidos de la llamada y el menú de cada
//! persona (volumen 0–200 % y silenciarla solo para nosotros). El origen de
//! todo es `audio_prefs` y `denoise`, que guardan cada cambio al momento.

use std::rc::Rc;

use slint::{ComponentHandle, Model};

use super::{Controller, lock};
use crate::denoise::{self, Level};
use crate::{AppWindow, AudioSettings, UserAudio, audio_prefs};

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let w = &ctrl.window;
    let audio = w.global::<AudioSettings>();
    audio.on_set_volume(|id, percent| {
        if let Ok(user) = id.parse() {
            audio_prefs::set_user_volume(user, percent_u16(percent));
        }
    });
    let weak = w.as_weak();
    audio.on_set_muted(move |id, muted| {
        if let Ok(user) = id.parse() {
            audio_prefs::set_user_muted(user, muted);
        }
        if let Some(w) = weak.upgrade() {
            sync_row(&w, &id);
        }
    });
    // Supresión de ruido y umbral de voz: se guardan y se aplican en vivo.
    audio.on_noise_changed(|level, db| {
        denoise::set(denoise::Prefs {
            level: Level::from_index(level),
            threshold_db: db,
        });
    });
    audio.on_set_output_volume(|percent| audio_prefs::set_output(percent_u16(percent)));
    audio.on_cues_changed(|on, volume| {
        audio_prefs::set_cues(on, u8::try_from(volume.clamp(0, 100)).unwrap_or(100));
    });

    let user = w.global::<UserAudio>();
    let weak = Rc::downgrade(ctrl);
    user.on_load(move |id, name| {
        let Some(c) = weak.upgrade() else {
            return;
        };
        let me = lock(&c.store).me().id;
        load(&c.window, &id, &name, me);
    });
    let weak = w.as_weak();
    user.on_set_volume(move |id, percent| {
        if let Ok(user) = id.parse() {
            audio_prefs::set_user_volume(user, percent_u16(percent));
        }
        if let Some(w) = weak.upgrade() {
            sync_row(&w, &id);
        }
    });
    let weak = w.as_weak();
    user.on_set_muted(move |id, muted| {
        if let Ok(user) = id.parse() {
            audio_prefs::set_user_muted(user, muted);
        }
        if let Some(w) = weak.upgrade() {
            sync_row(&w, &id);
        }
    });
    fill(w);
}

/// Los valores guardados, en los ajustes de audio (al arrancar y al
/// abrirlos).
pub(super) fn fill(w: &AppWindow) {
    let audio = w.global::<AudioSettings>();
    let noise = denoise::prefs();
    audio.set_noise_level(noise.level.index());
    audio.set_voice_threshold(noise.threshold_db);
    let p = audio_prefs::get();
    audio.set_output_volume(i32::from(p.output));
    audio.set_cues_on(p.cues);
    audio.set_cue_volume(i32::from(p.cue_volume));
}

/// Rellena el menú de una persona antes de enseñarlo.
fn load(w: &AppWindow, id: &str, name: &str, me: u64) {
    let g = w.global::<UserAudio>();
    let user = id.parse::<u64>().ok();
    let saved = user.map(audio_prefs::user);
    g.set_id(id.into());
    g.set_name(if name.is_empty() { t!("Alguien") } else { name }.into());
    g.set_is_me(user.is_none_or(|u| u == me));
    g.set_volume(saved.map_or(100, |u| i32::from(u.volume)));
    g.set_muted(saved.is_some_and(|u| u.muted));
}

/// La fila de esa persona en la lista de volúmenes de los ajustes (si
/// está abierta) sigue lo guardado.
fn sync_row(w: &AppWindow, id: &str) {
    let Ok(user) = id.parse::<u64>() else {
        return;
    };
    let saved = audio_prefs::user(user);
    let rows = w.global::<AudioSettings>().get_volumes();
    for i in 0..rows.row_count() {
        if let Some(mut row) = rows.row_data(i)
            && row.id == id
        {
            row.percent = i32::from(saved.volume);
            row.muted = saved.muted;
            rows.set_row_data(i, row);
        }
    }
}

fn percent_u16(percent: i32) -> u16 {
    u16::try_from(percent.clamp(0, i32::from(audio_prefs::MAX_VOLUME))).unwrap_or(100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percents_are_clamped() {
        assert_eq!(percent_u16(-5), 0);
        assert_eq!(percent_u16(150), 150);
        assert_eq!(percent_u16(9_999), audio_prefs::MAX_VOLUME);
    }
}
