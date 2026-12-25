//! Preferencias por evento, independientes de los archivos por persona o servidor.
use super::*;
use crate::bridge::{ShareTarget, UiUpdate};
use slint::{ComponentHandle, Model, VecModel};
use std::sync::LazyLock;

const FILE: &str = "eventos-sonoros.ini";
include!("sound_names.rs");
const COUNT: usize = NAMES.len();

#[path = "sound_make.rs"]
mod make;

/// Familia anterior (los WAV del banco) en vez de la de DisCol.
static OLD_FAMILY: LazyLock<std::sync::atomic::AtomicBool> =
    LazyLock::new(|| make::wants_old(&prefs::read(FILE).unwrap_or_default()).into());

pub(crate) fn old_family() -> bool {
    OLD_FAMILY.load(Ordering::Relaxed)
}

pub(crate) fn set_old_family(old: bool) {
    OLD_FAMILY.store(old, Ordering::Relaxed);
    save(&settings());
}

fn save(settings: &[Setting; COUNT]) {
    let mut text = serialize(settings);
    if old_family() {
        text.push_str(make::OLD_LINE);
        text.push('\n');
    }
    prefs::save(FILE, &text);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Setting {
    on: bool,
    volume: u8,
}

impl Setting {
    fn gain(self, preview: bool) -> f32 {
        if preview || self.on {
            f32::from(self.volume) / 100.
        } else {
            0.
        }
    }
}

fn parse(text: &str) -> [Setting; COUNT] {
    let mut settings = std::array::from_fn(|i| Setting {
        on: i < 15,
        volume: 100,
    });
    for line in text.lines() {
        if let Some((name, value)) = line.split_once('=')
            && let Some(i) = NAMES.iter().position(|&key| name == key)
            && let Some((on, volume)) = value.split_once(',')
            && matches!(on, "0" | "1")
            && let Ok(volume @ 0..=100) = volume.parse::<u8>()
        {
            settings[i] = Setting {
                on: on == "1",
                volume,
            };
        }
    }
    settings
}

fn serialize(settings: &[Setting; COUNT]) -> String {
    NAMES
        .iter()
        .zip(settings)
        .map(|(name, s)| format!("{name}={},{}\n", u8::from(s.on), s.volume))
        .collect()
}

static SETTINGS: LazyLock<Mutex<[Setting; COUNT]>> =
    LazyLock::new(|| Mutex::new(parse(&prefs::read(FILE).unwrap_or_default())));

fn settings() -> MutexGuard<'static, [Setting; COUNT]> {
    SETTINGS.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn connect(w: &crate::AppWindow) {
    let f = w.global::<crate::Feedback>();
    let initial = *settings();
    f.set_enabled(std::rc::Rc::new(VecModel::from(initial.map(|s| s.on).to_vec())).into());
    f.set_volumes(
        std::rc::Rc::new(VecModel::from(
            initial.map(|s| i32::from(s.volume)).to_vec(),
        ))
        .into(),
    );
    let weak = w.as_weak();
    f.on_change(move |index, value| {
        let Some(w) = weak.upgrade() else { return };
        let i = index as usize;
        let state = {
            let mut state = settings();
            let Some(s) = state.get_mut(i) else { return };
            match value {
                -1 => s.on = !s.on,
                0..=100 => s.volume = value as u8,
                _ => return,
            }
            *state
        };
        let f = w.global::<crate::Feedback>();
        if value == -1 {
            f.get_enabled().set_row_data(i, state[i].on);
        } else {
            f.get_volumes().set_row_data(i, value);
        }
        save(&state);
    });
    f.on_play(|i| event(i as usize, false));
    f.on_listen(|i| event(i as usize, true));
}

#[path = "sound_calls.rs"]
pub(crate) mod calls;

// Solo se copia (o se sintetiza) lo que se va a reproducir.
fn asset(i: usize) -> Option<Arc<[u8]>> {
    if !old_family()
        && let Some(wav) = make::wav(i)
    {
        return Some(wav.into());
    }
    let bank: [Option<&'static [u8]>; COUNT] = include!(concat!(env!("OUT_DIR"), "/sound_bank.rs"));
    bank.get(i).copied().flatten().map(Arc::from)
}

fn fallback(i: usize) -> Cue {
    match i {
        0 | 1 => Cue::Chime(6),
        2 => Cue::Join,
        3 | 12 | 14 => Cue::PeerLeave,
        4 => Cue::Leave,
        5 => Cue::Mute,
        6 => Cue::Unmute,
        7 => Cue::Deafen,
        8 => Cue::Undeafen,
        10 => Cue::Chime(3),
        11 | 15 => Cue::Chime(1),
        13 => Cue::PeerJoin,
        16 => Cue::Chime(7),
        _ => Cue::Chime(0),
    }
}

fn source(i: usize, wav: Option<Arc<[u8]>>) -> Source {
    if let Some(clip) = wav.and_then(Clip::open) {
        return Source::Clip(clip);
    }
    if i == 0 {
        return Source::Ring(0);
    }
    let mut player = CuePlayer::new();
    player.play(fallback(i));
    Source::Cue(player)
}

fn event(i: usize, preview: bool) {
    let Some(s) = settings().get(i).copied() else {
        return;
    };
    let gain = s.gain(preview);
    if gain == 0. || crate::guard::hidden() {
        return;
    }
    let master = if !preview && matches!(i, 1..=8) {
        audio_prefs::cue_gain().unwrap_or_default()
    } else {
        f32::from(audio_prefs::get().cue_volume) / 100.
    };
    spawn(gain * master, move || Some(source(i, asset(i))));
}

pub(crate) fn outgoing() {
    event(1, false);
}

pub(crate) fn on_update(update: &UiUpdate) {
    use std::sync::atomic::AtomicBool;
    static LIVE: AtomicBool = AtomicBool::new(false);
    match update {
        UiUpdate::Sent { .. } => event(11, false),
        UiUpdate::SendFailed { .. } | UiUpdate::Error(_) => event(12, false),
        UiUpdate::Sharing {
            target: ShareTarget::Screen,
            on,
        } if LIVE.swap(*on, Ordering::Relaxed) != *on => event(if *on { 13 } else { 14 }, false),
        _ => {}
    }
}

/// Devuelve true si el aviso debe pedir el sonido del sistema.
pub(crate) fn notification(mention: bool, own: Option<Choice>) -> bool {
    let i = if mention { 10 } else { 9 };
    let gain = settings()[i].gain(false);
    if gain == 0. {
        return false;
    }
    let master = f32::from(audio_prefs::get().cue_volume) / 100.;
    match own {
        Some(Choice::Silent) => return false,
        Some(choice) => spawn(gain * master, move || Source::of(&choice)),
        None => {
            let wav = asset(i);
            if wav.is_none() && gain == 1. {
                return true;
            }
            spawn(gain * master, move || Some(source(i, wav)));
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_independent_and_preview_ignores_only_the_switch() {
        let s = parse("entrar=0,35\nsalir=1,101\nerror=2,0\nunknown=0,75");
        assert_eq!(s[2].gain(false), 0.);
        assert_eq!(s[2].gain(true), 0.35);
        assert_eq!(s[3].gain(false), 1.);
        assert_eq!(s[12].gain(false), 1.);
        assert!(!s[15].on && !s[16].on);
        assert_eq!(parse(&serialize(&s)), s);
    }

    #[test]
    fn supplied_wav_takes_precedence_over_the_synthetic_ring() {
        let wav = super::super::tests::wav(0.2);
        let mut player = source(0, Some(wav.into()));
        assert!(matches!(&player, Source::Clip(_)));
        let mut frame = [0.; 2 * FRAME_SAMPLES];
        assert!(player.frame(&mut frame, 0.5));
        assert!(frame.iter().any(|v| v.abs() > 0.01));
    }

    #[test]
    fn missing_or_bad_wav_has_a_finite_preview() {
        for i in 0..COUNT {
            let mut player = source(i, Some(Arc::from([0u8; 8])));
            let mut frame = [0.; 2 * FRAME_SAMPLES];
            assert!(player.frame(&mut frame, 1.));
            assert!((0..250).any(|_| !player.frame(&mut frame, 1.)));
        }
    }
}
