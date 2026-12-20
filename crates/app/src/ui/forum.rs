//! Foros y canales multimedia: la lista de publicaciones en el sitio de los
//! mensajes, con orden, filtro por etiquetas, búsqueda por título y páginas.
//! Abrir una la lee como cualquier hilo.
//!
//! Memoria: las etiquetas y una sola página (25) existen solo con el foro en
//! pantalla; nada de esto entra en el Store.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use dl_core::model::ChannelKind;
use dl_core::store::Store;
use dl_core::text::display_line;
use dl_core::threads::{Answer, Card, Forum, MAX_OFFSET, Page, Query};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::threads::{
    INDEXING, Listing, Next, author_of, create_post, later, pages, rights, tag_row, visit,
};
use super::{Controller, Selection, current, format_time, lock, menu, now_ms, panes};
use crate::bridge::{ThreadOp, UiCommand, UiUpdate};
use crate::{ForumUi, PostRow};

/// Espera tras la última tecla antes de buscar por título.
const TYPING_WAIT: Duration = Duration::from_millis(400);
/// Etiquetas que se enseñan en cada publicación.
const TAGS_SHOWN: usize = 3;

struct Open {
    guild: u64,
    channel: u64,
    info: Forum,
    list: Listing,
}

thread_local! {
    static STATE: RefCell<Option<Open>> = const { RefCell::new(None) };
    static TYPING: Timer = Timer::default();
}

fn with<T>(f: impl FnOnce(&mut Option<Open>) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn ui(c: &Controller) -> ForumUi<'_> {
    c.window.global::<ForumUi>()
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    with(|s| *s = None);
    let weak = Rc::downgrade(ctrl);
    ctrl.window.global::<ForumUi>().on_action(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            action(&c, &what, &arg);
        }
    });
}

/// El foro en pantalla, si hay uno (la lista de canales lo resalta).
pub(super) fn shown() -> Option<u64> {
    with(|s| s.as_ref().map(|o| o.channel))
}

/// Abre `id` si es un foro visible. `false`: no lo es.
pub(super) fn open(c: &Controller, id: u64) -> bool {
    let found = {
        let s = lock(&c.store);
        s.channel_ref(id)
            .filter(|r| r.kind == ChannelKind::Forum && s.channel_visible(id))
            .and_then(|r| {
                let guild = r.guild?;
                Some((guild, display_line(r.name), rights(&s, guild, id).post))
            })
    };
    let Some((guild, name, post)) = found else {
        return false;
    };
    if shown() == Some(id) {
        return true;
    }
    menu::focus(c, Selection::Guild(guild));
    c.clear_messages(None);
    with(|s| {
        *s = Some(Open {
            guild,
            channel: id,
            info: Forum::default(),
            list: Listing::of(Query {
                channel: id,
                ..Query::default()
            }),
        });
    });
    let g = ui(c);
    g.set_name(name.into());
    g.set_can_post(post);
    g.set_topic("".into());
    g.set_filter("".into());
    g.set_newest(false);
    g.set_scope(0);
    g.set_tags(ModelRc::default());
    panes::page_opened(c);
    g.set_open(true);
    // Tapa el aviso de «sin canal»: el foro ocupa su sitio.
    c.window.set_empty_text(" ".into());
    c.refresh_channels();
    c.command(UiCommand::Threads(ThreadOp::Forum(id)));
    ask(c);
    true
}

/// Se abrió otra conversación (o ninguna) en su lado: el foro se va.
pub(super) fn left(c: &Controller) {
    if !panes::page_here(c) {
        return;
    }
    if with(Option::take).is_none() {
        return;
    }
    TYPING.with(Timer::stop);
    let g = ui(c);
    g.set_open(false);
    g.set_posts(ModelRc::default());
    g.set_tags(ModelRc::default());
    g.set_topic("".into());
    g.set_filter("".into());
    g.set_note("".into());
    g.set_loading(false);
}

/// Etiquetas y normas del foro.
pub(super) fn described(c: &Controller, id: u64, info: Option<&Forum>) {
    let Some(info) = info else {
        return;
    };
    let reorder = with(|s| {
        let o = s.as_mut().filter(|o| o.channel == id)?;
        o.info = info.clone();
        // El orden que eligió el servidor, salvo que ya se haya tocado algo.
        let change = info.by_creation && !o.list.query.by_creation && o.list.query.page == 0;
        o.list.query.by_creation |= change;
        Some(change)
    });
    let Some(reorder) = reorder else {
        return;
    };
    ui(c).set_topic(info.topic.as_str().into());
    show_tags(c);
    if reorder {
        ui(c).set_newest(true);
        ask(c);
    } else {
        show(c);
    }
}

fn show_tags(c: &Controller) {
    let rows = with(|s| {
        s.iter()
            .flat_map(|o| {
                o.info
                    .tags
                    .iter()
                    .map(|t| tag_row(t, o.list.query.tags.contains(&t.id)))
            })
            .collect::<Vec<_>>()
    });
    ui(c).set_tags(ModelRc::new(VecModel::from(rows)));
}

pub(super) fn new_post(c: &Controller) {
    let found = with(|s| {
        s.as_ref().map(|o| {
            let r = rights(&lock(&c.store), o.guild, o.channel);
            let tags = o
                .info
                .tags
                .iter()
                .filter(|t| r.manage || !t.moderated)
                .cloned()
                .collect();
            (o.channel, tags, o.info.require_tag, r.post)
        })
    });
    if let Some((channel, tags, require, true)) = found {
        create_post(c, channel, tags, require);
    }
}

pub(super) fn action(c: &Controller, what: &str, arg: &str) {
    match what {
        "new" => new_post(c),
        "open" => {
            let card = with(|s| {
                let id: u64 = arg.parse().ok()?;
                s.as_ref()?.list.cards.iter().find(|x| x.id == id).cloned()
            });
            if let Some(card) = card {
                visit(c, &card);
            }
        }
        "tag" => {
            if let Ok(id) = arg.parse::<u64>() {
                change(c, |q| match q.tags.iter().position(|t| *t == id) {
                    Some(i) => {
                        q.tags.remove(i);
                    }
                    None => q.tags.push(id),
                });
                show_tags(c);
            }
        }
        // "0" última actividad, "1" más nuevas.
        "sort" => {
            ui(c).set_newest(arg == "1");
            change(c, |q| q.by_creation = arg == "1");
        }
        // "0" todas, "1" activas, "2" archivadas.
        "scope" => {
            ui(c).set_scope(arg.parse().unwrap_or(0));
            change(c, |q| {
                q.archived = match arg {
                    "1" => Some(false),
                    "2" => Some(true),
                    _ => None,
                }
            });
        }
        "typed" => {
            let generation = c.generation;
            TYPING.with(|t| {
                t.start(TimerMode::SingleShot, TYPING_WAIT, move || {
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        let name = ui(&c).get_filter().trim().to_owned();
                        if with(|s| s.as_ref().is_some_and(|o| o.list.query.name != name)) {
                            change(&c, |q| q.name = name);
                        }
                    }
                });
            });
        }
        "page" => {
            with(|s| {
                if let Some(o) = s {
                    let q = &mut o.list.query;
                    q.page = if arg == "+" {
                        q.page + 1
                    } else {
                        q.page.saturating_sub(1)
                    };
                }
            });
            ask(c);
        }
        "retry" => ask(c),
        _ => {}
    }
}

/// Cambia un filtro y vuelve a la primera página.
fn change(c: &Controller, f: impl FnOnce(&mut Query)) {
    with(|s| {
        if let Some(o) = s {
            f(&mut o.list.query);
            o.list.query.page = 0;
        }
    });
    ask(c);
}

fn ask(c: &Controller) {
    let sent = with(|s| {
        s.as_mut().is_some_and(|o| {
            o.list.cards.clear();
            o.list.ask(c)
        })
    });
    let g = ui(c);
    g.set_posts(ModelRc::default());
    g.set_loading(sent);
    g.set_failed(!sent);
    g.set_note(
        if sent {
            ""
        } else {
            t!("No se pudo pedir la lista.")
        }
        .into(),
    );
}

fn retry(c: &Controller, seq: u64) {
    with(|s| s.as_ref().is_some_and(|o| o.list.again(c, seq)));
}

/// Llegó una página; `true` si era del foro en pantalla.
pub(super) fn listed(c: &Controller, seq: u64, result: &Result<Answer<Page>, String>) -> bool {
    let next = with(|s| {
        s.as_mut()
            .filter(|o| o.list.seq() == seq)
            .map(|o| o.list.answer(seq, result))
    });
    let Some(next) = next else {
        return false;
    };
    match next {
        Next::Stale => {}
        Next::Wait(ms) => {
            ui(c).set_note(t!(INDEXING).into());
            later(c, ms, retry, seq);
        }
        Next::Show => show(c),
        Next::Fail(e) => {
            let g = ui(c);
            g.set_loading(false);
            g.set_failed(true);
            g.set_note(e.into());
        }
    }
    true
}

pub fn post_row(
    s: &Store,
    guild: u64,
    info: &Forum,
    card: &Card,
    now: u64,
    offset_min: i32,
) -> PostRow {
    let tags: Vec<SharedString> = card
        .tags
        .iter()
        .filter_map(|id| info.tags.iter().find(|t| t.id == *id))
        .take(TAGS_SHOWN)
        .map(|t| tag_row(t, false).label)
        .collect();
    PostRow {
        id: card.id.to_string().into(),
        title: card.name.as_str().into(),
        author: author_of(s, guild, card).into(),
        when: format_time(card.last_ms(), now, offset_min, false).into(),
        replies: i32::try_from(card.messages).unwrap_or(i32::MAX),
        preview: card.preview.as_str().into(),
        tags: if tags.is_empty() {
            ModelRc::default()
        } else {
            ModelRc::new(VecModel::from(tags))
        },
        pinned: card.pinned,
        locked: card.locked,
        archived: card.archived,
        joined: card.joined,
        unread: s.unread(card.id),
        media: card.has_image,
    }
}

fn show(c: &Controller) {
    let now = now_ms();
    let view = with(|st| {
        let o = st.as_ref()?;
        let s = lock(&c.store);
        let mut rows: Vec<PostRow> = o
            .list
            .cards
            .iter()
            .map(|card| {
                let mut row = post_row(&s, o.guild, &o.info, card, now, c.offset_min);
                row.preview = super::extras::masked(c, &row.preview).into();
                row
            })
            .collect();
        // Las fijadas, arriba.
        rows.sort_by_key(|r| !r.pinned);
        let q = &o.list.query;
        let filtered = !q.tags.is_empty() || !q.name.is_empty() || q.archived.is_some();
        Some((rows, q.page, o.list.more, o.list.total, filtered))
    });
    // Aún no llegó la lista (solo las etiquetas).
    let Some((rows, page, more, total, filtered)) = view else {
        return;
    };
    let g = ui(c);
    if g.get_loading() && rows.is_empty() && total == 0 && !with(answered) {
        return;
    }
    g.set_loading(false);
    g.set_failed(false);
    g.set_note(
        match (rows.is_empty(), filtered) {
            (false, _) => "",
            (true, true) => t!("Ninguna publicación coincide con los filtros."),
            (true, false) => t!("Este foro aún no tiene publicaciones."),
        }
        .into(),
    );
    g.set_page(i32::try_from(page).unwrap_or(0) + 1);
    g.set_pages(pages(total, MAX_OFFSET).max(i32::try_from(page).unwrap_or(0) + 1));
    g.set_more(more);
    g.set_posts(ModelRc::new(VecModel::from(rows)));
}

fn answered(s: &mut Option<Open>) -> bool {
    s.as_ref().is_some_and(|o| o.list.answered())
}

/// Cambió el servidor del foro: permisos, estados de las publicaciones o
/// el propio canal.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) {
    let UiUpdate::Channels(guild) = u else {
        return;
    };
    let Some(channel) = with(|s| s.as_ref().filter(|o| o.guild == *guild).map(|o| o.channel))
    else {
        return;
    };
    let (visible, post) = {
        let s = lock(&c.store);
        (
            s.channel_ref(channel).is_some() && s.channel_visible(channel),
            rights(&s, *guild, channel).post,
        )
    };
    if !visible {
        left(c);
        c.window.set_empty_text(t!(super::NO_ACCESS).into());
        return;
    }
    ui(c).set_can_post(post);
    let changed = with(|s| s.as_mut().is_some_and(|o| o.list.sync(&lock(&c.store))));
    if changed {
        show(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dl_core::threads::Tag;

    #[test]
    fn a_post_shows_known_tags_and_its_state() {
        let info = Forum {
            tags: (1..=5)
                .map(|id| Tag {
                    id,
                    name: format!("t{id}"),
                    emoji: if id == 2 { "✅".into() } else { String::new() },
                    moderated: false,
                })
                .collect(),
            ..Forum::default()
        };
        let Some(Answer::Ready(page)) = dl_core::threads::parse_page(
            br#"{"threads":[{"id":"30","type":11,"parent_id":"11","name":"Duda","message_count":4,
                "applied_tags":["9","2","1","3","4"],"flags":2,
                "thread_metadata":{"archived":true,"locked":false}}],
                "first_messages":[{"id":"30","channel_id":"30","content":"hola",
                "author":{"id":"7","username":"leo"}}],"total_results":1}"#,
        ) else {
            panic!("página")
        };
        let row = post_row(&Store::new(), 2, &info, &page.cards[0], now_ms(), 0);
        assert_eq!((row.title.as_str(), row.author.as_str()), ("Duda", "leo"));
        assert_eq!(row.replies, 4);
        assert!(row.pinned && row.archived && !row.locked);
        use slint::Model;
        let tags: Vec<String> = row.tags.iter().map(|t| t.to_string()).collect();
        // La 9 ya no existe en el foro.
        assert_eq!(tags, ["✅ t2", "t1", "t3"]);
    }
}
