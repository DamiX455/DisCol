//! Inicio: los widgets, su orden y lo que enseña cada uno.
//!
//! Con el inicio cerrado aquí no queda nada: ni modelos, ni avatares, ni
//! temporizadores. Abierto, los cambios de la cuenta lo rehacen una vez por
//! ráfaga. Las notas viven en `notas.txt`, en este PC, y no salen de él.

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::rc::Rc;
use std::time::Duration;

use dl_core::relationships::RelKind;
use dl_core::social_ops::InboxMessage;
use dl_core::store::Store;
use dl_core::text::display_line;
use dl_home::board::{self, Board, Kind, Size};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, VecModel};

use super::super::social::{self, avatar_image};
use super::super::{
    Controller, Selection, current, extras, format_time, inbox, initials, lock, menu, now_ms,
    open_title, snowflake_ms, user_info,
};
use super::{change, peek, prefs};
use crate::bridge::{SocialOp, SocialReply, UiCommand, UiUpdate};
use crate::{HomeFriend, HomeLine, HomeMention, HomeOps, InboxOps, LockOps, Theme, WidgetItem};

const NOTES: &str = "notas.txt";
/// Lo mismo que admite el editor de las notas.
const MAX_NOTES: usize = 4000;
/// Ancho cómodo de una celda y hueco entre ellas, como en `home.slint`.
const CELL: f32 = 190.;
const GAP: f32 = 14.;
const MAX_FRIENDS: usize = 12;
const MAX_MENTIONS: usize = 6;
/// Renglones de la última conversación.
const LINES: usize = 3;
/// Los mensajes llegan a ráfagas.
const SETTLE: Duration = Duration::from_millis(400);

#[derive(Default)]
struct State {
    /// La última conversación y lo que se sabe de ella.
    chat: Option<u64>,
    seq: u32,
    lines: Vec<peek::Line>,
    /// `lines` sale de lo que DisCol tiene en memoria, no de lo que contestó
    /// Discord.
    cached: bool,
    /// Lo que hay guardado en `notas.txt`.
    notes: String,
    friends: Vec<u64>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static WIDGETS: RefCell<Rc<VecModel<WidgetItem>>> = RefCell::default();
    static ARMED: Cell<bool> = const { Cell::new(false) };
    /// Abierto por «Abrir DisCol en el inicio»: volver a los chats de la
    /// última vez no lo cierra.
    static STARTING: Cell<bool> = const { Cell::new(false) };
}

fn ops(c: &Controller) -> HomeOps<'_> {
    c.window.global::<HomeOps>()
}

pub(super) fn connect(c: &Rc<Controller>) {
    let g = ops(c);
    STATE.set(State {
        notes: crate::prefs::read(NOTES)
            .map(|s| clip(&s).to_owned())
            .unwrap_or_default(),
        ..State::default()
    });
    g.set_notes(STATE.with_borrow(|s| s.notes.as_str().into()));
    WIDGETS.set(Rc::new(VecModel::default()));
    g.set_widgets(ModelRc::from(WIDGETS.with_borrow(Rc::clone)));
    let weak = Rc::downgrade(c);
    g.on_act(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            act(&c, &what, &arg);
        }
    });
    let weak = Rc::downgrade(c);
    g.on_fit(move |width| {
        if let Some(c) = weak.upgrade() {
            fit(&c, width);
        }
    });
    let weak = Rc::downgrade(c);
    g.on_drop(move |id, x, y| {
        let Some(c) = weak.upgrade() else { return };
        let columns = columns_of(&c);
        let moved = Kind::from_key(&id).is_some_and(|kind| {
            change(|p| match p.board.target(kind, x, y, columns) {
                Some(to) => p.board.shift(kind, to),
                None => false,
            })
        });
        if moved {
            place(&c);
        }
    });
    g.on_save_notes(|text| save_notes(&text));
    g.on_clip_notes(|text| match clip(&text) {
        // Lo normal: cabe, y no se copia.
        kept if kept.len() == text.len() => text,
        kept => kept.into(),
    });
    g.on_notes_left(|text| MAX_NOTES.saturating_sub(text.chars().count()) as i32);
    settings(c);
    place(c);
    let first = prefs(|p| p.home && p.home_first);
    STARTING.set(first);
    g.set_open(first);
    if first {
        fill(c);
    }
}

fn settings(c: &Controller) {
    let g = ops(c);
    prefs(|p| {
        g.set_enabled(p.home);
        g.set_first(p.home_first);
    });
}

fn act(c: &Controller, what: &str, arg: &str) {
    let g = ops(c);
    let id: Option<u64> = arg.parse().ok();
    let kind = Kind::from_key(arg);
    match (what, id, kind) {
        ("show", ..) => show(c),
        ("hide", ..) => close(c),
        ("enabled", ..) => {
            change(|p| p.home = !p.home);
            settings(c);
            if !g.get_enabled() {
                close(c);
            }
        }
        ("first", ..) => {
            change(|p| p.home_first = !p.home_first);
            settings(c);
        }
        ("edit", ..) => g.set_editing(true),
        ("done", ..) => {
            g.set_editing(false);
            order(c);
        }
        // Cada cambio ya se guardó; esto cierra el arrastre.
        ("save", ..) => super::save(),
        ("add", _, Some(kind)) => edit(c, |b| b.add(kind)),
        ("remove", _, Some(kind)) => edit(c, |b| b.remove(kind)),
        ("size", _, Some(kind)) => edit(c, |b| b.resize(kind)),
        ("reset", ..) => edit(c, |b| {
            *b = Board::default();
            true
        }),
        ("open-chat", ..) => {
            if let Some(ch) = STATE.with_borrow(|s| s.chat) {
                menu::go_to(c, ch);
            }
        }
        ("channel", Some(ch), _) => {
            menu::go_to(c, ch);
            c.window.invoke_focus_composer();
        }
        ("friend", Some(user), _) => {
            close(c);
            social::message(c, user, false);
        }
        ("mentions", ..) => {
            let inbox = c.window.global::<InboxOps>();
            if !inbox.get_open() {
                inbox.set_tab(0);
                inbox::action(c, "toggle", "");
            }
        }
        ("friends", ..) => {
            close(c);
            c.select(Selection::Dms);
        }
        _ => {}
    }
}

// ---------------------------------------------------------- abrir y cerrar

fn show(c: &Controller) {
    let g = ops(c);
    if !g.get_enabled() || c.window.global::<LockOps>().get_shown() {
        return;
    }
    peek::close(c);
    c.close_picker();
    g.set_editing(false);
    order(c);
    g.set_open(true);
    fill(c);
    super::wake(c);
}

/// El usuario va a una conversación.
pub(super) fn leave(c: &Controller) {
    if ops(c).get_open() && !STARTING.get() {
        close(c);
    }
}

/// `leave-home` de Slint ya pudo apagar `open`: se suelta todo igual.
fn close(c: &Controller) {
    let g = ops(c);
    STARTING.set(false);
    g.set_open(false);
    g.set_editing(false);
    release(c);
    // Lo que había debajo vuelve a verse: se marca como leído como siempre.
    let generation = c.generation;
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            c.focus_gained();
        }
    });
}

fn release(c: &Controller) {
    let g = ops(c);
    // Lo escrito justo antes de salir también se guarda.
    save_notes(&g.get_notes());
    STATE.with_borrow_mut(|s| {
        s.chat = None;
        s.seq = 0;
        (s.lines, s.cached) = (Vec::new(), false);
        s.friends = Vec::new();
    });
    g.set_friends(ModelRc::default());
    g.set_mentions(ModelRc::default());
    g.set_chat_lines(ModelRc::default());
    g.set_chat_avatar(Image::default());
}

pub(super) fn hidden(c: &Controller) {
    if ops(c).get_open() {
        release(c);
    }
}

pub(super) fn shown(c: &Controller) {
    if ops(c).get_open() {
        fill(c);
    }
}

// ---------------------------------------------------------------- widgets

fn columns_of(c: &Controller) -> usize {
    ops(c).get_columns().clamp(2, 6) as usize
}

fn fit(c: &Controller, width: i32) {
    let g = ops(c);
    let zoom = c.window.global::<Theme>().get_zoom().max(1.);
    let columns = board::columns(width as f32, CELL * zoom, GAP) as i32;
    if columns != g.get_columns() {
        g.set_columns(columns);
        place(c);
    }
}

fn edit(c: &Controller, f: impl FnOnce(&mut Board) -> bool) {
    if change(|p| f(&mut p.board)) {
        place(c);
    }
}

fn items(b: &Board, columns: usize) -> (Vec<WidgetItem>, i32) {
    let (slots, rows) = b.place(columns);
    let items = b
        .list
        .iter()
        .zip(slots)
        .map(|(w, s)| WidgetItem {
            id: w.kind.key().into(),
            col: s.col as i32,
            row: s.row as i32,
            cols: s.cols as i32,
            rows: s.rows as i32,
        })
        .collect();
    (items, rows as i32)
}

/// Recoloca. Cada widget conserva su fila del modelo, así se desliza hasta
/// su sitio nuevo en vez de aparecer en él.
fn place(c: &Controller) {
    let g = ops(c);
    let (new, rows) = prefs(|p| items(&p.board, columns_of(c)));
    let model = WIDGETS.with_borrow(Rc::clone);
    let same = model.row_count() == new.len()
        && model.iter().all(|old| new.iter().any(|n| n.id == old.id));
    if same {
        for i in 0..model.row_count() {
            if let Some(old) = model.row_data(i)
                && let Some(n) = new.iter().find(|n| n.id == old.id)
                && *n != old
            {
                model.set_row_data(i, n.clone());
            }
        }
    } else {
        model.set_vec(new);
    }
    g.set_rows(rows);
    // El reloj ancho ya lleva la fecha: el saludo no la repite.
    g.set_dated(prefs(|p| {
        p.board
            .list
            .iter()
            .any(|w| w.kind == Kind::Clock && w.size != Size::Small)
    }));
    let missing: Vec<SharedString> = prefs(|p| p.board.missing().map(|k| k.key().into()).collect());
    g.set_missing(ModelRc::new(VecModel::from(missing)));
}

/// Con todo quieto, las filas vuelven al orden en que se ven: es también el
/// del tabulador y el del lector de pantalla.
fn order(c: &Controller) {
    let (new, rows) = prefs(|p| items(&p.board, columns_of(c)));
    WIDGETS.with_borrow(|m| {
        if !m.iter().eq(new.iter().cloned()) {
            m.set_vec(new);
        }
    });
    ops(c).set_rows(rows);
}

// ------------------------------------------------------------------ notas

/// Las notas, cortadas en su tope sin partir una letra.
fn clip(text: &str) -> &str {
    text.char_indices()
        .nth(MAX_NOTES)
        .map_or(text, |(i, _)| &text[..i])
}

fn save_notes(text: &str) {
    let text = clip(text);
    let changed = STATE.with_borrow_mut(|s| {
        let changed = s.notes != text;
        if changed {
            s.notes = text.to_owned();
        }
        changed
    });
    if changed {
        crate::prefs::save(NOTES, text);
    }
}

// -------------------------------------------------------------- contenido

pub(super) fn on_update(c: &Controller, u: &UiUpdate) {
    if matches!(u, UiUpdate::Ready) && STARTING.get() {
        // La cuenta acaba de llegar; al terminar de colocarse, los clics ya
        // cierran el inicio.
        Timer::single_shot(Duration::ZERO, || STARTING.set(false));
    }
    if matches!(u, UiUpdate::VoiceStates { .. }) && ops(c).get_open() && c.visible.get() {
        // Llega con cada voz que empieza o calla: solo se mira el saludo.
        return fill_summary(c);
    }
    let ours = matches!(
        u,
        UiUpdate::Ready
            | UiUpdate::Guilds
            | UiUpdate::Channels(_)
            | UiUpdate::Messages(_)
            | UiUpdate::MemberList
            | UiUpdate::Social(SocialReply::Changed)
    );
    // En la bandeja no se arma nada: `shown` lo rehace todo al volver.
    if !ours || !ops(c).get_open() || !c.visible.get() || ARMED.replace(true) {
        return;
    }
    Timer::single_shot(SETTLE, || {
        ARMED.set(false);
        if let Some(c) = current()
            && ops(&c).get_open()
        {
            fill(&c);
        }
    });
}

pub(super) fn refresh_images(c: &Controller) {
    if ops(c).get_open() && c.visible.get() {
        fill_friends(c);
        fill_chat(c);
    }
}

/// La primera palabra del nombre elegido para el saludo o, si no hay, del de
/// la cuenta.
fn first_name(chosen: &str, account: &str) -> String {
    [chosen, account]
        .iter()
        .find_map(|n| n.split_whitespace().next())
        .unwrap_or_default()
        .chars()
        .take(24)
        .collect()
}

fn fill(c: &Controller) {
    if !c.visible.get() {
        return;
    }
    let g = ops(c);
    let chosen = c.window.global::<Theme>().get_welcome_name();
    let account = display_line(lock(&c.store).me().display_name());
    g.set_name(extras::masked(c, &first_name(&chosen, &account)).into());
    let ids = social::friend_ids(&lock(&c.store), 0, "");
    g.set_online(ids.len() as i32);
    STATE.with_borrow_mut(|s| {
        s.friends = ids;
        s.friends.truncate(MAX_FRIENDS);
    });
    fill_friends(c);
    fill_mentions(c);
    fill_summary(c);
    pick_chat(c);
    fill_chat(c);
}

fn fill_friends(c: &Controller) {
    let ids = STATE.with_borrow(|s| s.friends.clone());
    let rows: Vec<HomeFriend> = ids
        .into_iter()
        .map(|id| {
            let r = social::friend_row(c, id);
            HomeFriend {
                id: r.id,
                name: r.name,
                detail: r.detail,
                avatar: r.avatar,
                initials: r.initials,
                status: r.status,
            }
        })
        .collect();
    ops(c).set_friends(ModelRc::new(VecModel::from(rows)));
}

fn fill_mentions(c: &Controller) {
    let now = now_ms();
    let (rows, total) = {
        let s = lock(&c.store);
        let list: Vec<_> = s
            .unread_channels(now, usize::MAX)
            .into_iter()
            .filter(|u| u.mentions > 0)
            .collect();
        let total: u32 = list.iter().map(|u| u.mentions).sum();
        let rows: Vec<HomeMention> = list
            .iter()
            .filter_map(|u| {
                Some(HomeMention {
                    channel: u.channel.to_string().into(),
                    place: extras::masked(c, &inbox::place(&s, u.channel)?).into(),
                    count: u.mentions as i32,
                    time: format_time(snowflake_ms(u.last), now, c.offset_min, false).into(),
                })
            })
            .take(MAX_MENTIONS)
            .collect();
        (rows, total)
    };
    let g = ops(c);
    g.set_mentions(ModelRc::new(VecModel::from(rows)));
    g.set_mention_count(i32::try_from(total).unwrap_or(i32::MAX));
}

/// La sala con más amigos dentro y quiénes son.
fn friends_in_voice(s: &Store) -> Option<(u64, Vec<u64>)> {
    let mut rooms: Vec<(u64, Vec<u64>)> = Vec::new();
    for v in s.voice().states() {
        if s.relations().kind(v.user) != Some(RelKind::Friend) || !s.channel_visible(v.channel) {
            continue;
        }
        match rooms.iter_mut().find(|r| r.0 == v.channel) {
            Some(room) => room.1.push(v.user),
            None => rooms.push((v.channel, vec![v.user])),
        }
    }
    let mut best = rooms
        .into_iter()
        .max_by_key(|(ch, users)| (users.len(), Reverse(*ch)))?;
    best.1.sort_unstable();
    Some(best)
}

/// Lo que hay que saber al llegar: «2 menciones sin leer · Ana está en Sala».
fn summary(mentions: i32, voice: Option<(&[String], &str)>) -> String {
    let mentions = match mentions {
        ..=0 => None,
        1 => Some(t!("1 mención sin leer").to_owned()),
        n => Some(tf!("{} menciones sin leer", n)),
    };
    let voice = voice.and_then(|(names, room)| match names {
        [] => None,
        [a] => Some(tf!("{} está en {}", a, room)),
        [a, b] => Some(tf!("{} y {} están en {}", a, b, room)),
        [a, rest @ ..] => Some(tf!("{} y {} amigos más están en {}", a, rest.len(), room)),
    });
    match (mentions, voice) {
        (Some(m), Some(v)) => format!("{m} · {v}"),
        (Some(one), None) | (None, Some(one)) => one,
        (None, None) => t!("Estás al día").into(),
    }
}

fn fill_summary(c: &Controller) {
    let voice = {
        let s = lock(&c.store);
        friends_in_voice(&s).map(|(ch, users)| {
            let names: Vec<String> = users
                .iter()
                .map(|&u| {
                    let name = social::alias(&s, u)
                        .or_else(|| user_info(&s, u, None).map(|(name, _)| name))
                        .unwrap_or_else(|| t!("Alguien").into());
                    extras::masked(c, &name)
                })
                .collect();
            (names, extras::masked(c, &open_title(&s, ch)))
        })
    };
    let g = ops(c);
    let voice = voice.as_ref().map(|(names, room)| (&names[..], &room[..]));
    g.set_summary(summary(g.get_mention_count(), voice).into());
}

/// La conversación de la que se viene o, si no hay, el mensaje directo más
/// reciente.
fn last_chat(s: &Store, open: Option<u64>) -> Option<u64> {
    open.filter(|&ch| s.channel_ref(ch).is_some()).or_else(|| {
        s.dms()
            .iter()
            .filter(|d| d.last_message_id.is_some())
            .max_by_key(|d| d.last_message_id)
            .map(|d| d.id)
    })
}

impl State {
    /// Lo que hay en memoria de la última conversación. Devuelve el canal
    /// cuando hay que pedírselo a Discord: si es otro y no está en memoria, o
    /// si lo estaba y ya no (se borró el último mensaje). Lo que contestó
    /// Discord se queda hasta que se cierre el inicio.
    fn update(&mut self, chat: Option<u64>, lines: Vec<peek::Line>) -> Option<u64> {
        let same = self.chat == chat;
        self.chat = chat;
        if !lines.is_empty() {
            (self.lines, self.cached) = (lines, true);
            return None;
        }
        if same && !self.cached {
            return None;
        }
        (self.lines, self.cached) = (Vec::new(), false);
        chat
    }
}

fn pick_chat(c: &Controller) {
    let open = c.state.borrow().open;
    let (chat, lines) = {
        let s = lock(&c.store);
        let chat = last_chat(&s, open);
        (
            chat,
            chat.map(|ch| peek::cached(&s, ch, LINES))
                .unwrap_or_default(),
        )
    };
    let ask = STATE.with_borrow_mut(|s| {
        let ch = s.update(chat, lines)?;
        s.seq = super::next_seq();
        Some((ch, s.seq))
    });
    if let Some((channel, seq)) = ask {
        c.command(UiCommand::Social(SocialOp::Preview {
            seq,
            channel,
            count: LINES,
        }));
    }
}

pub(super) fn reply(c: &Controller, seq: u32, channel: u64, messages: &[InboxMessage]) {
    let lines = peek::fetched(&lock(&c.store), channel, messages, LINES);
    let ours = STATE.with_borrow_mut(|s| {
        let ours = s.seq == seq && s.chat == Some(channel);
        // Mientras llegaba la respuesta pudo entrar algo más nuevo.
        let wanted = ours && !s.cached;
        if wanted {
            s.lines = lines;
        }
        wanted
    });
    if ours && ops(c).get_open() {
        fill_chat(c);
    }
}

fn fill_chat(c: &Controller) {
    let g = ops(c);
    let (chat, lines) = STATE.with_borrow(|s| (s.chat, s.lines.clone()));
    let Some(ch) = chat else {
        g.set_chat_id("".into());
        g.set_chat_lines(ModelRc::default());
        return;
    };
    let (name, unread, person) = {
        let s = lock(&c.store);
        let person = s.dm(ch).and_then(|d| d.dm_avatar()).cloned();
        (open_title(&s, ch), s.unread(ch), person)
    };
    let name = extras::masked(c, &name);
    g.set_chat_id(ch.to_string().into());
    g.set_chat_initials(initials(&name).into());
    g.set_chat_name(name.into());
    g.set_chat_unread(unread);
    // El id 0 es el icono de un grupo, que se pide por otro camino.
    g.set_chat_avatar(
        person
            .filter(|(id, _)| *id != 0)
            .map_or_else(Image::default, |(id, hash)| {
                avatar_image(c, id, Some(hash.as_str()))
            }),
    );
    g.set_chat_time(
        lines
            .last()
            .map(|l| format_time(snowflake_ms(l.id), now_ms(), c.offset_min, false))
            .unwrap_or_default()
            .into(),
    );
    let rows: Vec<HomeLine> = lines
        .iter()
        .map(|l| HomeLine {
            author: extras::masked(c, &l.author).into(),
            text: extras::masked(c, &l.text).into(),
            mine: l.mine,
        })
        .collect();
    g.set_chat_lines(ModelRc::new(VecModel::from(rows)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_greeting_uses_one_word() {
        assert_eq!(first_name("  Lu  Marina", "cuenta"), "Lu");
        assert_eq!(first_name("   ", "Ana Luz"), "Ana");
        assert_eq!(first_name("", ""), "");
        assert_eq!(first_name(&"x".repeat(90), "").len(), 24);
    }

    #[test]
    fn a_deleted_message_does_not_stay_in_the_widget() {
        let line = |id| peek::Line {
            id,
            author_id: 2,
            author: "Ana".into(),
            avatar: None,
            text: "hola".into(),
            mine: false,
        };
        let mut s = State::default();
        // En memoria: se enseña sin preguntar.
        assert_eq!(s.update(Some(5), vec![line(1)]), None);
        // Se borró el único que había: se quita y se pregunta una vez.
        assert_eq!(s.update(Some(5), vec![]), Some(5));
        assert!(s.lines.is_empty());
        assert_eq!(s.update(Some(5), vec![]), None);
        // Lo que contestó Discord no se quita porque no esté en memoria.
        s.lines = vec![line(0)];
        assert_eq!(s.update(Some(5), vec![]), None);
        assert_eq!(s.lines.len(), 1);
        // Otra conversación, o ninguna.
        assert_eq!(s.update(Some(6), vec![]), Some(6));
        assert_eq!(s.update(None, vec![]), None);
        assert!(s.lines.is_empty());
    }

    #[test]
    fn the_summary_says_what_waits_and_who_talks() {
        let names = |n: &[&str]| n.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(summary(0, None), "Estás al día");
        assert_eq!(summary(1, None), "1 mención sin leer");
        assert_eq!(
            summary(2, Some((&names(&["Ana"]), "Sala"))),
            "2 menciones sin leer · Ana está en Sala"
        );
        assert_eq!(
            summary(0, Some((&names(&["Ana", "Leo"]), "Sala"))),
            "Ana y Leo están en Sala"
        );
        assert_eq!(
            summary(0, Some((&names(&["Ana", "Leo", "Bea"]), "Sala"))),
            "Ana y 2 amigos más están en Sala"
        );
    }

    #[test]
    fn only_friends_count_in_voice() {
        let mut s = Store::new();
        let voice = |u: &str, ch: &str| {
            json!({"user_id": u, "channel_id": ch, "session_id": u, "mute": false, "deaf": false,
                "self_mute": false, "self_deaf": false, "suppress": false})
        };
        let ready = json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "relationships": [
                {"id": "2", "type": 1, "user": {"id": "2", "username": "ana"}},
                {"id": "3", "type": 1, "user": {"id": "3", "username": "leo"}}
            ],
            "guilds": [{"id": "9", "name": "Casa",
                "channels": [
                    {"id": "60", "type": 2, "name": "Sala"}, {"id": "61", "type": 2, "name": "Otra"}
                ],
                "voice_states": [voice("4", "61"), voice("5", "61"), voice("3", "60"), voice("2", "60")]
            }],
            "private_channels": []
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        assert_eq!(friends_in_voice(&s), Some((60, vec![2, 3])));
        assert_eq!(friends_in_voice(&Store::new()), None);
    }

    #[test]
    fn notes_are_cut_between_letters() {
        assert_eq!(clip("hola"), "hola");
        let long = "ñ".repeat(MAX_NOTES + 5);
        assert_eq!(clip(&long).chars().count(), MAX_NOTES);
    }

    #[test]
    fn widgets_keep_the_order_of_the_board() {
        let b = Board::parse("notas:p,reloj:a,chat:a");
        let (list, rows) = items(&b, 4);
        let ids: Vec<&str> = list.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["notas", "reloj", "chat"]);
        assert!(
            rows >= 2
                && list
                    .iter()
                    .all(|w| w.col + w.cols <= 4 && w.row + w.rows <= rows)
        );
    }

    #[test]
    fn the_last_chat_is_the_open_one_or_the_newest_dm() {
        let mut s = Store::new();
        let ready = json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": "9", "name": "Casa", "channels": [{"id": "50", "type": 0, "name": "general"}]}],
            "private_channels": [
                {"id": "20", "type": 1, "last_message_id": "700", "recipients": [{"id": "2", "username": "ana"}]},
                {"id": "21", "type": 1, "last_message_id": "900", "recipients": [{"id": "3", "username": "bea"}]},
                {"id": "22", "type": 1, "recipients": [{"id": "4", "username": "sin"}]}
            ]
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        assert_eq!(last_chat(&s, Some(50)), Some(50));
        assert_eq!(last_chat(&s, Some(404)), Some(21));
        assert_eq!(last_chat(&s, None), Some(21));
        assert_eq!(last_chat(&Store::new(), None), None);
    }
}
