//! Panel del soundboard durante una llamada: sonidos del servidor, de
//! Discord y de los demás servidores. Las listas se piden al abrirlo y se
//! sueltan al cerrarlo; el audio va por `crate::soundboard`.

use std::cell::RefCell;
use std::rc::Rc;

use dl_core::media::{self, Sound};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::voice_notes::next_tag;
use super::{Controller, ImageReq, emoji_req_side, lock, selector};
use crate::bridge::{UiCommand, UiUpdate};
use crate::compose;
use crate::net::{MediaOp, MediaReply};
use crate::{SoundCell, Soundboard as Ui, audio_prefs, video_quality};

const EMOJI_SIDE: u32 = 22;

#[derive(Default)]
struct State {
    open: bool,
    /// La llamada: su canal y su servidor (`None`: privada).
    channel: u64,
    guild: Option<u64>,
    query: String,
    sources: Vec<u64>,
    source: u64,
    lists: Vec<(u64, Vec<Sound>)>,
    waiting: Option<(u32, u64)>,
    /// Lo que se ve, en orden, y por qué no se puede usar.
    shown: Vec<(Sound, &'static str)>,
    blocked: &'static str,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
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
    g.on_toggle(move || on(&toggle));
    let on = with.clone();
    g.on_pick_source(move |i| {
        on(&|c| {
            state(|s| {
                if let Some(&id) = usize::try_from(i).ok().and_then(|i| s.sources.get(i)) {
                    s.source = id;
                }
            });
            fill(c);
        });
    });
    let on = with.clone();
    g.on_search(move |q| {
        on(&|c| {
            state(|s| s.query = q.trim().to_owned());
            fill(c);
        });
    });
    let on = with.clone();
    g.on_play(move |i| on(&|c| play(c, usize::try_from(i).unwrap_or(usize::MAX))));
    g.on_prefs_changed(move |audible, volume| {
        audio_prefs::set_board(audible, u8::try_from(volume.clamp(0, 100)).unwrap_or(100));
        with(&prefs);
    });
}

fn prefs(c: &Controller) {
    let p = audio_prefs::get();
    let g = c.window.global::<Ui>();
    g.set_audible(p.board);
    g.set_volume(i32::from(p.board_volume));
}

fn toggle(c: &Controller) {
    if state(|s| s.open) {
        close(c);
        return;
    }
    let Some(channel) = c.panel.borrow().channel else {
        return;
    };
    let (guild, blocked) = {
        let s = lock(&c.store);
        let guild = s.channel_ref(channel).and_then(|ch| ch.guild);
        let full = guild.and_then(|g| s.guilds().iter().find(|x| x.id == g));
        (guild, media::board_block(full, channel, s.me().id))
    };
    let (ids, names) = selector::sources(c, guild);
    state(|s| {
        *s = State {
            open: true,
            channel,
            guild,
            source: ids[0],
            sources: ids,
            blocked: blocked.unwrap_or(""),
            ..State::default()
        };
    });
    let g = c.window.global::<Ui>();
    g.set_sources(ModelRc::new(VecModel::from(names)));
    g.set_source(0);
    g.set_blocked(blocked.unwrap_or("").into());
    prefs(c);
    g.set_shown(true);
    fill(c);
}

fn close(c: &Controller) {
    if !state(std::mem::take).open {
        return;
    }
    let g = c.window.global::<Ui>();
    g.set_shown(false);
    g.set_cells(ModelRc::default());
    g.set_sources(ModelRc::default());
    g.set_status("".into());
}

/// La lista del origen elegido; si falta, se pide.
fn fill(c: &Controller) {
    let (source, known) = state(|s| (s.source, s.lists.iter().any(|l| l.0 == s.source)));
    if !known {
        let tag = next_tag();
        let req = if source == 0 {
            media::default_sounds()
        } else {
            media::guild_sounds(source)
        };
        let sent = c.command(UiCommand::Media(MediaOp::List { tag, req }));
        state(|s| {
            s.waiting = sent.then_some((tag, source));
            s.shown = Vec::new();
        });
        show(c, if sent { t!("Cargando…") } else { "" });
        return;
    }
    let empty = {
        let store = lock(&c.store);
        let nitro = video_quality::premium_type();
        state(|s| {
            let guild = s
                .guild
                .and_then(|g| store.guilds().iter().find(|x| x.id == g));
            let list = s.lists.iter().find(|l| l.0 == s.source);
            let list = list.map_or(&[][..], |l| &l.1);
            let me = store.me().id;
            s.shown = list
                .iter()
                .filter(|x| compose::rank(&s.query, &x.name).is_some())
                .map(|x| {
                    let blocked = media::sound_block(x, guild, s.channel, me, nitro);
                    (x.clone(), blocked.unwrap_or(""))
                })
                .collect();
            if list.is_empty() {
                t!("Este servidor no tiene sonidos.")
            } else if s.shown.is_empty() {
                t!("Ningún sonido coincide.")
            } else if s.shown.iter().all(|x| !x.1.is_empty()) {
                // La causa común, a la vista sin pasar el ratón.
                s.shown[0].1
            } else {
                ""
            }
        })
    };
    show(c, empty);
}

fn show(c: &Controller, status: &str) {
    let scale = c.scale();
    let mut missing: Vec<ImageReq> = Vec::new();
    let cells: Vec<SoundCell> = state(|s| {
        let mut cache = c.images.borrow_mut();
        s.shown
            .iter()
            .map(|(x, blocked)| SoundCell {
                name: x.name.as_str().into(),
                emoji: if x.emoji_id.is_some() {
                    "".into()
                } else {
                    x.emoji.as_str().into()
                },
                image: x
                    .emoji_id
                    .and_then(|id| emoji_req_side(id, EMOJI_SIDE, scale))
                    .and_then(|r| {
                        let found = cache.get(&r.key).map(|px| px.image());
                        if found.is_none() {
                            missing.push(r);
                        }
                        found
                    })
                    .unwrap_or_default(),
                blocked: (*blocked).into(),
            })
            .collect()
    });
    let g = c.window.global::<Ui>();
    g.set_cells(ModelRc::new(VecModel::from(cells)));
    g.set_status(status.into());
    c.request(missing);
}

fn play(c: &Controller, index: usize) {
    let op = state(|s| {
        let (sound, blocked) = s.shown.get(index)?;
        (blocked.is_empty() && s.blocked.is_empty()).then_some(MediaOp::Sound {
            channel: s.channel,
            sound: sound.id,
            guild: sound.guild,
        })
    });
    if let Some(op) = op {
        c.command(UiCommand::Media(op));
    }
}

pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    let UiUpdate::Media(MediaReply::List { tag, body }) = u else {
        return false;
    };
    let Some((_, source)) = state(|s| s.waiting.take_if(|w| w.0 == *tag)) else {
        return false;
    };
    let guild = (source != 0).then_some(source);
    match body {
        Ok(b) => match media::parse_sounds(b, guild) {
            Some(list) => {
                state(|s| s.lists.push((source, list)));
                fill(c);
            }
            None => show(c, t!("La respuesta de Discord no se pudo leer.")),
        },
        Err(text) => show(c, &tf!("No se pudo cargar: {}", text)),
    }
    true
}

/// Llegó alguna imagen: puede ser el emoji de un sonido.
pub(super) fn refresh_images(c: &Controller) {
    if state(|s| s.open && s.shown.iter().any(|x| x.0.emoji_id.is_some())) {
        let status = c.window.global::<Ui>().get_status();
        show(c, &status);
    }
}

/// La llamada cambió: el panel es de la que había.
pub(super) fn call_changed(c: &Controller) {
    let now = c.panel.borrow().channel;
    if now.is_none() {
        crate::soundboard::clear();
    }
    if state(|s| s.open && now != Some(s.channel)) {
        close(c);
    }
}

/// La ventana se esconde.
pub(super) fn hidden(c: &Controller) {
    close(c);
}

/// Acciones de la app falsa, sin clics.
#[cfg(feature = "mock")]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // solo la app falsa
pub enum BoardScript {
    Toggle,
    Source(i32),
    Play(usize),
}

#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn board_script(action: BoardScript) {
    let Some(c) = super::current() else {
        return;
    };
    let g = c.window.global::<Ui>();
    match action {
        BoardScript::Toggle => toggle(&c),
        BoardScript::Source(i) => {
            g.set_source(i);
            g.invoke_pick_source(i);
        }
        BoardScript::Play(i) => play(&c, i),
    }
}
