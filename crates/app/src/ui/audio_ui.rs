//! Lo que se oye en la llamada, en la interfaz: supresión de ruido (cuatro
//! niveles), volumen general, sonidos de la llamada y el menú de cada
//! persona (volumen 0–200 % y silenciarla solo para nosotros). El origen de
//! todo es `audio_prefs` y `denoise`, que guardan cada cambio al momento.

use std::rc::Rc;

use slint::{ComponentHandle, Model};

use super::{Controller, lock};
use crate::denoise::{self, Level};
use crate::voice_note::{self, Event, Player, Recorder, State};
use crate::{AppWindow, AudioSettings, UserAudio, audio_prefs};

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let w = &ctrl.window;
    let audio = w.global::<AudioSettings>();
    connect_mic_test(w);
    let weak = w.as_weak();
    audio.on_processing_changed(move |echo, agc| {
        audio_prefs::set_processing(echo, agc);
        if let Some(w) = weak.upgrade() {
            echo_status(&w);
        }
    });
    let weak = w.as_weak();
    audio.on_refresh_echo(move || {
        if let Some(w) = weak.upgrade() {
            echo_status(&w);
        }
    });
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

enum MicTest {
    Recording {
        _recorder: Recorder,
        events: std::sync::mpsc::Receiver<Event>,
    },
    Playing(Player),
}

fn connect_mic_test(window: &AppWindow) {
    use std::cell::RefCell;
    use std::sync::mpsc::TryRecvError;
    use std::time::Duration;
    let weak = window.as_weak();
    let timer = Rc::new(slint::Timer::default());
    let test = Rc::new(RefCell::new(None::<MicTest>));
    window.global::<AudioSettings>().on_test_mic(move || {
        let Some(w) = weak.upgrade() else { return };
        let audio = w.global::<AudioSettings>();
        timer.stop();
        audio.set_testing_mic(false);
        audio.set_mic_status("".into());
        if test.borrow_mut().take().is_some() || super::in_call() {
            return;
        }
        let Some((_recorder, events)) = voice_note::mic_test() else {
            audio.set_mic_status(t!("No se pudo abrir el micrófono.").into());
            return;
        };
        *test.borrow_mut() = Some(MicTest::Recording { _recorder, events });
        audio.set_testing_mic(true);
        audio.set_mic_status(t!("Habla ahora. Te escucharás en tres segundos.").into());
        let weak = weak.clone();
        let test = Rc::clone(&test);
        let clock = Rc::downgrade(&timer);
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(60),
            move || {
                let Some(w) = weak.upgrade() else { return };
                let audio = w.global::<AudioSettings>();
                let settings = w.global::<crate::Settings>();
                let mut current = test.borrow_mut();
                let status = if !settings.get_shown()
                    || settings.get_page() != 3
                    || super::in_call()
                    || w.window().is_minimized()
                    || !w.window().is_visible()
                {
                    ""
                } else {
                    match current.as_ref() {
                        Some(MicTest::Recording { events, .. }) => match events.try_recv() {
                            Ok(Event::Done(note)) => {
                                if let Some(player) = Player::start(note.ogg, 10) {
                                    *current = Some(MicTest::Playing(player));
                                    audio.set_mic_status(
                                        t!("Escucha tu voz. El micrófono ya está cerrado.").into(),
                                    );
                                    return;
                                }
                                t!("No se pudo reproducir la prueba.")
                            }
                            Ok(Event::Failed(message)) => message,
                            Ok(Event::Level(_)) | Err(TryRecvError::Empty) => return,
                            Err(TryRecvError::Disconnected) => t!("No se pudo abrir el micrófono."),
                        },
                        Some(MicTest::Playing(player)) => match player.state() {
                            State::Playing => return,
                            State::Ended => t!("Prueba terminada. La grabación se ha descartado."),
                            State::Failed => t!("No se pudo reproducir la prueba."),
                        },
                        None => "",
                    }
                };
                *current = None;
                if let Some(timer) = clock.upgrade() {
                    timer.stop();
                }
                audio.set_testing_mic(false);
                audio.set_mic_status(status.into());
            },
        );
    });
}

fn echo_status(w: &AppWindow) {
    let audio = w.global::<AudioSettings>();
    let message = if !audio.get_echo_on() {
        t!("Cancelación de eco desactivada.")
    } else if !audio.get_in_call() {
        t!(
            "Al abrir el micrófono se probará la cancelación de Windows y, si hace falta, se usará la local."
        )
    } else if crate::audio::native_echo() {
        t!("Windows confirma que la cancelación de eco está activa.")
    } else {
        t!("Cancelación local seleccionada. Se adapta al sonido de los altavoces mientras hablas.")
    };
    audio.set_echo_status(message.into());
}

/// Los valores guardados, en los ajustes de audio (al arrancar y al
/// abrirlos).
pub(super) fn fill(w: &AppWindow) {
    let audio = w.global::<AudioSettings>();
    let noise = denoise::prefs();
    audio.set_noise_level(noise.level.index());
    audio.set_voice_threshold(noise.threshold_db);
    let p = audio_prefs::get();
    audio.set_echo_on(p.echo);
    audio.set_agc_on(p.agc);
    echo_status(w);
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
