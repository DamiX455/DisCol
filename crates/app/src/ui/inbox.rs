//! Bandeja: menciones recientes y canales con mensajes nuevos, con salto al
//! mensaje y «marcar como leído».
//!
//! Memoria: todo vive en `STATE` solo con el panel abierto (como mucho 200
//! menciones y 100 canales, y una vista previa por canal que se llegó a
//! ver); al cerrarlo se suelta.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use dl_core::social_ops::{InboxMessage, MentionFilter, PREVIEW_MESSAGES};
use dl_core::store::{Store, Unread};
use dl_core::text::display_line;
use slint::{ComponentHandle, ModelRc, Timer};

use super::menu::Target;
use super::social::{Lazy, avatar_image};
use super::{
    Controller, channel_name, channel_selection, current, extras, format_time, initials, lock,
    menu, now_ms, snowflake_ms, spans_and_emoji, user_name,
};
use crate::bridge::{SocialOp, SocialReply, UiCommand, UiUpdate};
use crate::{InboxOps, MentionRow, UnreadRow};

const TAB_MENTIONS: i32 = 0;
const TAB_UNREAD: i32 = 1;
const MAX_MENTIONS: usize = 200;
const MAX_UNREAD: usize = 100;
/// Caracteres de cada mensaje en el panel: más no cabe.
const MAX_TEXT: usize = 240;
/// Los mensajes llegan a ráfagas: la lista se rehace una vez por pausa.
const SETTLE: Duration = Duration::from_millis(400);

#[derive(Default)]
struct State {
    /// Descarta respuestas de una apertura, un filtro o una pestaña de antes.
    seq: u32,
    mentions: Vec<InboxMessage>,
    next: Option<u64>,
    unread: Vec<Unread>,
    previews: HashMap<u64, String>,
    /// Vistas previas por pedir, de una en una.
    queue: VecDeque<u64>,
    asking: Option<u64>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static MENTIONS: RefCell<Option<Rc<Lazy<MentionRow>>>> = const { RefCell::new(None) };
    static UNREAD: RefCell<Option<Rc<Lazy<UnreadRow>>>> = const { RefCell::new(None) };
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static ASK_ARMED: Cell<bool> = const { Cell::new(false) };
}

fn ops_of(c: &Controller) -> InboxOps<'_> {
    c.window.global::<InboxOps>()
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    drop_rows();
    let weak = Rc::downgrade(ctrl);
    ctrl.window
        .global::<InboxOps>()
        .on_action(move |what, arg| {
            if let Some(c) = weak.upgrade() {
                action(&c, &what, &arg);
            }
        });
}

fn drop_rows() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let seq = s.seq.wrapping_add(1);
        *s = State {
            seq,
            ..State::default()
        };
    });
    MENTIONS.with(|m| *m.borrow_mut() = None);
    UNREAD.with(|m| *m.borrow_mut() = None);
}

pub(super) fn action(c: &Controller, what: &str, arg: &str) {
    let g = ops_of(c);
    let id: Option<u64> = arg.parse().ok();
    match (what, id) {
        ("toggle", _) if g.get_open() => close(c),
        ("toggle", _) => open(c),
        ("close", _) => close(c),
        ("tab", Some(tab)) => {
            g.set_tab(if tab == 0 { TAB_MENTIONS } else { TAB_UNREAD });
            show_tab(c);
        }
        ("filter", _) => show_tab(c),
        ("more", _) => {
            if let Some(before) = STATE.with(|s| s.borrow().next) {
                ask_mentions(c, Some(before));
            }
        }
        ("jump", Some(id)) => jump(c, id),
        ("drop", Some(id)) => {
            c.command(UiCommand::Social(SocialOp::DropMention(id)));
        }
        ("open", Some(ch)) => {
            close(c);
            menu::go_to(c, ch);
        }
        ("read", Some(ch)) => {
            let guild = lock(&c.store).channel_ref(ch).and_then(|r| r.guild);
            menu::mark_read(c, Target::Channel(guild, ch));
        }
        ("read-all", _) => {
            let all = lock(&c.store).unread_channels(now_ms(), usize::MAX);
            menu::mark_channels(c, all.into_iter().map(|u| u.channel));
        }
        _ => {}
    }
}

fn open(c: &Controller) {
    let g = ops_of(c);
    let (mentions, unread) = (Lazy::new(mention_row), Lazy::new(unread_row));
    g.set_mentions(ModelRc::from(mentions.clone()));
    g.set_unreads(ModelRc::from(unread.clone()));
    MENTIONS.with(|m| *m.borrow_mut() = Some(mentions));
    UNREAD.with(|m| *m.borrow_mut() = Some(unread));
    g.set_open(true);
    show_tab(c);
}

pub(super) fn close(c: &Controller) {
    let g = ops_of(c);
    if !g.get_open() {
        return;
    }
    g.set_open(false);
    drop_rows();
    g.set_mentions(ModelRc::default());
    g.set_unreads(ModelRc::default());
    g.set_loading(false);
    g.set_more(false);
    g.set_error("".into());
}

/// Rellena la pestaña elegida desde cero y suelta la otra.
fn show_tab(c: &Controller) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let seq = s.seq.wrapping_add(1);
        *s = State {
            seq,
            ..State::default()
        };
    });
    let g = ops_of(c);
    g.set_error("".into());
    g.set_loading(false);
    g.set_more(false);
    fill_mentions();
    if g.get_tab() == TAB_MENTIONS {
        UNREAD.with(|m| m.borrow().as_ref().inspect(|m| m.set(Vec::new())).is_some());
        ask_mentions(c, None);
    } else {
        fill_unread(c);
    }
}

// -------------------------------------------------------------- menciones

fn ask_mentions(c: &Controller, before: Option<u64>) {
    let g = ops_of(c);
    g.set_error("".into());
    let sent = c.command(UiCommand::Social(SocialOp::Mentions {
        seq: STATE.with(|s| s.borrow().seq),
        filter: MentionFilter {
            everyone: g.get_everyone(),
            roles: g.get_roles(),
        },
        before,
    }));
    g.set_loading(sent);
    if !sent {
        g.set_error(t!("No se pudieron pedir las menciones.").into());
    }
}

fn fill_mentions() {
    let ids = STATE.with(|s| s.borrow().mentions.iter().map(|m| m.id).collect());
    let model = MENTIONS.with(|m| m.borrow().clone());
    if let Some(m) = model {
        m.set(ids);
    }
}

/// «Servidor › #canal», «Grupo · nombre» o «Mensaje directo · nombre».
/// `None`: un canal que ya no se ve.
pub fn place(s: &Store, ch: u64) -> Option<String> {
    channel_selection(s, ch)?;
    let r = s.channel_ref(ch)?;
    let name = channel_name(s, ch)?;
    Some(match r.guild {
        Some(g) => {
            let guild = super::servers::guild_name_of(s, g);
            let hash = if s.thread(ch).is_some() { "" } else { "#" };
            format!("{guild} › {hash}{name}")
        }
        None if r.kind == dl_core::model::ChannelKind::GroupDm => tf!("Grupo · {}", name),
        None => tf!("Mensaje directo · {}", name),
    })
}

/// El texto de un mensaje en una línea, con los nombres puestos y los
/// spoilers tapados.
pub fn plain(s: &Store, channel: u64, text: &str) -> String {
    let guild = s.channel_ref(channel).and_then(|r| r.guild);
    let spans = spans_and_emoji(
        text,
        &|id| user_name(s, guild, Some(channel), id),
        &|id| channel_name(s, id),
        &mut Vec::new(),
    );
    let all: String = spans
        .iter()
        .map(|(kind, text)| match *kind {
            "spoiler" => "[spoiler]",
            _ => text.as_str(),
        })
        .collect();
    let line = display_line(&all);
    let mut out: String = line.chars().take(MAX_TEXT).collect();
    if out.len() < line.len() {
        out.push('…');
    }
    out
}

fn text_or_file(text: String) -> String {
    if text.trim().is_empty() {
        t!("(archivo o contenido sin texto)").into()
    } else {
        text
    }
}

fn mention_row(c: &Controller, id: u64) -> MentionRow {
    let Some(m) = STATE.with(|s| s.borrow().mentions.iter().find(|m| m.id == id).cloned()) else {
        return MentionRow::default();
    };
    let (place, text) = {
        let s = lock(&c.store);
        (
            place(&s, m.channel).unwrap_or_default(),
            text_or_file(plain(&s, m.channel, &m.text)),
        )
    };
    let author = display_line(&m.author);
    MentionRow {
        id: id.to_string().into(),
        place: place.into(),
        time: format_time(snowflake_ms(id), now_ms(), c.offset_min, false).into(),
        text: extras::masked(c, &text).into(),
        avatar: avatar_image(c, m.author_id, m.avatar.as_deref()),
        initials: initials(&author).into(),
        author: author.into(),
    }
}

/// Abre el canal y pide el mensaje (si no está cargado, se carga el
/// historial de alrededor).
fn jump(c: &Controller, id: u64) {
    let Some(ch) = STATE.with(|s| {
        let s = s.borrow();
        s.mentions.iter().find(|m| m.id == id).map(|m| m.channel)
    }) else {
        return;
    };
    close(c);
    super::search::jump(c, ch, id);
}

// -------------------------------------------------------------- no leídos

fn fill_unread(c: &Controller) {
    let list = lock(&c.store).unread_channels(now_ms(), MAX_UNREAD);
    let ids = list.iter().map(|u| u.channel).collect();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        // Lo nuevo invalida la vista previa de su canal.
        let stale: Vec<u64> = s
            .unread
            .iter()
            .filter(|old| {
                list.iter()
                    .all(|u| u.channel != old.channel || u.last != old.last)
            })
            .map(|u| u.channel)
            .collect();
        for ch in stale {
            s.previews.remove(&ch);
        }
        s.unread = list;
    });
    let model = UNREAD.with(|m| m.borrow().clone());
    if let Some(m) = model {
        m.set(ids);
    }
}

fn unread_row(c: &Controller, ch: u64) -> UnreadRow {
    let Some((u, preview)) = STATE.with(|s| {
        let s = s.borrow();
        let u = *s.unread.iter().find(|u| u.channel == ch)?;
        Some((u, s.previews.get(&ch).cloned()))
    }) else {
        return UnreadRow::default();
    };
    let preview = preview.unwrap_or_else(|| {
        want_preview(ch);
        t!("Cargando…").into()
    });
    UnreadRow {
        channel: ch.to_string().into(),
        place: place(&lock(&c.store), ch).unwrap_or_default().into(),
        time: format_time(snowflake_ms(u.last), now_ms(), c.offset_min, false).into(),
        mentions: i32::try_from(u.mentions).unwrap_or(i32::MAX),
        preview: extras::masked(c, &preview).into(),
    }
}

/// Una fila sin vista previa se está dibujando: se pide después.
fn want_preview(ch: u64) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.asking != Some(ch) && !s.queue.contains(&ch) {
            s.queue.push_back(ch);
        }
    });
    if !ASK_ARMED.replace(true) {
        Timer::single_shot(Duration::ZERO, || {
            ASK_ARMED.set(false);
            if let Some(c) = current() {
                ask_preview(&c);
            }
        });
    }
}

fn ask_preview(c: &Controller) {
    let next = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.asking.is_some() {
            return None;
        }
        s.asking = s.queue.pop_front();
        s.asking.map(|ch| (s.seq, ch))
    });
    if let Some((seq, channel)) = next
        && !c.command(UiCommand::Social(SocialOp::Preview {
            seq,
            channel,
            count: PREVIEW_MESSAGES,
        }))
    {
        STATE.with(|s| s.borrow_mut().asking = None);
    }
}

/// Tras marcar o recibir mensajes, una sola vez por ráfaga.
fn settle(c: &Controller) {
    if !ops_of(c).get_open() || ops_of(c).get_tab() != TAB_UNREAD || ARMED.replace(true) {
        return;
    }
    Timer::single_shot(SETTLE, || {
        ARMED.set(false);
        if let Some(c) = current()
            && ops_of(&c).get_open()
            && ops_of(&c).get_tab() == TAB_UNREAD
        {
            fill_unread(&c);
        }
    });
}

// -------------------------------------------------------------- respuestas

pub(super) fn refresh_images(c: &Controller) {
    if ops_of(c).get_open() {
        let model = MENTIONS.with(|m| m.borrow().clone());
        if let Some(m) = model {
            m.touch();
        }
    }
}

/// Cambios de la lista de no leídos; nunca consume la actualización.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) {
    if matches!(
        u,
        UiUpdate::Ready | UiUpdate::Guilds | UiUpdate::Channels(_) | UiUpdate::Messages(_)
    ) {
        settle(c);
    }
}

/// Una orden de la bandeja no salió (cola llena). `false`: no era suya.
pub(super) fn failed(c: &Controller, text: &str) -> bool {
    let g = ops_of(c);
    if !g.get_open() || !g.get_loading() {
        return false;
    }
    g.set_loading(false);
    g.set_error(text.into());
    true
}

pub(super) fn reply(c: &Controller, r: &SocialReply) {
    let g = ops_of(c);
    let current_seq = STATE.with(|s| s.borrow().seq);
    match r {
        SocialReply::Mentions { seq, page } if *seq == current_seq && g.get_open() => {
            g.set_loading(false);
            match page {
                Ok(page) => {
                    let shown: Vec<InboxMessage> = {
                        let s = lock(&c.store);
                        page.messages
                            .iter()
                            .filter(|m| {
                                !s.is_blocked(m.author_id) && place(&s, m.channel).is_some()
                            })
                            .cloned()
                            .collect()
                    };
                    let more = STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        for m in shown {
                            if s.mentions.len() < MAX_MENTIONS
                                && s.mentions.iter().all(|x| x.id != m.id)
                            {
                                s.mentions.push(m);
                            }
                        }
                        s.next = page.next.filter(|_| s.mentions.len() < MAX_MENTIONS);
                        s.next.filter(|_| s.mentions.is_empty())
                    });
                    g.set_more(STATE.with(|s| s.borrow().next.is_some()));
                    fill_mentions();
                    // Página entera de canales que ya no se ven: la siguiente.
                    if let Some(before) = more {
                        ask_mentions(c, Some(before));
                    }
                }
                Err(text) => g.set_error(text.as_str().into()),
            }
        }
        SocialReply::Preview {
            seq,
            channel,
            messages,
        } if *seq == current_seq && g.get_open() => {
            let text = {
                let s = lock(&c.store);
                preview_text(&s, *channel, messages)
            };
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.asking = None;
                s.previews.insert(*channel, text);
            });
            let model = UNREAD.with(|m| m.borrow().clone());
            if let Some(m) = model {
                m.touch();
            }
            ask_preview(c);
        }
        SocialReply::MentionDropped(id) => {
            STATE.with(|s| s.borrow_mut().mentions.retain(|m| m.id != *id));
            fill_mentions();
        }
        _ => {}
    }
}

/// «Autor: texto» de los últimos mensajes, el más nuevo abajo.
pub fn preview_text(s: &Store, channel: u64, messages: &[InboxMessage]) -> String {
    let mut list: Vec<&InboxMessage> = messages.iter().collect();
    list.sort_unstable_by_key(|m| m.id);
    let lines: Vec<String> = list
        .into_iter()
        .map(|m| {
            if s.is_blocked(m.author_id) {
                t!("Mensaje bloqueado").into()
            } else {
                format!(
                    "{}: {}",
                    display_line(&m.author),
                    text_or_file(plain(s, channel, &m.text))
                )
            }
        })
        .collect();
    if lines.is_empty() {
        t!("Sin vista previa.").into()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> Store {
        let mut s = Store::new();
        let ready = json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": "9", "name": "Casa", "channels": [{"id": "50", "type": 0, "name": "general"}]}],
            "relationships": [{"id": "4", "type": 2, "user": {"id": "4", "username": "troll"}}],
            "private_channels": [
                {"id": "20", "type": 1, "recipients": [{"id": "2", "username": "ana"}]},
                {"id": "21", "type": 3, "name": "Equipo", "recipients": [{"id": "2", "username": "ana"}]}
            ]
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        s
    }

    fn message(id: u64, author_id: u64, text: &str) -> InboxMessage {
        InboxMessage {
            id,
            channel: 50,
            author_id,
            author: "Bea".into(),
            avatar: None,
            text: text.into(),
        }
    }

    #[test]
    fn places_say_where_it_happened() {
        let s = store();
        assert_eq!(place(&s, 50).unwrap(), "Casa › #general");
        assert_eq!(place(&s, 20).unwrap(), "Mensaje directo · ana");
        assert_eq!(place(&s, 21).unwrap(), "Grupo · Equipo");
        assert_eq!(place(&s, 404), None);
    }

    #[test]
    fn text_resolves_names_and_keeps_spoilers_covered() {
        let s = store();
        let t = plain(&s, 50, "**hola** <@1> en <#50> ||secreto||");
        assert!(t.contains("@yo") && t.contains("#general"), "{t}");
        assert!(t.contains("[spoiler]") && !t.contains("secreto"), "{t}");
        assert_eq!(
            plain(&s, 50, &"a".repeat(500)).chars().count(),
            MAX_TEXT + 1
        );
    }

    #[test]
    fn previews_read_top_down_and_hide_blocked() {
        let s = store();
        let list = [
            message(12, 3, "luego"),
            message(11, 4, "feo"),
            message(10, 3, ""),
        ];
        assert_eq!(
            preview_text(&s, 50, &list),
            "Bea: (archivo o contenido sin texto)\nMensaje bloqueado\nBea: luego"
        );
        assert_eq!(preview_text(&s, 50, &[]), "Sin vista previa.");
    }
}
