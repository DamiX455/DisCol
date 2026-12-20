//! Hilos: la lista de un canal (activos y archivados), crear uno desde el
//! canal o desde un mensaje, unirse, salir, archivar y reabrir, la barra del
//! hilo abierto y el resumen bajo el mensaje que lo inició. Los foros
//! (`forum.rs`) comparten las páginas y el diálogo de crear.
//!
//! Memoria: la lista y el diálogo existen solo abiertos. Un hilo archivado
//! entra en el Store mientras se lee y sale al cambiar de conversación.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use dl_core::model::{ChannelKind, Guild, Thread, is_system_kind};
use dl_core::store::Store;
use dl_core::text::{cut, display_line};
use dl_core::threads::{self as ops, Answer, Card, NewKind, Offers, Page, Query, Rights, Tag};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::menu::Target;
use super::messages::LINK_SEP;
use super::{
    Controller, RowData, current, format_time, forum, lock, menu, now_ms, panes, search, user_name,
};
use crate::bridge::{NewThread, ThreadOp, ThreadReply, UiCommand, UiUpdate};
use crate::{TagRow, ThreadOps, ThreadRow};

/// Enlaces propios dentro de un mensaje: abrir un hilo o ir a un mensaje.
const LINK_THREAD: &str = "discol-hilo:";
const LINK_MESSAGE: &str = "discol-mensaje:";
/// Esperas seguidas al índice de búsqueda antes de rendirse.
pub(super) const MAX_TRIES: u8 = 8;
pub(super) const INDEXING: &str = "Discord está preparando la búsqueda de este sitio…";
pub(super) const INDEX_SLOW: &str =
    "Discord aún está preparando la búsqueda. Prueba otra vez en un minuto.";
const NAME_MISSING: &str = "Escribe un nombre.";

const CREATE_CLOSED: i32 = 0;
const CREATE_CHANNEL: i32 = 1;
const CREATE_MESSAGE: i32 = 2;
const CREATE_POST: i32 = 3;

// ----------------------------------------------------------------- páginas

/// Una página de hilos pedida a Discord (la lista o un foro).
#[derive(Default)]
pub(super) struct Listing {
    pub query: Query,
    pub cards: Vec<Card>,
    pub more: bool,
    pub total: u32,
    seq: u64,
    tries: u8,
    answered: bool,
}

/// Qué hacer con una respuesta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Next {
    /// No era de esta página o llegó tarde.
    Stale,
    /// El índice no está listo: repetir tras estos ms.
    Wait(u64),
    Show,
    Fail(String),
}

impl Listing {
    pub fn of(query: Query) -> Self {
        Listing {
            query,
            ..Listing::default()
        }
    }

    /// Pide la página de `query`; las respuestas anteriores ya no valen.
    pub fn ask(&mut self, c: &Controller) -> bool {
        self.seq = next_seq();
        self.tries = 0;
        self.answered = false;
        self.send(c)
    }

    fn send(&self, c: &Controller) -> bool {
        c.command(UiCommand::Threads(ThreadOp::List {
            seq: self.seq,
            query: Box::new(self.query.clone()),
        }))
    }

    pub fn answer(&mut self, seq: u64, result: &Result<Answer<Page>, String>) -> Next {
        if seq != self.seq {
            return Next::Stale;
        }
        match result {
            Ok(Answer::NotReady(_)) if self.tries >= MAX_TRIES => Next::Fail(t!(INDEX_SLOW).into()),
            Ok(Answer::NotReady(ms)) => {
                self.tries += 1;
                Next::Wait(*ms)
            }
            Ok(Answer::Ready(page)) => {
                self.cards = page.cards.clone();
                self.more = page.more;
                self.total = page.total;
                self.answered = true;
                Next::Show
            }
            Err(e) => Next::Fail(e.clone()),
        }
    }

    /// Repite la petición si sigue siendo la misma.
    pub fn again(&self, c: &Controller, seq: u64) -> bool {
        seq == self.seq && self.send(c)
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// La página pedida ya llegó.
    pub fn answered(&self) -> bool {
        self.answered
    }

    /// Pone al día las tarjetas con lo que el Store sabe de sus hilos.
    /// `false`: nada cambió.
    pub fn sync(&mut self, s: &Store) -> bool {
        let mut changed = false;
        for card in &mut self.cards {
            let Some(t) = s.thread(card.id) else {
                continue;
            };
            let messages = card.messages.max(u32::from(t.messages));
            let now = (t.archived, t.locked, t.joined, messages);
            if now != (card.archived, card.locked, card.joined, card.messages)
                || card.name != *t.name
            {
                (card.archived, card.locked, card.joined, card.messages) = now;
                card.name = display_line(&t.name);
                changed = true;
            }
        }
        changed
    }
}

/// Las páginas (25 hilos) que se pueden recorrer.
pub(super) fn pages(total: u32, max_offset: u32) -> i32 {
    let last = max_offset / ops::PAGE + 1;
    i32::try_from(total.div_ceil(ops::PAGE).clamp(1, last)).unwrap_or(1)
}

fn next_seq() -> u64 {
    thread_local!(static SEQ: Cell<u64> = const { Cell::new(0) });
    SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    })
}

/// Repite una lista cuando Discord dijo que esperáramos.
pub(super) fn later(c: &Controller, ms: u64, f: fn(&Controller, u64), seq: u64) {
    let generation = c.generation;
    slint::Timer::single_shot(Duration::from_millis(ms), move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            f(&c, seq);
        }
    });
}

// ------------------------------------------------------------------ estado

/// Lo que se está creando.
struct Create {
    channel: u64,
    message: Option<u64>,
    post: bool,
    announcement: bool,
    tags: Vec<(Tag, bool)>,
    require_tag: bool,
    /// Enviado: se espera la respuesta.
    sent: bool,
}

#[derive(Default)]
struct State {
    /// Servidor y canal de la lista abierta.
    panel: Option<(u64, Listing)>,
    create: Option<Create>,
    /// Resumen de los hilos del canal abierto, para saber si cambió algo.
    /// Una por lado (dos chats en paralelo).
    summary: [u64; 2],
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn ui(c: &Controller) -> ThreadOps<'_> {
    c.window.global::<ThreadOps>()
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    with(|s| *s = State::default());
    let g = ctrl.window.global::<ThreadOps>();
    let weak = Rc::downgrade(ctrl);
    g.on_action(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            action(&c, &what, &arg);
        }
    });
    let weak = Rc::downgrade(ctrl);
    g.on_load_message(move |id| {
        if let Some(c) = weak.upgrade() {
            load_message(&c, &id);
        }
    });
}

fn guild_of(s: &Store, id: u64) -> Option<&Guild> {
    s.guilds().iter().find(|g| g.id == id)
}

/// Permisos de hilos en `channel`.
pub(super) fn rights(s: &Store, guild: u64, channel: u64) -> Rights {
    guild_of(s, guild).map_or_else(Rights::default, |g| ops::rights(g, s.me().id, channel))
}

fn offers(s: &Store, guild: u64, t: &Thread) -> Offers {
    ops::offers(t, s.me().id, rights(s, guild, t.parent_id))
}

/// Canal que puede tener hilos: el abierto, o el del hilo abierto.
fn host(s: &Store, open: u64) -> Option<(u64, u64, ChannelKind)> {
    let r = s.channel_ref(open)?;
    let guild = r.guild?;
    match r.kind {
        ChannelKind::Thread => {
            let parent = s.thread(open)?.parent_id;
            Some((guild, parent, s.channel_ref(parent)?.kind))
        }
        kind @ (ChannelKind::Text | ChannelKind::Announcement) => Some((guild, open, kind)),
        _ => None,
    }
}

// ------------------------------------------------------------------- menús

/// Se abrió el menú de un servidor, canal o hilo.
pub(super) fn menu_opened(c: &Controller, target: Target) {
    let g = ui(c);
    let s = lock(&c.store);
    let (mut list, mut create, mut post) = (false, false, false);
    let mut offer = Offers::default();
    let mut locked = false;
    let mut find = matches!(target, Target::Guild(_));
    if let Target::Channel(guild, id) = target
        && let Some(r) = s.channel_ref(id)
    {
        match (guild, r.kind) {
            (Some(guild), ChannelKind::Text | ChannelKind::Announcement) => {
                let rights = rights(&s, guild, id);
                (list, find) = (true, true);
                create = rights.create_public || rights.create_private;
            }
            (Some(guild), ChannelKind::Forum) => post = rights(&s, guild, id).post,
            (Some(guild), ChannelKind::Thread) => {
                if let Some(t) = s.thread(id) {
                    offer = offers(&s, guild, t);
                    locked = t.locked;
                }
            }
            (None, _) => find = true,
            _ => {}
        }
    }
    drop(s);
    g.set_menu_list(list);
    g.set_menu_create(create);
    g.set_menu_post(post);
    g.set_menu_join(offer.join);
    g.set_menu_leave(offer.leave);
    g.set_menu_archive(offer.archive);
    g.set_menu_reopen(offer.reopen);
    g.set_menu_lock(if offer.lock { 1 + i32::from(locked) } else { 0 });
    g.set_menu_find(find);
}

/// Acciones 50–59 del menú.
pub(super) fn menu_action(c: &Controller, target: Target, what: i32) {
    if let Target::Guild(g) = target {
        if what == 59 {
            search::open_guild(c, g);
        }
        return;
    }
    let Target::Channel(_, id) = target else {
        return;
    };
    match what {
        50 => open_panel(c, id),
        51 => create_in(c, id),
        52 => change(c, id, "join"),
        53 => change(c, id, "leave"),
        54 => change(c, id, "archive"),
        55 => change(c, id, "reopen"),
        56 => change(c, id, "lock"),
        57 => {
            if forum::open(c, id) {
                forum::new_post(c);
            }
        }
        58 => search::open_channel(c, id),
        _ => {}
    }
}

/// Menú de un mensaje: «Crear hilo» o «Ver hilo».
fn load_message(c: &Controller, id: &str) {
    let (create, view) = message_rows(c, id).unwrap_or_default();
    let g = ui(c);
    g.set_message_create(create);
    g.set_message_view(view);
}

fn message_rows(c: &Controller, id: &str) -> Option<(bool, bool)> {
    let id: u64 = id.parse().ok()?;
    let ch = c.state.borrow().open?;
    let s = lock(&c.store);
    let (guild, channel, _) = host(&s, ch)?;
    if channel != ch {
        return None;
    }
    let m = s.messages(ch).iter().find(|m| m.id == id)?;
    let has = s.thread(id).is_some() || m.extra.as_ref().is_some_and(|x| x.thread.is_some());
    let can = !has && !is_system_kind(m.kind) && rights(&s, guild, ch).create_public;
    Some((can, has))
}

// ---------------------------------------------------------------- acciones

fn action(c: &Controller, what: &str, arg: &str) {
    let id = || arg.parse::<u64>().ok();
    match what {
        "panel" => {
            let open = c.state.borrow().open;
            if let Some(ch) = open {
                open_panel(c, ch);
            }
        }
        "close" => close_panel(c),
        "tab" => tab(c, arg == "1"),
        "page" => page(c, arg),
        "retry" => ask(c),
        "open" => {
            if let Some(id) = id() {
                open_card(c, id);
            }
        }
        "join" | "leave" | "archive" | "reopen" | "lock" => {
            let target = id().or(c.state.borrow().open);
            if let Some(t) = target {
                change(c, t, what);
            }
        }
        "parent" => parent(c),
        "new" => {
            let ch = with(|s| s.panel.as_ref().map(|p| p.1.query.channel));
            if let Some(ch) = ch {
                create_in(c, ch);
            }
        }
        "from-message" => {
            if let Some(id) = id() {
                create_from(c, id);
            }
        }
        "view-message" => {
            if let Some(id) = id() {
                open_id(c, id);
            }
        }
        "tag" => {
            if let Some(id) = id() {
                toggle_tag(c, id);
            }
        }
        "confirm" => confirm(c),
        "create-close" => close_create(c),
        _ => {}
    }
}

/// Abre (o refresca) la lista de hilos del canal `ch` o del de su hilo.
fn open_panel(c: &Controller, ch: u64) {
    let found = {
        let s = lock(&c.store);
        host(&s, ch).map(|(guild, channel, _)| {
            let name = s.channel_ref(channel).map(|r| display_line(r.name));
            let r = rights(&s, guild, channel);
            (
                guild,
                channel,
                name.unwrap_or_default(),
                r.create_public || r.create_private,
            )
        })
    };
    let Some((guild, channel, name, can)) = found else {
        return;
    };
    with(|s| {
        s.panel = Some((
            guild,
            Listing::of(Query {
                channel,
                archived: Some(false),
                ..Query::default()
            }),
        ));
    });
    let g = ui(c);
    g.set_channel(name.into());
    g.set_can_create(can);
    g.set_tab(0);
    g.set_open(true);
    ask(c);
}

pub(super) fn close_panel(c: &Controller) {
    with(|s| s.panel = None);
    let g = ui(c);
    g.set_open(false);
    g.set_rows(ModelRc::default());
    g.set_note("".into());
    g.set_loading(false);
}

fn tab(c: &Controller, archived: bool) {
    with(|s| {
        if let Some((_, l)) = &mut s.panel {
            l.query.archived = Some(archived);
            l.query.page = 0;
        }
    });
    ui(c).set_tab(i32::from(archived));
    ask(c);
}

fn page(c: &Controller, arg: &str) {
    with(|s| {
        if let Some((_, l)) = &mut s.panel {
            l.query.page = if arg == "+" {
                l.query.page + 1
            } else {
                l.query.page.saturating_sub(1)
            };
        }
    });
    ask(c);
}

fn ask(c: &Controller) {
    let sent = with(|s| {
        s.panel.as_mut().is_some_and(|(_, l)| {
            l.cards.clear();
            l.ask(c)
        })
    });
    let g = ui(c);
    g.set_rows(ModelRc::default());
    g.set_failed(!sent);
    g.set_loading(sent);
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
    with(|s| s.panel.as_ref().is_some_and(|(_, l)| l.again(c, seq)));
}

/// «Ana · 12 mensajes · 18/12/2026 21:05».
pub(super) fn detail(author: &str, messages: u32, when: &str) -> String {
    let count = match messages {
        0 => t!("sin mensajes").to_owned(),
        1 => t!("1 mensaje").into(),
        n => tf!("{} mensajes", n),
    };
    let mut parts = Vec::with_capacity(3);
    if !author.is_empty() {
        parts.push(author.to_owned());
    }
    parts.push(count);
    parts.push(when.to_owned());
    parts.join(" · ")
}

/// Quién abrió el hilo, si se sabe.
pub(super) fn author_of(s: &Store, guild: u64, card: &Card) -> String {
    card.owner
        .and_then(|id| user_name(s, Some(guild), None, id))
        .unwrap_or_else(|| card.author.clone())
}

pub fn thread_row(s: &Store, guild: u64, card: &Card, now: u64, offset_min: i32) -> ThreadRow {
    let t = card.thread();
    let o = offers(s, guild, &t);
    ThreadRow {
        id: card.id.to_string().into(),
        name: card.name.as_str().into(),
        detail: detail(
            &author_of(s, guild, card),
            card.messages,
            &format_time(card.last_ms(), now, offset_min, false),
        )
        .into(),
        locked: card.locked,
        private: card.private,
        joined: card.joined,
        join: o.join,
        leave: o.leave,
        archive: o.archive,
        reopen: o.reopen,
    }
}

fn show_panel(c: &Controller) {
    let now = now_ms();
    let view = with(|st| {
        let (guild, l) = st.panel.as_ref()?;
        let s = lock(&c.store);
        // Lo que cambió de estado ya no es de esta pestaña.
        let rows: Vec<ThreadRow> = l
            .cards
            .iter()
            .filter(|card| l.query.archived.is_none_or(|a| a == card.archived))
            .map(|card| thread_row(&s, *guild, card, now, c.offset_min))
            .collect();
        Some((rows, l.query.page, l.more, l.query.archived == Some(true)))
    });
    let Some((rows, page, more, archived)) = view else {
        return;
    };
    let g = ui(c);
    g.set_note(
        match (rows.is_empty(), archived) {
            (false, _) => "",
            (true, false) => t!("No hay hilos activos en este canal."),
            (true, true) => t!("No hay hilos archivados en este canal."),
        }
        .into(),
    );
    g.set_failed(false);
    g.set_loading(false);
    g.set_page(i32::try_from(page).unwrap_or(0) + 1);
    g.set_more(more);
    g.set_rows(ModelRc::new(VecModel::from(rows)));
}

/// Abre un hilo de la lista o de un foro. Si no estaba en el Store, entra
/// mientras se lee.
fn open_card(c: &Controller, id: u64) {
    let card = with(|s| {
        s.panel
            .as_ref()
            .and_then(|(_, l)| l.cards.iter().find(|x| x.id == id).cloned())
    });
    match card {
        Some(card) => visit(c, &card),
        None => open_id(c, id),
    }
}

pub(super) fn visit(c: &Controller, card: &Card) {
    lock(&c.store).visit_thread(card.thread());
    if !c.can_open(card.id) {
        c.show_error(t!("No puedes abrir ese hilo."));
        return;
    }
    menu::go_to(c, card.id);
}

/// Abre un hilo del que solo se sabe el id (el resumen de un mensaje).
pub(super) fn open_id(c: &Controller, id: u64) {
    if lock(&c.store).thread(id).is_some() {
        menu::go_to(c, id);
    } else {
        c.command(UiCommand::Threads(ThreadOp::Find(id)));
    }
}

/// Unirse, salir, archivar, reabrir o bloquear, si aún se puede.
pub(super) fn change(c: &Controller, id: u64, what: &str) {
    // Una fila de la lista puede no estar en el Store.
    let card = with(|s| {
        s.panel
            .as_ref()
            .and_then(|(_, l)| l.cards.iter().find(|x| x.id == id).cloned())
    });
    let op = {
        let mut s = lock(&c.store);
        if let Some(card) = card {
            s.visit_thread(card.thread());
        }
        let Some((guild, t)) = s
            .channel_owner(id)
            .and_then(|g| s.thread(id).map(|t| (g, t.clone())))
        else {
            return;
        };
        let o = offers(&s, guild, &t);
        let state = |archived, locked| ThreadOp::State {
            thread: id,
            archived,
            locked,
        };
        match what {
            "join" if o.join => ThreadOp::Join(id),
            "leave" if o.leave => ThreadOp::Leave(id),
            "archive" if o.archive => state(Some(true), None),
            "reopen" if o.reopen => state(Some(false), None),
            "lock" if o.lock => state(None, Some(!t.locked)),
            _ => return,
        }
    };
    c.command(UiCommand::Threads(op));
}

/// Del hilo abierto a su canal o foro.
fn parent(c: &Controller) {
    let Some(open) = c.state.borrow().open else {
        return;
    };
    let parent = lock(&c.store).thread(open).map(|t| t.parent_id);
    if let Some(p) = parent
        && !forum::open(c, p)
    {
        menu::go_to(c, p);
    }
}

// ------------------------------------------------------------------- crear

/// «Crear hilo» en un canal.
fn create_in(c: &Controller, channel: u64) {
    let found = {
        let s = lock(&c.store);
        host(&s, channel).map(|(guild, ch, kind)| (ch, kind, rights(&s, guild, ch)))
    };
    let Some((channel, kind, r)) = found.filter(|f| f.2.create_public || f.2.create_private) else {
        return;
    };
    start_create(
        c,
        CREATE_CHANNEL,
        Create {
            channel,
            message: None,
            post: false,
            announcement: kind == ChannelKind::Announcement,
            tags: Vec::new(),
            require_tag: false,
            sent: false,
        },
        "",
        "",
    );
    let g = ui(c);
    // En un canal de anuncios los hilos son siempre públicos.
    g.set_can_private(r.create_private && r.create_public && kind == ChannelKind::Text);
    g.set_create_private(!r.create_public);
}

/// «Crear hilo» desde un mensaje: se propone su texto como nombre.
fn create_from(c: &Controller, message: u64) {
    let Some(channel) = c.state.borrow().open else {
        return;
    };
    if message_rows(c, &message.to_string()) != Some((true, false)) {
        return;
    }
    let (author, text) = {
        let s = lock(&c.store);
        let Some(m) = s.messages(channel).iter().find(|m| m.id == message) else {
            return;
        };
        let guild = s.channel_owner(channel).filter(|&g| g != 0);
        (
            display_line(&s.user_look(guild, &m.author).0),
            super::search::plain(&s, channel, &m.content),
        )
    };
    let text = super::extras::masked(c, &text);
    let name = cut(&text, 40);
    let quote = if text.is_empty() {
        tf!("{}: (archivo adjunto)", author)
    } else {
        format!("{author}: {}", cut(&text, 160))
    };
    start_create(
        c,
        CREATE_MESSAGE,
        Create {
            channel,
            message: Some(message),
            post: false,
            announcement: false,
            tags: Vec::new(),
            require_tag: false,
            sent: false,
        },
        &name,
        &quote,
    );
}

/// «Nueva publicación» en el foro abierto.
pub(super) fn create_post(c: &Controller, channel: u64, tags: Vec<Tag>, require_tag: bool) {
    start_create(
        c,
        CREATE_POST,
        Create {
            channel,
            message: None,
            post: true,
            announcement: false,
            tags: tags.into_iter().map(|t| (t, false)).collect(),
            require_tag,
            sent: false,
        },
        "",
        if require_tag {
            t!("Este foro pide al menos una etiqueta.")
        } else {
            ""
        },
    );
}

fn start_create(c: &Controller, kind: i32, create: Create, name: &str, quote: &str) {
    with(|s| s.create = Some(create));
    let g = ui(c);
    g.set_create_name(name.into());
    g.set_create_text("".into());
    g.set_create_quote(quote.into());
    g.set_create_error("".into());
    g.set_create_private(false);
    g.set_can_private(false);
    g.set_create_after(2);
    g.set_busy(false);
    show_tags(c);
    g.set_create(kind);
}

fn show_tags(c: &Controller) {
    let rows = with(|s| {
        s.create
            .iter()
            .flat_map(|x| &x.tags)
            .map(|(t, on)| tag_row(t, *on))
            .collect::<Vec<_>>()
    });
    ui(c).set_create_tags(ModelRc::new(VecModel::from(rows)));
}

pub(super) fn tag_row(t: &Tag, on: bool) -> TagRow {
    let label = if t.emoji.is_empty() {
        t.name.clone()
    } else {
        format!("{} {}", t.emoji, t.name)
    };
    TagRow {
        id: t.id.to_string().into(),
        label: label.into(),
        on,
    }
}

fn toggle_tag(c: &Controller, id: u64) {
    with(|s| {
        let Some(create) = &mut s.create else {
            return;
        };
        let used = create.tags.iter().filter(|t| t.1).count();
        if let Some(t) = create.tags.iter_mut().find(|t| t.0.id == id)
            && (t.1 || used < ops::MAX_POST_TAGS)
        {
            t.1 = !t.1;
        }
    });
    show_tags(c);
}

/// Lo que falta para poder crear, o la orden lista.
fn build(
    create: &Create,
    name: &str,
    text: &str,
    private: bool,
    after: i32,
    max_chars: usize,
) -> Result<NewThread, &'static str> {
    let name = ops::clean_name(name).ok_or(t!(NAME_MISSING))?;
    if create.post && text.trim().is_empty() {
        return Err(t!("Escribe el mensaje de la publicación."));
    }
    if text.chars().count() > max_chars {
        return Err(t!("El mensaje es demasiado largo."));
    }
    let tags: Vec<u64> = create.tags.iter().filter(|t| t.1).map(|t| t.0.id).collect();
    if create.require_tag && tags.is_empty() {
        return Err(t!("Elige al menos una etiqueta."));
    }
    Ok(NewThread {
        channel: create.channel,
        message: create.message,
        name,
        kind: match (create.announcement, private) {
            (true, _) => NewKind::Announcement,
            (false, true) => NewKind::Private,
            (false, false) => NewKind::Public,
        },
        content: text.trim().to_owned(),
        tags,
        post: create.post,
        after: usize::try_from(after)
            .ok()
            .and_then(|i| ops::ARCHIVE_AFTER.get(i).copied())
            .unwrap_or(4320),
    })
}

fn confirm(c: &Controller) {
    let g = ui(c);
    let built = with(|s| {
        let create = s.create.as_mut().filter(|x| !x.sent)?;
        let built = build(
            create,
            &g.get_create_name(),
            &g.get_create_text(),
            g.get_create_private(),
            g.get_create_after(),
            super::editor::limit(),
        );
        create.sent = built.is_ok();
        Some(built)
    });
    match built {
        None => {}
        Some(Err(e)) => g.set_create_error(e.into()),
        Some(Ok(new)) => {
            g.set_create_error("".into());
            g.set_busy(true);
            if !c.command(UiCommand::Threads(ThreadOp::Create(Box::new(new)))) {
                create_failed(c, t!("No se pudo enviar; prueba otra vez."));
            }
        }
    }
}

fn create_failed(c: &Controller, text: &str) {
    let open = with(|s| s.create.as_mut().map(|x| x.sent = false).is_some());
    if open {
        ui(c).set_busy(false);
        ui(c).set_create_error(text.into());
    } else {
        c.show_error(text);
    }
}

fn close_create(c: &Controller) {
    with(|s| s.create = None);
    let g = ui(c);
    g.set_create(CREATE_CLOSED);
    g.set_busy(false);
    g.set_create_name("".into());
    g.set_create_text("".into());
    g.set_create_quote("".into());
    g.set_create_tags(ModelRc::default());
}

// --------------------------------------------------------- hilo abierto

/// Barra bajo la cabecera del hilo abierto.
pub(super) fn refresh_bar(c: &Controller) {
    let view = {
        let open = c.state.borrow().open;
        let s = lock(&c.store);
        open.and_then(|id| {
            let t = s.thread(id)?;
            let guild = s.channel_owner(id)?;
            let parent = s.channel_ref(t.parent_id)?;
            let mark = match (t.archived, t.locked) {
                (true, true) => t!(" · archivado y bloqueado"),
                (true, false) => t!(" · archivado"),
                (false, true) => t!(" · bloqueado"),
                (false, false) => "",
            };
            let kind = if parent.kind == ChannelKind::Forum {
                t!("Publicación de ")
            } else if t.private {
                t!("Hilo privado de ")
            } else {
                t!("Hilo de ")
            };
            Some((
                format!("{kind}#{}", display_line(parent.name)),
                mark,
                offers(&s, guild, t),
                t.locked,
            ))
        })
    };
    let g = ui(c);
    let Some((text, mark, o, locked)) = view else {
        g.set_bar(false);
        return;
    };
    g.set_bar_text(text.into());
    g.set_bar_mark(mark.into());
    g.set_bar_join(o.join);
    g.set_bar_leave(o.leave);
    g.set_bar_archive(o.archive);
    g.set_bar_reopen(o.reopen);
    g.set_bar_lock(if o.lock { 1 + i32::from(locked) } else { 0 });
    g.set_bar(true);
}

/// Cambió la conversación abierta: los hilos de visita se van con ella.
pub(super) fn conversation_changed(c: &Controller) {
    leave(c);
    with(|s| s.summary[panes::side(c)] = 0);
    pane_changed(c);
}

/// Suelta los hilos de visita, menos los que se ven en algún lado.
pub(super) fn leave(c: &Controller) {
    let open = [c.state.borrow().open, panes::idle_open(c)];
    let keep: Vec<u64> = open.into_iter().flatten().collect();
    lock(&c.store).leave_threads(&keep);
}

/// Otro lado pasó a ser el activo: la lista de hilos era del anterior.
pub(super) fn pane_changed(c: &Controller) {
    if ui(c).get_open() {
        close_panel(c);
    }
}

// ----------------------------------------------------- resumen en mensajes

/// El hilo de un mensaje bajo su texto, con un enlace que lo abre.
pub(super) fn decorate(c: &Controller, channel: u64, rows: &mut [RowData]) {
    let s = lock(&c.store);
    let in_thread = s.thread(channel).map(|t| t.parent_id);
    if s.channel_owner(channel).unwrap_or(0) == 0 {
        return;
    }
    let msgs = s.messages(channel);
    for (r, m) in rows.iter_mut().filter_map(|r| {
        let id: u64 = r.id.parse().ok()?;
        let at = msgs.binary_search_by_key(&id, |m| m.id).ok()?;
        Some((r, &msgs[at]))
    }) {
        // Dentro del hilo, el aviso inicial lleva al mensaje de origen.
        if let Some(parent) = in_thread {
            if m.kind == 21 {
                r.controls.push((
                    "button-link",
                    tf!(
                        "Ver el mensaje original{}{}{}/{}",
                        LINK_SEP,
                        LINK_MESSAGE,
                        parent,
                        channel
                    ),
                ));
            }
            continue;
        }
        let known = m.extra.as_ref().and_then(|x| x.thread.as_deref());
        let Some(id) = known.map(|t| t.id).or_else(|| {
            // Abierto mientras el mensaje ya estaba en pantalla.
            s.thread(m.id).map(|t| t.id)
        }) else {
            continue;
        };
        r.controls.push((
            "button-link",
            format!(
                "{}{LINK_SEP}{LINK_THREAD}{id}",
                summary(s.thread(id), known.map(|t| (t.name.as_str(), t.messages)),)
            ),
        ));
    }
}

/// «Hilo: Ideas · 12 mensajes · archivado».
pub fn summary(live: Option<&Thread>, seen: Option<(&str, u32)>) -> String {
    let (name, count) = seen.unwrap_or_default();
    let name = live.map_or(name, |t| t.name.as_str());
    let count = live.map_or(count, |t| count.max(u32::from(t.messages)));
    let mut out = tf!("Hilo: {}", cut(&display_line(name), 60));
    match count {
        0 => {}
        1 => out.push_str(t!(" · 1 mensaje")),
        n => out.push_str(&tf!(" · {} mensajes", n)),
    }
    if live.is_some_and(|t| t.archived) {
        out.push_str(t!(" · archivado"));
    }
    out
}

/// `true`: era un enlace de hilo o de mensaje, no va al navegador.
pub(super) fn own_link(c: &Controller, url: &str) -> bool {
    if let Some(id) = url.strip_prefix(LINK_THREAD) {
        if let Ok(id) = id.parse() {
            open_id(c, id);
        }
        return true;
    }
    if let Some((ch, id)) = url
        .strip_prefix(LINK_MESSAGE)
        .and_then(|s| s.split_once('/'))
    {
        if let (Ok(ch), Ok(id)) = (ch.parse(), id.parse()) {
            search::jump(c, ch, id);
        }
        return true;
    }
    false
}

/// Huella de los hilos del canal abierto que se ven en sus mensajes.
fn threads_mark(s: &Store, channel: u64) -> u64 {
    let mut h = DefaultHasher::new();
    let mut any = false;
    for t in s.visible_threads_of(channel) {
        (t.id, t.name.as_str(), t.messages, t.archived).hash(&mut h);
        any = true;
    }
    if any { h.finish() } else { 0 }
}

fn refresh_summaries(c: &Controller) {
    let refresh = || {
        let Some(open) = c.state.borrow().open else {
            return;
        };
        let mark = threads_mark(&lock(&c.store), open);
        let side = panes::side(c);
        if with(|s| std::mem::replace(&mut s.summary[side], mark) != mark) {
            c.refresh_rows();
        }
    };
    refresh();
    panes::in_idle(c, refresh);
}

// --------------------------------------------------------------- respuestas

/// `true`: la actualización era solo de este módulo.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    match u {
        UiUpdate::Channels(g) => {
            let changed = with(|st| {
                st.panel
                    .as_mut()
                    .is_some_and(|(guild, l)| *guild == *g && l.sync(&lock(&c.store)))
            });
            if changed {
                show_panel(c);
            }
            refresh_summaries(c);
            false
        }
        UiUpdate::Messages(ch) => {
            let in_open = lock(&c.store).thread(*ch).is_some_and(|t| {
                let parent = Some(t.parent_id);
                c.state.borrow().open == parent || panes::idle_open(c) == parent
            });
            if in_open {
                refresh_summaries(c);
            }
            false
        }
        UiUpdate::Threads(r) => {
            reply(c, r);
            true
        }
        _ => false,
    }
}

fn reply(c: &Controller, r: &ThreadReply) {
    match r {
        ThreadReply::List { seq, result } => {
            if forum::listed(c, *seq, result) {
                return;
            }
            let next = with(|s| {
                s.panel
                    .as_mut()
                    .map_or(Next::Stale, |(_, l)| l.answer(*seq, result))
            });
            match next {
                Next::Stale => {}
                Next::Wait(ms) => {
                    ui(c).set_note(t!(INDEXING).into());
                    later(c, ms, retry, *seq);
                }
                Next::Show => show_panel(c),
                Next::Fail(e) => {
                    let g = ui(c);
                    g.set_loading(false);
                    g.set_failed(true);
                    g.set_note(e.into());
                }
            }
        }
        ThreadReply::Forum { forum: id, info } => forum::described(c, *id, info.as_deref()),
        ThreadReply::Found(card) => visit(c, card),
        ThreadReply::Created {
            thread,
            first_failed,
        } => {
            close_create(c);
            menu::go_to(c, *thread);
            if *first_failed {
                c.show_error(t!(
                    "El hilo se creó, pero no se pudo enviar su primer mensaje."
                ));
            }
        }
        ThreadReply::CreateFailed(e) => create_failed(c, e),
        ThreadReply::Done => {}
        ThreadReply::Failed(e) => c.show_error(e),
    }
}

// ------------------------------------------------------------------ guiones

/// Guion del app mock (capturas sin clics).
#[allow(dead_code, reason = "solo lo usa el app mock")]
#[derive(Debug, Clone, PartialEq)]
pub enum ThreadScript {
    /// Una acción del panel: («panel», ""), («tab», "1")…
    Do(&'static str, String),
    /// Abre un foro.
    Forum(u64),
    ForumDo(&'static str, String),
    /// Rellena el diálogo: nombre y texto.
    Fill(&'static str, &'static str),
    /// Acción 50–59 del menú de un canal.
    Menu(u64, i32),
    /// Abre la búsqueda y escribe.
    Search(&'static str),
    SearchDo(&'static str, i32),
    /// Salta a un mensaje.
    Jump(u64, u64),
}

#[allow(dead_code)]
pub fn thread_script(a: ThreadScript) {
    let Some(c) = current() else {
        return;
    };
    match a {
        ThreadScript::Do(what, arg) => action(&c, what, &arg),
        ThreadScript::Forum(id) => {
            forum::open(&c, id);
        }
        ThreadScript::ForumDo(what, arg) => forum::action(&c, what, &arg),
        ThreadScript::Fill(name, text) => {
            ui(&c).set_create_name(name.into());
            ui(&c).set_create_text(text.into());
        }
        ThreadScript::Menu(ch, what) => {
            let guild = lock(&c.store).channel_owner(ch).filter(|&g| g != 0);
            menu_action(&c, Target::Channel(guild, ch), what);
        }
        ThreadScript::Search(text) => search::script(&c, text),
        ThreadScript::SearchDo(what, arg) => search::action(&c, what, arg),
        ThreadScript::Jump(ch, id) => search::jump(&c, ch, id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: u64) -> Card {
        Card {
            id,
            parent: 5,
            name: "Ideas".into(),
            owner: None,
            author: "Ana".into(),
            archived: false,
            locked: false,
            private: false,
            joined: false,
            pinned: false,
            messages: 3,
            last_message_id: None,
            tags: Default::default(),
            preview: String::new(),
            has_image: false,
        }
    }

    #[test]
    fn listing_waits_for_the_index_and_then_gives_up() {
        let mut l = Listing {
            seq: 4,
            ..Listing::default()
        };
        let wait = Ok(Answer::NotReady(700));
        assert_eq!(l.answer(3, &wait), Next::Stale);
        for _ in 0..MAX_TRIES {
            assert_eq!(l.answer(4, &wait), Next::Wait(700));
        }
        assert_eq!(l.answer(4, &wait), Next::Fail(INDEX_SLOW.into()));
        let page = Page {
            cards: vec![card(9)],
            more: true,
            total: 40,
        };
        assert_eq!(l.answer(4, &Ok(Answer::Ready(page))), Next::Show);
        assert_eq!((l.cards.len(), l.more, l.total), (1, true, 40));
        assert_eq!(l.answer(4, &Err("x".into())), Next::Fail("x".into()));
    }

    #[test]
    fn page_count_is_capped_by_the_offset() {
        assert_eq!(pages(0, 9975), 1);
        assert_eq!(pages(25, 9975), 1);
        assert_eq!(pages(26, 9975), 2);
        assert_eq!(pages(1_000_000, 9975), 400);
    }

    #[test]
    fn detail_and_summary_read_well() {
        assert_eq!(detail("Ana", 1, "hoy"), "Ana · 1 mensaje · hoy");
        assert_eq!(detail("", 0, "hoy"), "sin mensajes · hoy");
        assert_eq!(
            summary(None, Some(("Debate", 12))),
            "Hilo: Debate · 12 mensajes"
        );
        let live = Thread {
            archived: true,
            name: "Nuevo nombre".into(),
            messages: 20,
            ..card(9).thread()
        };
        assert_eq!(
            summary(Some(&live), Some(("Debate", 12))),
            "Hilo: Nuevo nombre · 20 mensajes · archivado"
        );
        assert_eq!(
            summary(Some(&card(9).thread()), None),
            "Hilo: Ideas · 3 mensajes"
        );
    }

    #[test]
    fn creating_asks_for_what_is_missing() {
        let tag = Tag {
            id: 7,
            name: "Ayuda".into(),
            emoji: String::new(),
            moderated: false,
        };
        let mut post = Create {
            channel: 11,
            message: None,
            post: true,
            announcement: false,
            tags: vec![(tag, false)],
            require_tag: true,
            sent: false,
        };
        let go = |x: &Create, name: &str, text: &str| build(x, name, text, false, 1, 2000);
        assert_eq!(go(&post, "  ", "x"), Err(NAME_MISSING));
        assert!(go(&post, "Duda", " ").is_err());
        assert!(go(&post, "Duda", &"x".repeat(2001)).is_err());
        assert_eq!(go(&post, "Duda", "x"), Err("Elige al menos una etiqueta."));
        post.tags[0].1 = true;
        let new = go(&post, " Duda ", " x ").unwrap();
        assert_eq!(
            (new.name.as_str(), new.content.as_str(), new.after),
            ("Duda", "x", 1440)
        );
        assert_eq!(new.tags, [7]);
        let channel = Create {
            post: false,
            require_tag: false,
            ..post
        };
        assert_eq!(
            build(&channel, "n", "", true, 9, 2000).unwrap().kind,
            NewKind::Private
        );
    }
}
