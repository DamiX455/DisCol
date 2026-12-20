//! Mensajes de voz en la ventana: la barra de grabación y las notas de los
//! mensajes. Une el global `VoiceNotes` con `crate::voice_note` (audio) y la
//! red (`MediaOp`). En reposo no guarda nada.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dl_core::cdn;
use dl_core::media::{self, ATTACH_FILES, SEND_MESSAGES, SEND_VOICE_MESSAGES};
use dl_core::model::Attachment;
use slint::{ComponentHandle, Timer, TimerMode};

use super::{Controller, channel_name, composer_lock, current, is_pending_id, lock};
use crate::VoiceNotes as Ui;
use crate::bridge::{UiCommand, UiUpdate};
use crate::net::{MediaOp, MediaReply};
use crate::voice_note::{self, Event, MAX_FRAMES, Note, Player, Recorder, State as Playing};

/// Barras de la grabación en el editor; en un mensaje, las de la nota.
const BARS: usize = 60;
/// Con un clic no se baja más que esto.
const MAX_NOTE: usize = 8 * 1024 * 1024;
/// La nota grabada aquí, en `VoiceNotes.playing`.
const OWN: &str = "nota";
const POLL: Duration = Duration::from_millis(100);

#[derive(Default)]
struct State {
    recorder: Option<Recorder>,
    levels: Vec<u8>,
    note: Option<Note>,
    sending: bool,
    /// Conversación de la grabación en curso, lista o enviándose.
    channel: u64,
    /// Lo que suena: su id, sus bytes y el reproductor.
    playing: String,
    data: Option<Arc<[u8]>>,
    player: Option<Player>,
    /// Descarga en camino de lo que debe sonar.
    waiting: Option<u32>,
    /// Décimas; 0 es el valor inicial (1×).
    speed: u8,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static POLLING: Timer = Timer::default();
    static TAG: Cell<u32> = const { Cell::new(0) };
}

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Etiqueta nueva para una petición de medios (nunca 0).
pub(super) fn next_tag() -> u32 {
    TAG.with(|t| {
        t.set(t.get().wrapping_add(1).max(1));
        t.get()
    })
}

/// Las barras de la onda como un trazo: 4 px cada una, 24 de alto.
pub(super) fn wave_path(points: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(points.len() * 12);
    for (i, &p) in points.iter().enumerate() {
        let h = 2. + f32::from(p) / 255. * 20.;
        let _ = write!(out, "M{} {:.1}v{h:.1}", i * 4 + 2, 12. - h / 2.);
    }
    out
}

pub(super) fn clock(ms: u32) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Lo que un mensaje guarda de su nota de voz.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VoiceData {
    pub id: u64,
    pub ms: u32,
    pub wave: Box<[u8; media::WAVE]>,
}

pub(super) fn voice_data(a: &Attachment) -> Option<VoiceData> {
    Some(VoiceData {
        id: a.id,
        ms: a.voice_ms?,
        wave: a.wave.clone()?,
    })
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let g = ctrl.window.global::<Ui>();
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    g.on_start(move || on(&start));
    let on = with.clone();
    g.on_stop(move || {
        on(&|_| {
            state(|s| {
                if let Some(r) = &s.recorder {
                    r.finish();
                }
            })
        });
    });
    let on = with.clone();
    g.on_discard(move || on(&discard));
    let weak = Rc::downgrade(ctrl);
    g.on_send(move |reply| weak.upgrade().is_some_and(|c| send(&c, &reply)));
    let on = with.clone();
    g.on_play(move |id, url| on(&|c| play(c, &id, &url)));
    let on = with.clone();
    g.on_seek(move |part| {
        on(&|c| {
            state(|s| {
                if let Some(p) = &s.player {
                    p.seek(part);
                }
            });
            poll(c);
        });
    });
    g.on_next_speed(move || with(&next_speed));
}

// ---------------------------------------------------------------- grabar

/// Por qué no se puede grabar aquí.
fn block(c: &Controller, channel: u64) -> Option<&'static str> {
    let s = lock(&c.store);
    if let Some(locked) = composer_lock(&s, channel) {
        return Some(locked);
    }
    let me = s.me().id;
    let guild = s
        .channel_ref(channel)
        .and_then(|ch| ch.guild)
        .and_then(|g| s.guilds().iter().find(|x| x.id == g));
    if !media::allowed_in(guild, channel, me, SEND_MESSAGES | ATTACH_FILES) {
        return Some(t!("No tienes permiso para enviar archivos en este canal"));
    }
    (!media::allowed_in(guild, channel, me, SEND_VOICE_MESSAGES))
        .then_some(t!("Este canal no admite mensajes de voz"))
}

fn start(c: &Controller) {
    let Some(channel) = c.state.borrow().open else {
        return;
    };
    let busy = state(|s| {
        (s.recorder.is_some() || s.note.is_some() || s.sending).then_some((s.channel, s.sending))
    });
    if let Some((other, sending)) = busy {
        if other != channel {
            let name = channel_name(&lock(&c.store), other).unwrap_or_default();
            c.show_error(&if sending {
                t!("Espera a que se envíe el mensaje de voz anterior.").to_owned()
            } else {
                tf!("Tienes un mensaje de voz sin enviar en {}.", name)
            });
        }
        return;
    }
    if let Some(cause) = block(c, channel) {
        c.show_error(&format!("{cause}."));
        return;
    }
    stop_playing(c);
    let generation = c.generation;
    let recorder = voice_note::record(move |e| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                recorded(&c, e);
            }
        });
    });
    if recorder.is_none() {
        c.show_error(t!("No se pudo empezar a grabar."));
        return;
    }
    state(|s| {
        s.recorder = recorder;
        s.channel = channel;
        s.levels = Vec::new();
    });
    show(c, Some(channel));
}

fn recorded(c: &Controller, event: Event) {
    // Se canceló mientras llegaba.
    if state(|s| s.recorder.is_none()) {
        return;
    }
    match event {
        Event::Level(point) => state(|s| s.levels.push(point)),
        Event::Done(note) => state(|s| {
            s.recorder = None;
            s.levels = Vec::new();
            s.note = Some(note);
        }),
        Event::Failed(text) => {
            state(|s| *s = std::mem::take(s).without_note());
            c.show_error(text);
        }
    }
    show(c, c.state.borrow().open);
}

impl State {
    fn without_note(mut self) -> Self {
        self.recorder = None;
        self.levels = Vec::new();
        self.note = None;
        self.sending = false;
        self.channel = 0;
        self
    }
}

fn discard(c: &Controller) {
    if state(|s| s.sending) {
        return;
    }
    if state(|s| s.playing == OWN) {
        stop_playing(c);
    }
    state(|s| *s = std::mem::take(s).without_note());
    show(c, c.state.borrow().open);
}

/// La barra del editor para la conversación `open`.
fn show(c: &Controller, open: Option<u64>) {
    let g = c.window.global::<Ui>();
    let (phase, ms, points) = state(|s| {
        if open != Some(s.channel) {
            (0, 0, Vec::new())
        } else if s.recorder.is_some() {
            let from = s.levels.len().saturating_sub(BARS);
            let ms = u32::try_from(s.levels.len() * 100).unwrap_or(0);
            (1, ms, s.levels[from..].to_vec())
        } else if let Some(n) = &s.note {
            let phase = if s.sending { 3 } else { 2 };
            (phase, n.ms, stretch(&n.wave))
        } else {
            (0, 0, Vec::new())
        }
    });
    g.set_phase(phase);
    g.set_wave(wave_path(&points).into());
    let mut text = clock(ms);
    // El último minuto se avisa: al llegar al tope se corta solo.
    let left = (MAX_FRAMES as u32 * 20).saturating_sub(ms);
    if phase == 1 && left < 60_000 {
        text = format!("−{}", clock(left));
    }
    g.set_clock(text.into());
}

/// La onda entera en [`BARS`] barras.
fn stretch(wave: &[u8]) -> Vec<u8> {
    if wave.is_empty() {
        return Vec::new();
    }
    if wave.len() >= BARS {
        return media::resample_wave(wave, BARS);
    }
    (0..BARS).map(|i| wave[i * wave.len() / BARS]).collect()
}

fn send(c: &Controller, reply: &str) -> bool {
    if is_pending_id(reply) {
        c.show_error(t!(super::NOT_SENT_YET));
        return false;
    }
    let op = state(|s| {
        let n = s.note.as_ref().filter(|_| !s.sending)?;
        Some(MediaOp::Note {
            channel: s.channel,
            ogg: Arc::clone(&n.ogg),
            ms: n.ms,
            wave: n.wave.clone(),
            reply_to: reply.parse().ok(),
        })
    });
    let Some(op) = op else {
        return false;
    };
    stop_playing(c);
    if !c.command(UiCommand::Media(op)) {
        return false;
    }
    state(|s| s.sending = true);
    show(c, c.state.borrow().open);
    true
}

// ------------------------------------------------------------- reproducir

fn play(c: &Controller, id: &str, url: &str) {
    // Lo mismo otra vez: pausa o sigue.
    let same = state(|s| {
        if s.playing != id {
            return false;
        }
        if let Some(p) = &s.player {
            p.set_paused(!p.paused());
        }
        s.player.is_some() || s.waiting.is_some()
    });
    if same {
        poll(c);
        return;
    }
    stop_playing(c);
    if id == OWN {
        let data = state(|s| s.note.as_ref().map(|n| Arc::clone(&n.ogg)));
        state(|s| s.playing = id.to_owned());
        if let Some(data) = data {
            begin(c, data);
        }
        return;
    }
    if !cdn::allowed(url) {
        c.show_error(t!("Este mensaje de voz no se puede descargar."));
        return;
    }
    let tag = next_tag();
    if !c.command(UiCommand::Media(MediaOp::File {
        tag,
        url: url.to_owned(),
        max: MAX_NOTE,
        sticky: true,
    })) {
        return;
    }
    state(|s| {
        s.playing = id.to_owned();
        s.waiting = Some(tag);
    });
    let g = c.window.global::<Ui>();
    g.set_playing(id.into());
    g.set_loading(true);
    g.set_paused(false);
    g.set_progress(0.);
}

/// Ya están los bytes de lo que debe sonar.
fn begin(c: &Controller, data: Arc<[u8]>) {
    let ok = state(|s| {
        s.waiting = None;
        s.player = Player::start(Arc::clone(&data), s.speed.max(10));
        s.data = Some(data);
        s.player.is_some()
    });
    if !ok {
        stop_playing(c);
        c.show_error(t!("No se pudo reproducir el mensaje de voz."));
        return;
    }
    let g = c.window.global::<Ui>();
    g.set_loading(false);
    g.set_playing(state(|s| s.playing.clone()).into());
    poll(c);
    let generation = c.generation;
    POLLING.with(|t| {
        t.start(TimerMode::Repeated, POLL, move || {
            match current().filter(|c| c.generation == generation) {
                Some(c) => poll(&c),
                None => POLLING.with(Timer::stop),
            }
        });
    });
}

/// Pasa al global por dónde va lo que suena.
fn poll(c: &Controller) {
    let now = state(|s| {
        s.player
            .as_ref()
            .map(|p| (p.position(), p.paused(), p.state()))
    });
    let Some(((part, ms), paused, playing)) = now else {
        return;
    };
    match playing {
        Playing::Playing => {
            let g = c.window.global::<Ui>();
            g.set_progress(part);
            g.set_position(clock(ms).into());
            g.set_paused(paused);
        }
        Playing::Ended => stop_playing(c),
        Playing::Failed => {
            stop_playing(c);
            c.show_error(t!("No se pudo usar el altavoz para el mensaje de voz."));
        }
    }
}

fn stop_playing(c: &Controller) {
    POLLING.with(Timer::stop);
    state(|s| {
        s.player = None;
        s.data = None;
        s.waiting = None;
        s.playing = String::new();
    });
    let g = c.window.global::<Ui>();
    g.set_playing("".into());
    g.set_loading(false);
    g.set_paused(false);
    g.set_progress(0.);
    g.set_position("0:00".into());
}

fn next_speed(c: &Controller) {
    let (speed, label) = state(|s| {
        let next = match s.speed.max(10) {
            10 => (15, "1,5×"),
            15 => (20, "2×"),
            _ => (10, "1×"),
        };
        s.speed = next.0;
        if let Some(p) = &s.player {
            p.set_speed(next.0);
        }
        next
    });
    debug_assert!(speed >= 10);
    c.window.global::<Ui>().set_speed(label.into());
}

// ---------------------------------------------------------------- sucesos

pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    let UiUpdate::Media(reply) = u else {
        return false;
    };
    match reply {
        MediaReply::Note(result) => {
            match result {
                Ok(()) => state(|s| *s = std::mem::take(s).without_note()),
                Err(text) => {
                    state(|s| s.sending = false);
                    c.show_error(&tf!("No se pudo enviar el mensaje de voz: {}", text));
                }
            }
            show(c, c.state.borrow().open);
            true
        }
        MediaReply::File { tag, body } if state(|s| s.waiting == Some(*tag)) => {
            match body {
                Some(data) => begin(c, Arc::clone(data)),
                None => {
                    stop_playing(c);
                    c.show_error(t!("No se pudo descargar el mensaje de voz."));
                }
            }
            true
        }
        _ => false,
    }
}

/// Otra conversación: lo que se grababa queda listo en la suya.
pub(super) fn conversation_changed(c: &Controller, open: Option<u64>) {
    state(|s| {
        if let Some(r) = &s.recorder {
            r.finish();
        }
    });
    stop_playing(c);
    show(c, open);
}

/// El otro chat en paralelo pasó a ser el activo: se deja de grabar (su
/// barra ya no se ve), pero lo que suena sigue.
pub(super) fn pane_changed(c: &Controller, open: Option<u64>) {
    state(|s| {
        if let Some(r) = &s.recorder {
            r.finish();
        }
    });
    show(c, open);
}

/// La ventana se esconde: nada de micrófono ni de altavoz.
pub(super) fn hidden(c: &Controller) {
    conversation_changed(c, c.state.borrow().open);
}

/// Acciones de la app falsa, sin clics.
#[cfg(feature = "mock")]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // solo la app falsa
pub enum NoteScript {
    Record,
    Stop,
    PlayOwn,
    Send,
    Discard,
    /// La nota más nueva de la conversación.
    PlayLast,
    Speed,
}

#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn note_script(action: NoteScript) {
    let Some(c) = current() else {
        return;
    };
    let g = c.window.global::<Ui>();
    match action {
        NoteScript::Record => g.invoke_start(),
        NoteScript::Stop => g.invoke_stop(),
        NoteScript::PlayOwn => g.invoke_play(OWN.into(), "".into()),
        NoteScript::Send => {
            g.invoke_send("".into());
        }
        NoteScript::Discard => g.invoke_discard(),
        NoteScript::Speed => g.invoke_next_speed(),
        NoteScript::PlayLast => {
            let last = c.state.borrow().data.iter().rev().find_map(|r| {
                r.attachments
                    .iter()
                    .find_map(|a| a.voice.as_ref().map(|v| (v.id.to_string(), a.url.clone())))
            });
            if let Some((id, url)) = last {
                play(&c, &id, &url);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_bars_stay_inside() {
        assert_eq!(wave_path(&[0, 255]), "M2 11.0v2.0M6 1.0v22.0");
        assert_eq!(stretch(&[]).len(), 0);
        assert_eq!(stretch(&[1, 2, 3]).len(), BARS);
        assert_eq!(stretch(&[7; 500]).len(), BARS);
    }

    #[test]
    fn clock_text() {
        assert_eq!((clock(999), clock(61_500)), ("0:00".into(), "1:01".into()));
    }

    #[test]
    fn tags_differ() {
        assert_ne!(next_tag(), next_tag());
    }
}
