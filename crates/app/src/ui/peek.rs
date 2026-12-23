//! Vista previa de un chat al mantener pulsada su fila: los últimos mensajes
//! sin abrirlo ni marcarlo como leído, con acciones rápidas.
//!
//! Lo que ya está en memoria sale al momento; aun así se piden los últimos,
//! porque un canal que no está abierto puede haberse quedado atrás. Al
//! cerrar la hoja se suelta todo.

use std::cell::RefCell;
use std::rc::Rc;

use compact_str::CompactString;
use dl_core::channel_ops::MuteFor;
use dl_core::model::ChannelKind;
use dl_core::social_ops::InboxMessage;
use dl_core::store::Store;
use dl_core::text::display_line;
use dl_home::prefs::HOLDS;
use slint::{ComponentHandle, Image, ModelRc, VecModel};

use super::super::menu::{self, Target};
use super::super::social::avatar_image;
use super::super::{
    Controller, channel_selection, extras, format_time, group_start, inbox, initials, lock, now_ms,
    open_title, panes, servers, snowflake_ms, user_name,
};
use super::{change, prefs};
use crate::bridge::{SocialOp, UiCommand};
use crate::{PeekLine, PeekOps};

/// Mensajes que caben en la hoja.
pub(super) const LINES: usize = 8;

/// Un mensaje, ya en una línea y sin nada de quien esté bloqueado.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Line {
    pub id: u64,
    pub author_id: u64,
    pub author: String,
    pub avatar: Option<CompactString>,
    pub text: String,
    pub mine: bool,
}

#[derive(Default)]
struct State {
    open: Option<u64>,
    seq: u32,
    lines: Vec<Line>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn ops(c: &Controller) -> PeekOps<'_> {
    c.window.global::<PeekOps>()
}

pub(super) fn connect(c: &Rc<Controller>) {
    STATE.set(State::default());
    settings(c);
    let weak = Rc::downgrade(c);
    ops(c).on_act(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            act(&c, &what, &arg);
        }
    });
}

fn settings(c: &Controller) {
    let (on, hold) = prefs(|p| (p.peek, p.hold));
    let g = ops(c);
    g.set_enabled(on);
    g.set_hold(i64::from(hold));
    let i = HOLDS.iter().position(|&h| h == hold).unwrap_or(1);
    g.set_hold_index(i as i32);
}

fn act(c: &Controller, what: &str, arg: &str) {
    let id: Option<u64> = arg.parse().ok();
    match (what, id) {
        ("show", Some(ch)) => show(c, ch),
        ("close", _) => close(c),
        ("open", Some(ch)) => {
            // `go_to` quita la hoja y el inicio.
            menu::go_to(c, ch);
            c.window.invoke_focus_composer();
        }
        ("aside", Some(ch)) => {
            super::leave(c);
            panes::open_aside(c, ch);
        }
        ("read", Some(ch)) => {
            let guild = lock(&c.store).channel_ref(ch).and_then(|r| r.guild);
            menu::mark_read(c, Target::Channel(guild, ch));
            ops(c).set_unread(false);
        }
        ("mute", Some(ch)) => mute(c, ch),
        ("enabled", _) => {
            change(|p| p.peek = !p.peek);
            settings(c);
        }
        ("hold", Some(i)) => {
            if let Some(&ms) = HOLDS.get(i as usize) {
                change(|p| p.hold = ms);
                settings(c);
            }
        }
        _ => {}
    }
}

fn mute(c: &Controller, ch: u64) {
    let g = ops(c);
    let off = g.get_muted();
    let guild = lock(&c.store).channel_ref(ch).and_then(|r| r.guild);
    let sent = c.command(UiCommand::MuteTarget {
        guild,
        channel: Some(ch),
        mute: if off { MuteFor::Off } else { MuteFor::Forever },
    });
    if sent {
        g.set_muted(!off);
    }
}

fn show(c: &Controller, ch: u64) {
    let g = ops(c);
    if !g.get_enabled() {
        return;
    }
    let found = {
        let s = lock(&c.store);
        channel_selection(&s, ch).map(|sel| {
            let r = s.channel_ref(ch);
            let guild = r.as_ref().and_then(|r| r.guild);
            let group = r.is_some_and(|r| r.kind == ChannelKind::GroupDm);
            let person = s.dm(ch).and_then(|d| d.dm_avatar()).cloned();
            let muted = menu::muted_channels(s.settings(), sel, now_ms());
            (
                open_title(&s, ch),
                match guild {
                    Some(id) => servers::guild_name_of(&s, id),
                    None if group => t!("Grupo").into(),
                    None => t!("Mensaje directo").into(),
                },
                guild.is_none(),
                person.filter(|_| !group),
                s.unread(ch),
                muted.contains(&format!(";{ch};")),
                cached(&s, ch, LINES),
            )
        })
    };
    let Some((name, place, dm, person, unread, muted, lines)) = found else {
        return;
    };
    let name = extras::masked(c, &name);
    g.set_id(ch.to_string().into());
    g.set_initials(initials(&name).into());
    g.set_name(name.into());
    g.set_place(extras::masked(c, &place).into());
    g.set_dm(dm);
    g.set_avatar(person.map_or_else(Image::default, |(id, hash)| {
        avatar_image(c, id, Some(hash.as_str()))
    }));
    g.set_unread(unread);
    g.set_muted(muted);
    g.set_error("".into());
    let seq = super::next_seq();
    STATE.set(State {
        open: Some(ch),
        seq,
        lines,
    });
    fill(c);
    let sent = c.command(UiCommand::Social(SocialOp::Preview {
        seq,
        channel: ch,
        count: LINES,
    }));
    g.set_loading(sent);
    if !sent {
        g.set_error(t!("No se pudieron pedir los mensajes.").into());
    }
    g.set_open(true);
}

pub(super) fn close(c: &Controller) {
    let g = ops(c);
    if !g.get_open() {
        return;
    }
    g.set_open(false);
    STATE.set(State::default());
    g.set_lines(ModelRc::default());
    g.set_avatar(Image::default());
}

pub(super) fn reply(c: &Controller, seq: u32, channel: u64, messages: &[InboxMessage]) {
    let ours = STATE.with_borrow(|s| s.seq == seq && s.open == Some(channel));
    if !ours {
        return;
    }
    let lines = fetched(&lock(&c.store), channel, messages, LINES);
    ops(c).set_loading(false);
    // Vacío también es lo que llega si Discord no contestó: no borra lo que
    // ya se veía.
    if !lines.is_empty() {
        STATE.with_borrow_mut(|s| s.lines = lines);
        fill(c);
    }
}

pub(super) fn refresh_images(c: &Controller) {
    if ops(c).get_open() {
        fill(c);
    }
}

fn fill(c: &Controller) {
    let lines = STATE.with_borrow(|s| s.lines.clone());
    let now = now_ms();
    let mut before = None;
    let rows: Vec<PeekLine> = lines
        .iter()
        .map(|l| {
            let ms = snowflake_ms(l.id);
            let start = group_start(before, l.author_id, ms, false);
            before = Some((l.author_id, ms));
            PeekLine {
                author: extras::masked(c, &l.author).into(),
                text: extras::masked(c, &l.text).into(),
                time: format_time(ms, now, c.offset_min, false).into(),
                avatar: if start {
                    avatar_image(c, l.author_id, l.avatar.as_deref())
                } else {
                    Image::default()
                },
                initials: initials(&l.author).into(),
                mine: l.mine,
                start,
            }
        })
        .collect();
    ops(c).set_lines(ModelRc::new(VecModel::from(rows)));
}

// ---------------------------------------------------------------- mensajes

fn text_or_file(text: String) -> String {
    if text.trim().is_empty() {
        t!("(archivo o contenido sin texto)").into()
    } else {
        text
    }
}

fn line(
    s: &Store,
    ch: u64,
    id: u64,
    author: (u64, &str, Option<&CompactString>),
    text: &str,
) -> Line {
    let (author_id, name, avatar) = author;
    let blocked = s.is_blocked(author_id);
    Line {
        id,
        author_id,
        author: if blocked {
            String::new()
        } else {
            display_line(name)
        },
        avatar: avatar.filter(|_| !blocked).cloned(),
        text: if blocked {
            t!("Mensaje bloqueado").into()
        } else {
            text_or_file(inbox::plain(s, ch, text))
        },
        mine: author_id == s.me().id,
    }
}

/// Los últimos mensajes que ya están en memoria, el más nuevo abajo.
pub(super) fn cached(s: &Store, ch: u64, max: usize) -> Vec<Line> {
    let guild = s.channel_ref(ch).and_then(|r| r.guild);
    let all = s.messages(ch);
    all[all.len().saturating_sub(max)..]
        .iter()
        .map(|m| {
            let name = user_name(s, guild, Some(ch), m.author.id)
                .unwrap_or_else(|| m.author.display_name().to_owned());
            let who = (m.author.id, name.as_str(), m.author.avatar.as_ref());
            line(s, ch, m.id, who, &m.content)
        })
        .collect()
}

/// Los que contestó Discord, que llegan del más nuevo al más antiguo.
pub(super) fn fetched(s: &Store, ch: u64, messages: &[InboxMessage], max: usize) -> Vec<Line> {
    let mut list: Vec<&InboxMessage> = messages.iter().collect();
    list.sort_unstable_by_key(|m| m.id);
    list.drain(..list.len().saturating_sub(max));
    list.into_iter()
        .map(|m| {
            let who = (m.author_id, m.author.as_str(), m.avatar.as_ref());
            line(s, ch, m.id, who, &m.text)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> Store {
        let mut s = Store::new();
        let ready = json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid", "guilds": [],
            "relationships": [{"id": "4", "type": 2, "user": {"id": "4", "username": "troll"}}],
            "private_channels": [
                {"id": "20", "type": 1, "recipients": [{"id": "2", "username": "ana"}]}
            ]
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        s
    }

    fn message(id: u64, author_id: u64, text: &str) -> InboxMessage {
        InboxMessage {
            id,
            channel: 20,
            author_id,
            author: "Ana".into(),
            avatar: Some("foto".into()),
            text: text.into(),
        }
    }

    #[test]
    fn newest_messages_read_top_down() {
        let list = [
            message(13, 2, "tres"),
            message(12, 1, ""),
            message(11, 2, "uno"),
        ];
        let lines = fetched(&store(), 20, &list, 2);
        assert_eq!(
            lines.iter().map(|l| (l.id, l.mine)).collect::<Vec<_>>(),
            [(12, true), (13, false)]
        );
        assert_eq!(lines[0].text, "(archivo o contenido sin texto)");
        assert_eq!(lines[1].text, "tres");
    }

    #[test]
    fn blocked_people_show_neither_name_nor_text() {
        let lines = fetched(&store(), 20, &[message(11, 4, "feo")], 8);
        assert_eq!(lines[0].text, "Mensaje bloqueado");
        assert!(lines[0].author.is_empty() && lines[0].avatar.is_none());
    }

    #[test]
    fn nothing_cached_is_nothing_shown() {
        assert!(cached(&store(), 20, 8).is_empty());
        assert!(cached(&store(), 404, 8).is_empty());
    }
}
