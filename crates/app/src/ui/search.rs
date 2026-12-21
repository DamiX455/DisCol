//! Búsqueda con filtros (Ctrl+Mayús+F) en un servidor o en un MD, y el
//! salto a un mensaje esté o no cargado. Mientras se escribe se sugieren
//! filtros, personas, canales y fechas; lo elegido queda como ficha.
//!
//! Memoria: fichas, sugerencias y una sola página de resultados (25), solo
//! con el panel abierto. Nada pasa por el Store salvo el hilo archivado que
//! se abre al saltar a él.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use dl_core::model::ChannelKind;
use dl_core::search::{self as ops, Filter, Hit, Key, MAX_OFFSET, Query, Results, Scope, fold};
use dl_core::store::Store;
use dl_core::text::{cut, display_line};
use dl_core::threads::Answer;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::threads::{INDEX_SLOW, INDEXING, MAX_TRIES, later, pages};
use super::{
    Controller, Selection, channel_name, channel_selection, current, format_time, lock, menu,
    messages, now_ms, panes, quick, user_name,
};
use crate::bridge::{SearchOp, SearchReply, UiCommand, UiUpdate};
use crate::{SearchHint, SearchHit, SearchUi};

/// Sugerencias a la vez.
const MAX_HINTS: usize = 8;
/// Espera tras la última tecla antes de preguntar por personas.
const PEOPLE_WAIT: Duration = Duration::from_millis(250);
/// Números de búsqueda de personas propios: no chocan con los del selector
/// de personas ni con los del registro de auditoría.
const PEOPLE_BASE: u64 = 1 << 40;
const NOTHING: &str = "Escribe algo o elige un filtro para buscar.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hint {
    Key(Key),
    Filter(Filter),
}

struct State {
    scope: Scope,
    /// Servidor del MD: ninguno.
    guild: Option<u64>,
    filters: Vec<Filter>,
    hints: Vec<Hint>,
    /// Personas que devolvió Discord para lo que se escribe.
    people: Vec<(u64, String)>,
    people_seq: u64,
    asked: String,
    /// Lo último que se buscó.
    query: Option<Query>,
    seq: u64,
    tries: u8,
    results: Results,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static PEOPLE: Timer = Timer::default();
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn ui(c: &Controller) -> SearchUi<'_> {
    c.window.global::<SearchUi>()
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    STATE.with(|s| *s.borrow_mut() = None);
    let g = ctrl.window.global::<SearchUi>();
    let weak = Rc::downgrade(ctrl);
    g.on_edited(move |text| {
        if let Some(c) = weak.upgrade() {
            edited(&c, &text);
        }
    });
    let weak = Rc::downgrade(ctrl);
    g.on_action(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            action(&c, &what, arg);
        }
    });
}

// ------------------------------------------------------------------- abrir

/// Dónde se busca estando en lo que hay abierto: el servidor, o el MD.
fn here(c: &Controller) -> Option<(Scope, Option<u64>)> {
    let st = c.state.borrow();
    match (st.selection?, st.open) {
        (Selection::Guild(g), _) => Some((Scope::Guild(g), Some(g))),
        (Selection::Dms, Some(ch)) => Some((Scope::Channel(ch), None)),
        (Selection::Dms, None) => None,
    }
}

/// Ctrl+Mayús+F o el botón de la cabecera.
fn toggle(c: &Controller) {
    let g = ui(c);
    if g.get_open() {
        g.set_focus_tick(g.get_focus_tick() + 1);
        return;
    }
    if let Some((scope, guild)) = here(c) {
        open(c, scope, guild, Vec::new());
    }
}

/// «Buscar en el servidor» del menú.
pub(super) fn open_guild(c: &Controller, guild: u64) {
    open(c, Scope::Guild(guild), Some(guild), Vec::new());
}

/// «Buscar en este canal» o en este MD.
pub(super) fn open_channel(c: &Controller, channel: u64) {
    let found = {
        let s = lock(&c.store);
        s.channel_ref(channel)
            .map(|r| (r.guild, display_line(r.name)))
    };
    match found {
        Some((Some(g), name)) => open(
            c,
            Scope::Guild(g),
            Some(g),
            vec![Filter::In { id: channel, name }],
        ),
        Some((None, _)) => open(c, Scope::Channel(channel), None, Vec::new()),
        None => {}
    }
}

fn open(c: &Controller, scope: Scope, guild: Option<u64>, filters: Vec<Filter>) {
    let name = {
        let s = lock(&c.store);
        match scope {
            Scope::Guild(g) => s
                .guilds()
                .iter()
                .find(|x| x.id == g)
                .map(|x| display_line(&x.name)),
            Scope::Channel(ch) => channel_name(&s, ch),
        }
    };
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            scope,
            guild,
            filters,
            hints: Vec::new(),
            people: Vec::new(),
            people_seq: PEOPLE_BASE,
            asked: String::new(),
            query: None,
            seq: 0,
            tries: 0,
            results: Results::default(),
        });
    });
    let g = ui(c);
    g.set_place(name.unwrap_or_default().into());
    g.set_text("".into());
    g.set_oldest(false);
    clear_results(c);
    show_chips(c);
    edited(c, "");
    g.set_open(true);
    g.set_focus_tick(g.get_focus_tick() + 1);
}

pub(super) fn close(c: &Controller) {
    if STATE.with(|s| s.borrow_mut().take()).is_none() {
        return;
    }
    PEOPLE.with(Timer::stop);
    let g = ui(c);
    g.set_open(false);
    g.set_invalid_filter(false);
    g.set_place("".into());
    g.set_text("".into());
    g.set_chips(ModelRc::default());
    g.set_hints(ModelRc::default());
    clear_results(c);
}

fn clear_results(c: &Controller) {
    with(|s| {
        s.results = Results::default();
        s.query = None;
    });
    let g = ui(c);
    g.set_hits(ModelRc::default());
    g.set_note("".into());
    g.set_total("".into());
    g.set_loading(false);
    g.set_failed(false);
    g.set_page(1);
    g.set_pages(1);
}

/// Otra conversación: el panel sigue solo si su sitio sigue siendo este.
pub(super) fn conversation_changed(c: &Controller) {
    let scope = with(|s| s.scope);
    if scope.is_some() && here(c).map(|h| h.0) != scope {
        close(c);
    }
}

// ------------------------------------------------------------- sugerencias

/// Lo que se sugiere para `input`. `people`: (id, nombre) que respondió
/// Discord. La primera fila se acepta con Intro solo si hay un filtro a
/// medio escribir.
pub fn hints(
    s: &Store,
    guild: Option<u64>,
    open: Option<u64>,
    input: &str,
    people: &[(u64, String)],
    now: u64,
    offset_min: i32,
) -> Vec<Hint> {
    let Some((key, partial, _)) = ops::pending(input) else {
        // «tiene:» es un alias de «contiene:» también antes de escribir los dos puntos.
        let last = input.rsplit(char::is_whitespace).next().unwrap_or("");
        if !last.is_empty() && "tiene".starts_with(&fold(last)) {
            return vec![Hint::Key(Key::Has)];
        }
        return ops::key_hints(input)
            .into_iter()
            // En un MD solo hay un sitio donde buscar.
            .filter(|k| guild.is_some() || *k != Key::In)
            .map(Hint::Key)
            .collect();
    };
    let wanted = fold(partial.trim_start_matches(['@', '#']));
    let mut out: Vec<Filter> = match key {
        Key::From | Key::Mentions => {
            let mut list: Vec<(u64, String)> = Vec::new();
            let me = s.me();
            let mine = display_line(me.display_name());
            if fold(&mine).contains(&wanted) || "yo".starts_with(&wanted) {
                list.push((me.id, mine));
            }
            for (id, name) in known_people(s, guild, open)
                .into_iter()
                .chain(people.iter().cloned())
            {
                if fold(&name).contains(&wanted) && !list.iter().any(|x| x.0 == id) {
                    list.push((id, name));
                }
            }
            // Antes, los nombres que empiezan por lo escrito.
            list.sort_by_key(|x| !fold(&x.1).starts_with(&wanted));
            list.into_iter()
                .map(|(id, name)| match key {
                    Key::From => Filter::From { id, name },
                    _ => Filter::Mentions { id, name },
                })
                .collect()
        }
        Key::In => channels(s, guild, &wanted)
            .into_iter()
            .map(|(id, name)| Filter::In { id, name })
            .collect(),
        Key::Has => ops::has_hints(partial)
            .into_iter()
            .map(Filter::Has)
            .collect(),
        Key::Before | Key::After | Key::During => ops::date_hints(partial, now, offset_min)
            .into_iter()
            .map(|d| match key {
                Key::Before => Filter::Before(d),
                Key::After => Filter::After(d),
                _ => Filter::During(d),
            })
            .collect(),
        Key::Pinned => [(true, t!("sí")), (false, "no")]
            .into_iter()
            .filter(|(_, w)| ops::fold(t!(w)).starts_with(&wanted))
            .map(|(p, _)| Filter::Pinned(p))
            .collect(),
    };
    out.truncate(MAX_HINTS);
    out.into_iter().map(Hint::Filter).collect()
}

/// Gente que ya se conoce sin preguntar: quien escribió en lo abierto y los
/// participantes del MD.
fn known_people(s: &Store, guild: Option<u64>, open: Option<u64>) -> Vec<(u64, String)> {
    let Some(ch) = open else {
        return Vec::new();
    };
    let mut out: Vec<(u64, String)> = s
        .dm(ch)
        .iter()
        .flat_map(|d| d.recipients())
        .map(|u| (u.id, display_line(u.display_name())))
        .collect();
    for m in s.messages(ch).iter().rev() {
        if !out.iter().any(|x| x.0 == m.author.id) {
            out.push((m.author.id, display_line(&s.user_look(guild, &m.author).0)));
        }
    }
    out
}

fn channels(s: &Store, guild: Option<u64>, wanted: &str) -> Vec<(u64, String)> {
    let Some(g) = s.guilds().iter().find(|g| Some(g.id) == guild) else {
        return Vec::new();
    };
    let mut out: Vec<(u64, String)> = g
        .channels
        .iter()
        .filter(|c| c.kind != ChannelKind::Category && s.channel_visible(c.id))
        .flat_map(|c| {
            std::iter::once((c.id, display_line(&c.name))).chain(
                s.visible_threads_of(c.id)
                    .map(|t| (t.id, display_line(&t.name))),
            )
        })
        .filter(|(_, name)| fold(name).contains(wanted))
        .collect();
    out.sort_by_key(|x| !fold(&x.1).starts_with(wanted));
    out.truncate(MAX_HINTS);
    out
}

pub fn hint_row(h: &Hint) -> SearchHint {
    match h {
        Hint::Key(k) => SearchHint {
            title: format!("{}:", k.word()).into(),
            detail: k.help().into(),
        },
        Hint::Filter(f) => SearchHint {
            title: f.label().into(),
            detail: SharedString::new(),
        },
    }
}

fn edited(c: &Controller, text: &str) {
    ui(c).set_invalid_filter(false);
    let open = c.state.borrow().open;
    let ask = with(|st| {
        st.hints = hints(
            &lock(&c.store),
            st.guild,
            open,
            text,
            &st.people,
            now_ms(),
            c.offset_min,
        );
        // Personas del servidor que aún no conocemos: se pregunta una vez
        // por texto, cuando se deja de teclear.
        let wanted = ops::pending(text)
            .filter(|p| matches!(p.0, Key::From | Key::Mentions))
            .map(|p| p.1.trim_start_matches('@').to_owned())
            .filter(|p| p.chars().count() >= 2 && *p != st.asked)?;
        let guild = st.guild?;
        st.asked = wanted.clone();
        Some((guild, wanted))
    })
    .flatten();
    show_hints(c, ops::pending(text).is_some());
    let Some((guild, query)) = ask else {
        return;
    };
    let generation = c.generation;
    PEOPLE.with(|t| {
        t.start(TimerMode::SingleShot, PEOPLE_WAIT, move || {
            let Some(c) = current().filter(|c| c.generation == generation) else {
                return;
            };
            let seq = with(|s| {
                s.people_seq += 1;
                s.people_seq
            });
            if let Some(seq) = seq {
                c.command(UiCommand::SearchMembers {
                    seq,
                    query: query.clone(),
                    guilds: vec![guild],
                });
            }
        });
    });
}

fn show_hints(c: &Controller, pending: bool) {
    let rows = with(|s| s.hints.iter().map(hint_row).collect::<Vec<_>>()).unwrap_or_default();
    let g = ui(c);
    g.set_hint_index(if pending && !rows.is_empty() { 0 } else { -1 });
    g.set_hints(ModelRc::new(VecModel::from(rows)));
}

fn show_chips(c: &Controller) {
    let chips = with(|s| {
        s.filters
            .iter()
            .map(|f| SharedString::from(f.label()))
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    ui(c).set_chips(ModelRc::new(VecModel::from(chips)));
}

/// Acepta una sugerencia: completa la clave o añade la ficha.
fn accept(c: &Controller, index: usize) {
    let g = ui(c);
    let text = g.get_text().to_string();
    let new = with(|s| {
        Some(match s.hints.get(index)?.clone() {
            Hint::Key(k) => ops::with_key(&text, k),
            Hint::Filter(f) => {
                ops::add_filter(&mut s.filters, f);
                let start = ops::pending(&text).map_or(text.len(), |p| p.2);
                text[..start].trim_end().to_owned()
            }
        })
    })
    .flatten();
    let Some(new) = new else {
        return;
    };
    g.set_text(new.as_str().into());
    show_chips(c);
    edited(c, &new);
    if ops::pending(&new).is_none() {
        // La ficha ya está: lo siguiente es Intro, no otra sugerencia.
        g.set_hints(ModelRc::default());
        with(|s| s.hints.clear());
    }
    g.set_focus_tick(g.get_focus_tick() + 1);
}

// ------------------------------------------------------------------ buscar

pub(super) fn action(c: &Controller, what: &str, arg: i32) {
    let index = usize::try_from(arg).unwrap_or(usize::MAX);
    match what {
        "toggle" => toggle(c),
        "close" => close(c),
        "hint" => accept(c, index),
        "submit" => {
            let g = ui(c);
            let at = g.get_hint_index();
            let pending = ops::pending(&g.get_text()).is_some();
            if at >= 0 {
                accept(c, usize::try_from(at).unwrap_or(0));
            } else if pending {
                g.set_invalid_filter(true);
            } else {
                start(c);
            }
        }
        "chip" => {
            with(|s| {
                if index < s.filters.len() {
                    s.filters.remove(index);
                }
            });
            show_chips(c);
            if with(|s| s.query.is_some()) == Some(true) {
                start(c);
            }
        }
        "pop" => {
            let gone = with(|s| s.filters.pop().is_some()) == Some(true);
            if gone {
                show_chips(c);
            }
        }
        "sort" => {
            ui(c).set_oldest(arg == 1);
            if with(|s| s.query.is_some()) == Some(true) {
                start(c);
            }
        }
        "page" => {
            with(|s| {
                if let Some(q) = &mut s.query {
                    q.page = q.page.saturating_add_signed(arg);
                }
            });
            ask(c);
        }
        "retry" => ask(c),
        "open" => {
            let hit = with(|s| {
                let h = s.results.hits.get(index)?;
                let card = s.results.threads.iter().find(|t| t.id == h.channel);
                Some((h.channel, h.id, card.cloned()))
            })
            .flatten();
            if let Some((channel, message, card)) = hit {
                // Un hilo archivado entra en el Store solo para leerlo.
                if let Some(card) = card {
                    lock(&c.store).visit_thread(card.thread());
                }
                jump(c, channel, message);
            }
        }
        "context" => context(c, index),
        _ => {}
    }
}

/// Busca lo escrito con las fichas puestas, desde la primera página.
fn start(c: &Controller) {
    let g = ui(c);
    let text = g.get_text().trim().to_owned();
    // Cambiar el orden o quitar una ficha no debe buscar un filtro como texto.
    if ops::pending(&text).is_some() {
        return;
    }
    let oldest_first = g.get_oldest();
    let ready = with(|s| {
        let q = Query {
            scope: s.scope,
            text,
            filters: s.filters.clone(),
            oldest_first,
            page: 0,
        };
        let ready = ops::request(&q).is_some();
        s.query = ready.then_some(q);
        s.hints.clear();
        ready
    });
    g.set_hints(ModelRc::default());
    if ready == Some(true) {
        ask(c);
    } else {
        clear_results(c);
        g.set_note(t!(NOTHING).into());
    }
}

fn ask(c: &Controller) {
    let sent = with(|s| {
        s.seq += 1;
        s.tries = 0;
        s.results = Results::default();
        send(c, s)
    }) == Some(true);
    let g = ui(c);
    g.set_hits(ModelRc::default());
    g.set_loading(sent);
    g.set_failed(!sent);
    g.set_note(
        if sent {
            ""
        } else {
            t!("No se pudo enviar la búsqueda.")
        }
        .into(),
    );
}

fn send(c: &Controller, s: &State) -> bool {
    s.query.as_ref().is_some_and(|q| {
        c.command(UiCommand::Search(SearchOp::Run {
            seq: s.seq,
            query: Box::new(q.clone()),
        }))
    })
}

fn retry(c: &Controller, seq: u64) {
    with(|s| s.seq == seq && send(c, s));
}

/// Los mensajes de alrededor de un resultado, o esconderlos.
fn context(c: &Controller, index: usize) {
    let model = ui(c).get_hits();
    let Some(mut row) = model.row_data(index) else {
        return;
    };
    if row.around.row_count() > 0 {
        row.around = ModelRc::default();
        model.set_row_data(index, row);
        return;
    }
    let target = with(|s| s.results.hits.get(index).map(|h| (h.channel, h.id))).flatten();
    if let Some((channel, message)) = target
        && !row.waiting
        && c.command(UiCommand::Search(SearchOp::Context { channel, message }))
    {
        row.waiting = true;
        model.set_row_data(index, row);
    }
}

/// Texto de un mensaje en una línea, con nombres en las menciones y los
/// spoilers tapados.
pub(super) fn plain(s: &Store, channel: u64, content: &str) -> String {
    let guild = s.channel_ref(channel).and_then(|r| r.guild);
    let user = |id: u64| user_name(s, guild, Some(channel), id);
    let chan = |id: u64| channel_name(s, id);
    let mut out = String::new();
    for (kind, text) in messages::rich_spans(content, &user, &chan, &mut Vec::new()) {
        match kind {
            "spoiler" => out.push_str("[spoiler]"),
            "break" | "rule" => out.push(' '),
            // La mención lleva detrás el id de la persona.
            "mention" => out.push_str(text.split(messages::LINK_SEP).next().unwrap_or_default()),
            _ => out.push_str(&text),
        }
    }
    display_line(&out)
}

/// «Ana: hola», para el contexto.
fn line(s: &Store, h: &Hit) -> String {
    let text = plain(s, h.channel, &h.content);
    let text = if text.is_empty() { &h.marks } else { &text };
    format!("{}: {}", h.author, cut(text, 140))
}

fn show_results(c: &Controller) {
    let now = now_ms();
    let view = with(|st| {
        let s = lock(&c.store);
        let mut last = 0;
        let rows: Vec<SearchHit> = st
            .results
            .hits
            .iter()
            .map(|h| {
                // El canal se nombra al cambiar, como en Discord.
                let place = if st.guild.is_none() || h.channel == last {
                    String::new()
                } else {
                    st.results
                        .threads
                        .iter()
                        .find(|t| t.id == h.channel)
                        .map(|t| t.name.clone())
                        .or_else(|| channel_name(&s, h.channel))
                        .map_or_else(|| t!("#canal").into(), |n| format!("#{n}"))
                };
                last = h.channel;
                let author = user_name(&s, st.guild, None, h.author_id);
                SearchHit {
                    place: place.into(),
                    author: author.unwrap_or_else(|| h.author.clone()).into(),
                    time: format_time(h.ms, now, c.offset_min, false).into(),
                    text: super::extras::masked(c, &plain(&s, h.channel, &h.content)).into(),
                    marks: h.marks.as_str().into(),
                    around: ModelRc::default(),
                    waiting: false,
                }
            })
            .collect();
        let page = st.query.as_ref().map_or(0, |q| q.page);
        (rows, st.results.total, st.results.partial, page)
    });
    let Some((rows, total, partial, page)) = view else {
        return;
    };
    let g = ui(c);
    let page = i32::try_from(page).unwrap_or(0) + 1;
    g.set_loading(false);
    g.set_failed(false);
    g.set_note(
        if rows.is_empty() {
            t!("Sin resultados.")
        } else {
            ""
        }
        .into(),
    );
    g.set_total(total_text(total, partial).into());
    g.set_page(page);
    g.set_pages(pages(total, MAX_OFFSET).max(page));
    g.set_hits(ModelRc::new(VecModel::from(rows)));
}

pub fn total_text(total: u32, partial: bool) -> String {
    let text = match total {
        0 => String::new(),
        1 => t!("1 resultado").into(),
        n => tf!("{} resultados", n),
    };
    if partial {
        let dash = if text.is_empty() { "" } else { " · " };
        tf!("{}{}aún se indexan mensajes antiguos", text, dash)
    } else {
        text
    }
}

// ---------------------------------------------------------------- el salto

/// Va a un mensaje: si está en pantalla se desplaza; si no, carga la página
/// que lo rodea.
pub(super) fn jump(c: &Controller, channel: u64, message: u64) {
    let Some(sel) = channel_selection(&lock(&c.store), channel) else {
        c.show_error(t!("No puedes abrir ese canal."));
        return;
    };
    // Está en el otro chat en paralelo: se va a ese lado.
    if panes::idle_open(c) == Some(channel) {
        panes::activate(c, 1 - panes::side(c));
    }
    let id = message.to_string();
    let here = c.state.borrow().open == Some(channel);
    if here && c.state.borrow().data.iter().any(|r| r.id == id) {
        c.window.set_jump_to_message(id.into());
        return;
    }
    menu::focus(c, sel);
    if !here {
        quick::visited(channel);
        c.clear_messages(Some(channel));
        messages::remember_unread(c, channel);
        c.window.set_empty_text(SharedString::new());
        c.refresh_channels();
    }
    c.command(UiCommand::JumpTo { channel, message });
}

// --------------------------------------------------------------- respuestas

/// `true`: la actualización era solo de este módulo.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    match u {
        UiUpdate::Search(SearchReply::Results { seq, result }) => {
            results(c, *seq, result);
            true
        }
        UiUpdate::Search(SearchReply::Context { message, lines }) => {
            around(c, *message, lines.as_deref());
            true
        }
        UiUpdate::Members { seq, found } if *seq > PEOPLE_BASE => {
            let mine = with(|s| {
                let mine = s.people_seq == *seq;
                if mine {
                    s.people = found
                        .iter()
                        .map(|(id, name, _)| (*id, display_line(name)))
                        .collect();
                }
                mine
            });
            if mine == Some(true) {
                let text = ui(c).get_text();
                // Si entretanto se aceptó o se buscó, no reaparecen.
                if ops::pending(&text).is_some() {
                    edited(c, &text);
                }
            }
            // Los de otros módulos empiezan más arriba.
            mine.is_some() && *seq < PEOPLE_BASE << 1
        }
        UiUpdate::Jumped {
            channel,
            message,
            found,
        } => {
            if c.state.borrow().open == Some(*channel) {
                if *found {
                    c.window.set_jump_to_message(message.to_string().into());
                } else {
                    c.show_error(t!("Ese mensaje ya no existe o no se pudo cargar."));
                }
            }
            true
        }
        _ => false,
    }
}

fn results(c: &Controller, seq: u64, result: &Result<Answer<Results>, String>) {
    let next = with(|s| {
        if s.seq != seq {
            return None;
        }
        Some(match result {
            Ok(Answer::NotReady(_)) if s.tries >= MAX_TRIES => Err(t!(INDEX_SLOW).to_owned()),
            Ok(Answer::NotReady(ms)) => {
                s.tries += 1;
                Ok(Some(*ms))
            }
            Ok(Answer::Ready(r)) => {
                s.results = r.clone();
                Ok(None)
            }
            Err(e) => Err(e.clone()),
        })
    })
    .flatten();
    match next {
        None => {}
        Some(Ok(Some(ms))) => {
            ui(c).set_note(t!(INDEXING).into());
            later(c, ms, retry, seq);
        }
        Some(Ok(None)) => show_results(c),
        Some(Err(e)) => {
            let g = ui(c);
            g.set_loading(false);
            g.set_failed(true);
            g.set_note(e.into());
        }
    }
}

fn around(c: &Controller, message: u64, lines: Option<&[Hit]>) {
    let Some(index) = with(|s| s.results.hits.iter().position(|h| h.id == message)).flatten()
    else {
        return;
    };
    let model = ui(c).get_hits();
    let Some(mut row) = model.row_data(index) else {
        return;
    };
    row.waiting = false;
    match lines {
        Some(lines) => {
            let s = lock(&c.store);
            let rows: Vec<SharedString> = lines
                .iter()
                .map(|h| super::extras::masked(c, &line(&s, h)).into())
                .collect();
            row.around = ModelRc::new(VecModel::from(rows));
        }
        None => c.show_error(t!("No se pudo cargar el contexto.")),
    }
    model.set_row_data(index, row);
}

/// Guion del mock: abre el panel y escribe.
#[allow(dead_code)]
pub(super) fn script(c: &Controller, text: &str) {
    if !ui(c).get_open() {
        toggle(c);
    }
    ui(c).set_text(text.into());
    edited(c, text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use serde_json::value::RawValue;

    fn store() -> Store {
        let mut s = Store::new();
        let ready = json!({
            "user": {"id":"1","username":"nico"}, "session_id":"s",
            "resume_gateway_url":"wss://x.invalid",
            "guilds":[{"id":"9","name":"G","owner_id":"1","channels":[
                {"id":"5","type":0,"name":"general"},{"id":"6","type":0,"name":"rust-general"},
                {"id":"7","type":4,"name":"generales"}],
                "threads":[{"id":"20","type":11,"parent_id":"5","name":"Ideas generales"}]}],
            "private_channels":[{"id":"44","type":1,"recipients":[{"id":"3","username":"ana","avatar":"a1"}]}]
        });
        let raw = RawValue::from_string(ready.to_string()).unwrap();
        s.apply_ready(&raw).unwrap();
        s
    }

    fn labels(s: &Store, guild: Option<u64>, open: Option<u64>, input: &str) -> Vec<String> {
        hints(
            s,
            guild,
            open,
            input,
            &[(8, "Mariana".into())],
            1_797_643_800_000,
            0,
        )
        .iter()
        .map(|h| hint_row(h).title.to_string())
        .collect()
    }

    #[test]
    fn suggests_keys_people_channels_and_values() {
        let s = store();
        assert_eq!(labels(&s, Some(9), None, "").len(), 8);
        assert!(!labels(&s, None, Some(44), "").contains(&"en:".to_owned()));
        // Canales e hilos, nunca categorías; primero los que empiezan igual.
        assert_eq!(
            labels(&s, Some(9), None, "en: gen"),
            ["en: #general", "en: #Ideas generales", "en: #rust-general"]
        );
        // En el MD, sus participantes; y lo que respondió Discord.
        assert_eq!(
            labels(&s, None, Some(44), "de: ana"),
            ["de: ana", "de: Mariana"]
        );
        assert_eq!(labels(&s, None, None, "de: yo")[0], "de: nico");
        assert_eq!(
            labels(&s, Some(9), None, "hola contiene: im"),
            ["contiene: imagen"]
        );
        assert_eq!(labels(&s, Some(9), None, "fijado: s"), ["fijado: sí"]);
        assert_eq!(labels(&s, Some(9), None, "antes: ay"), ["antes: ayer"]);
        assert!(labels(&s, Some(9), None, "antes: nunca").is_empty());
    }

    #[test]
    fn content_filters_reach_discord_as_parameters() {
        let s = store();
        assert_eq!(labels(&s, Some(9), None, "hola tie"), ["contiene:"]);
        for (value, wire) in [
            ("enlace", "link"),
            ("archivo", "file"),
            ("imagen", "image"),
            ("video", "video"),
            ("embed", "embed"),
            ("sticker", "sticker"),
        ] {
            let input = format!("tiene:{value}");
            let rows = hints(&s, Some(9), None, &input, &[], 0, 0);
            let [Hint::Filter(filter)] = rows.as_slice() else {
                panic!("Sugerencias inesperadas para {input}");
            };
            let request = ops::request(&Query {
                scope: Scope::Guild(9),
                text: String::new(),
                filters: vec![filter.clone()],
                oldest_first: false,
                page: 0,
            })
            .unwrap();
            assert!(request.path.ends_with(&format!("&has={wire}")));
            assert!(!request.path.contains("content="));
        }
    }

    #[test]
    fn result_text_names_mentions_and_hides_spoilers() {
        let s = store();
        assert_eq!(
            plain(&s, 44, "hola <@3>,\n**mira** <#6> ||secreto||"),
            "hola @ana, mira #rust-general [spoiler]"
        );
    }

    #[test]
    fn totals_read_well() {
        assert_eq!(total_text(0, false), "");
        assert_eq!(total_text(1, false), "1 resultado");
        assert_eq!(
            total_text(30, true),
            "30 resultados · aún se indexan mensajes antiguos"
        );
        assert_eq!(pages(51, MAX_OFFSET), 3);
        assert_eq!(ops::PAGE, 25);
    }
}
