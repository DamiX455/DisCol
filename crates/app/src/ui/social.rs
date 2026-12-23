//! Amigos, bloqueados y grupos de MD: la página de amigos (al abrir
//! «Mensajes directos»), las filas de amistad en el menú de cualquier
//! persona, los diálogos de grupo y los mensajes ocultos de bloqueados.
//!
//! Memoria: con todo cerrado solo quedan unos identificadores vacíos. La
//! página guarda 8 bytes por persona; cada fila se compone del Store cuando
//! la lista la dibuja, y solo entonces pide su avatar.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use dl_core::guild_ops::IconChange;
use dl_core::model::{ChannelKind, group_name};
use dl_core::relationships::{RelKind, Relation};
use dl_core::social_ops as ops;
use dl_core::store::Store;
use dl_core::text::display_line;
use slint::{ComponentHandle, Image, Model, ModelNotify, ModelRc, ModelTracker, Timer};

use super::menu::Target;
use super::{
    Controller, ImageReq, LIST_AVATAR_SIDE, RowData, Selection, cdn, current, inbox, initials,
    lock, messages, rich, scaled, side_key, user_name, voice_avatar_req,
};
use crate::bridge::{ImageKey, SocialOp, SocialReply, UiCommand, UiUpdate};
use crate::{FriendRow, FriendsOps, PickPerson, SocialOps};

const PAGE_CLOSED: i32 = 0;
const PAGE_UNFRIEND: i32 = 1;
const PAGE_BLOCK: i32 = 2;
const PAGE_NICK: i32 = 3;
const PAGE_CREATE: i32 = 4;
const PAGE_ADD: i32 = 5;
const PAGE_EDIT: i32 = 6;
const PAGE_PEOPLE: i32 = 7;
const PAGE_LEAVE: i32 = 8;
const PAGE_TRANSFER: i32 = 9;
const PAGE_KICK: i32 = 10;
const PAGE_CAPTCHA: i32 = 11;

const TAB_ONLINE: i32 = 0;
const TAB_ALL: i32 = 1;
const TAB_PENDING: i32 = 2;
const TAB_BLOCKED: i32 = 3;

/// Avatares de la página, de la bandeja y de los diálogos (los mismos
/// píxeles que la lista de miembros).
pub(super) const AVATAR: u32 = 32;
/// Icono grande de «Editar grupo».
const ICON_PREVIEW: f32 = 64.0;
/// Cuánto se espera al MD nuevo antes de olvidar que era para llamar.
const CALL_WAIT: Duration = Duration::from_secs(15);
/// Enlaces propios de un mensaje oculto; nunca llegan al navegador.
const SHOW: &str = "discol:bloqueado/";
const HIDE: &str = "discol:bloqueado-ocultar/";
/// Aquí se resuelve a mano lo que Discord pida.
const WEB: &str = "https://discord.com/channels/@me";

#[derive(Default)]
struct State {
    /// Persona del menú abierto.
    menu: Option<(u64, String)>,
    /// Persona y grupo del diálogo.
    user: u64,
    channel: u64,
    picked: Vec<u64>,
    icon: Option<IconChange>,
    /// Nombre propio del grupo al abrir «Editar grupo».
    old_name: String,
    /// Descarta un icono elegido para un diálogo que ya se cerró.
    pick_seq: u64,
    /// El diálogo salió de «Personas del grupo»: se vuelve a él.
    back: bool,
    /// Aviso cuando Discord acepte la orden en curso.
    notice: Option<String>,
    /// Nombre para el grupo que se está creando.
    new_name: String,
    /// Llamar a esta persona en cuanto exista su MD.
    call_to: Option<(u64, Instant)>,
    /// Mensajes de bloqueados que se pidió ver.
    revealed: Vec<u64>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static WANTED: RefCell<Vec<ImageReq>> = const { RefCell::new(Vec::new()) };
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static FRIENDS: RefCell<Option<Rc<Lazy<FriendRow>>>> = const { RefCell::new(None) };
    static PEOPLE: RefCell<Option<Rc<Lazy<PickPerson>>>> = const { RefCell::new(None) };
}

// ------------------------------------------------------- listas perezosas

/// Lista de ids: cada fila se compone cuando se va a dibujar, así una lista
/// de mil personas ocupa 8 KB y no cientos.
pub(super) struct Lazy<T> {
    ids: RefCell<Vec<u64>>,
    notify: ModelNotify,
    row: fn(&Controller, u64) -> T,
}

impl<T: Clone + Default + 'static> Lazy<T> {
    pub(super) fn new(row: fn(&Controller, u64) -> T) -> Rc<Self> {
        Rc::new(Self {
            ids: RefCell::default(),
            notify: ModelNotify::default(),
            row,
        })
    }

    /// Con los mismos ids solo se repintan las filas a la vista.
    pub(super) fn set(&self, ids: Vec<u64>) {
        if *self.ids.borrow() == ids {
            self.touch();
        } else {
            *self.ids.borrow_mut() = ids;
            self.notify.reset();
        }
    }

    /// Cambió algo de lo que enseñan (avatar, estado).
    pub(super) fn touch(&self) {
        let n = self.ids.borrow().len();
        (0..n).for_each(|i| self.notify.row_changed(i));
    }
}

impl<T: Clone + Default + 'static> Model for Lazy<T> {
    type Data = T;

    fn row_count(&self) -> usize {
        self.ids.borrow().len()
    }

    fn row_data(&self, i: usize) -> Option<T> {
        let id = *self.ids.borrow().get(i)?;
        Some(current().map(|c| (self.row)(&c, id)).unwrap_or_default())
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// El avatar si ya está; si no, se pide después del dibujado en curso.
pub(super) fn avatar_image(c: &Controller, user: u64, hash: Option<&str>) -> Image {
    cached(
        c,
        hash.and_then(|h| voice_avatar_req(user, h, super::visual::list(AVATAR), c.scale())),
    )
}

fn cached(c: &Controller, req: Option<ImageReq>) -> Image {
    let Some(req) = req else {
        return Image::default();
    };
    if let Some(px) = c.images.borrow_mut().get(&req.key) {
        return px.image();
    }
    WANTED.with(|w| w.borrow_mut().push(req));
    if !ARMED.replace(true) {
        Timer::single_shot(Duration::ZERO, || {
            ARMED.set(false);
            let wanted = WANTED.take();
            if let Some(c) = current() {
                c.request(wanted);
            }
        });
    }
    Image::default()
}

/// Icono de un grupo en la lista de MD. La clave lleva el id del canal, que
/// nunca coincide con el de una persona.
pub(super) fn group_icon_req(channel: u64, hash: &str, scale: f32) -> Option<ImageReq> {
    let side = scaled(super::visual::list(LIST_AVATAR_SIDE), scale);
    Some(ImageReq {
        url: cdn::group_icon(channel, hash, side)?,
        key: ImageKey::ListAvatar(channel, hash.into(), side_key(side)),
        w: side,
        h: side,
    })
}

// --------------------------------------------------------------- conexión

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let owner = lock(&ctrl.store).me().id;
    load_aliases(owner);
    STATE.with(|s| *s.borrow_mut() = State::default());
    FRIENDS.with(|f| *f.borrow_mut() = None);
    PEOPLE.with(|p| *p.borrow_mut() = None);
    let weak = Rc::downgrade(ctrl);
    ctrl.window
        .global::<FriendsOps>()
        .on_action(move |what, arg| {
            if let Some(c) = weak.upgrade() {
                friends_action(&c, &what, &arg);
            }
        });
    let weak = Rc::downgrade(ctrl);
    ctrl.window
        .global::<SocialOps>()
        .on_action(move |what, arg| {
            if let Some(c) = weak.upgrade() {
                dialog_action(&c, &what, &arg);
            }
        });
}

fn friends_of(c: &Controller) -> FriendsOps<'_> {
    c.window.global::<FriendsOps>()
}

fn ops_of(c: &Controller) -> SocialOps<'_> {
    c.window.global::<SocialOps>()
}

/// Envía la orden; `false` si no cupo (el aviso ya salió).
fn send(c: &Controller, op: SocialOp) -> bool {
    c.command(UiCommand::Social(op))
}

// ------------------------------------------------------- página de amigos

/// La página se ve con «Mensajes directos» elegido y ninguna conversación
/// abierta. Lo llama `refresh_channels`, por donde pasan todos los cambios
/// de conversación; si no cambia nada, no cuesta nada.
pub(super) fn sync(c: &Controller) {
    let open = {
        let st = c.state.borrow();
        st.selection == Some(Selection::Dms) && st.open.is_none()
    } && c.visible.get();
    let g = friends_of(c);
    if g.get_open() == open {
        return;
    }
    if open {
        let model = Lazy::new(friend_row);
        g.set_rows(ModelRc::from(model.clone()));
        FRIENDS.with(|f| *f.borrow_mut() = Some(model));
        g.set_tab(TAB_ONLINE);
        g.set_open(true);
        refresh_friends(c);
        rich::own_changed();
    } else {
        FRIENDS.with(|f| *f.borrow_mut() = None);
        g.set_open(false);
        g.set_rows(ModelRc::default());
        for clear in [
            FriendsOps::set_query,
            FriendsOps::set_add_text,
            FriendsOps::set_add_note,
            FriendsOps::set_heading,
            FriendsOps::set_empty,
        ] {
            clear(&g, "".into());
        }
        g.set_add_busy(false);
        rich::own_changed();
    }
}

/// Contador de «Amigos» y del botón de MD (con el Store ya bloqueado).
pub(super) fn pending(c: &Controller, s: &Store) -> i32 {
    let n = i32::try_from(s.relations().incoming()).unwrap_or(i32::MAX);
    let g = friends_of(c);
    if g.get_pending() != n {
        g.set_pending(n);
    }
    n
}

fn online(s: &Store, user: u64) -> bool {
    s.peer(user).is_some_and(|p| p.status != "offline")
}

// Apodos privados. Solo los consulta la presentación, nunca el Store ni la red.
type Names = std::collections::BTreeMap<u64, String>;
const MAX_ALIASES: usize = 256;
thread_local! {
    static ALIASES: RefCell<(u64, Names)> = const { RefCell::new((0, Names::new())) };
}

fn alias_file(owner: u64) -> String {
    format!("apodos-{owner}.json")
}

fn read_aliases(text: &str) -> Names {
    let mut names: Names = serde_json::from_str(text).unwrap_or_default();
    names.retain(|id, name| {
        *id > 0
            && !name.trim().is_empty()
            && name.chars().count() <= ops::MAX_NICK
            && !name.contains(char::is_control)
    });
    names.into_iter().take(MAX_ALIASES).collect()
}

fn load_aliases(owner: u64) {
    if owner != 0 && ALIASES.with_borrow(|(old, _)| *old != owner) {
        let names = crate::prefs::read(&alias_file(owner))
            .map_or_else(Names::new, |text| read_aliases(&text));
        ALIASES.with_borrow_mut(|slot| *slot = (owner, names));
    }
}

pub(super) fn alias(s: &Store, id: u64) -> Option<String> {
    ALIASES.with_borrow(|(owner, names)| {
        if *owner != s.me().id
            || names.is_empty()
            || s.relations().kind(id) != Some(RelKind::Friend)
        {
            return None;
        }
        names.get(&id).cloned()
    })
}

fn save_alias(owner: u64, id: u64, text: String) -> Result<(), &'static str> {
    load_aliases(owner);
    ALIASES.with_borrow_mut(|(_, names)| {
        let mut next = names.clone();
        if text.is_empty() {
            next.remove(&id);
        } else {
            next.insert(id, text);
        }
        if next.len() > MAX_ALIASES {
            return Err(t!("Ya tienes 256 apodos. Quita uno para añadir otro."));
        }
        let file = alias_file(owner);
        let error = t!("No se pudo guardar el apodo en este equipo.");
        let json = serde_json::to_string(&next).map_err(|_| error)?;
        crate::prefs::save(&file, &json);
        if !crate::prefs::is_volatile() && crate::prefs::read(&file).as_ref() != Some(&json) {
            return Err(error);
        }
        *names = next;
        Ok(())
    })
}

fn matches_query(r: &Relation, query: &str) -> bool {
    query.is_empty()
        || r.name().to_lowercase().contains(query)
        || r.username.to_lowercase().contains(query)
}

/// Quién sale en una pestaña, por nombre; en «Pendientes», primero las
/// solicitudes recibidas.
pub fn friend_ids(s: &Store, tab: i32, query: &str) -> Vec<u64> {
    let query = query.trim().to_lowercase();
    let mut found: Vec<(bool, String, u64)> = s
        .relations()
        .all()
        .iter()
        .filter(|r| match tab {
            TAB_ONLINE => r.kind == RelKind::Friend && online(s, r.id),
            TAB_ALL => r.kind == RelKind::Friend,
            TAB_PENDING => matches!(r.kind, RelKind::Incoming | RelKind::Outgoing),
            TAB_BLOCKED => r.kind == RelKind::Blocked,
            _ => false,
        })
        .filter_map(|r| {
            let name = alias(s, r.id)
                .unwrap_or_else(|| r.name().to_owned())
                .to_lowercase();
            (name.contains(&query) || matches_query(r, &query)).then_some((
                r.kind == RelKind::Outgoing,
                name,
                r.id,
            ))
        })
        .collect();
    found.sort_unstable();
    found.into_iter().map(|f| f.2).collect()
}

pub(super) fn refresh_friends(c: &Controller) {
    let Some(model) = FRIENDS.with(|f| f.borrow().clone()) else {
        return;
    };
    let g = friends_of(c);
    let (tab, query) = (g.get_tab(), g.get_query());
    let ids = friend_ids(&lock(&c.store), tab, &query);
    let title = match tab {
        TAB_ONLINE => t!("En línea"),
        TAB_ALL => t!("Todos los amigos"),
        TAB_PENDING => t!("Pendientes"),
        _ => t!("Bloqueados"),
    };
    g.set_heading(format!("{title} — {}", ids.len()).into());
    g.set_empty(
        match tab {
            _ if !query.trim().is_empty() => t!("Nadie coincide con la búsqueda."),
            TAB_ONLINE => t!("No hay amigos en línea ahora mismo."),
            TAB_ALL => t!("Aún no tienes amigos. Pulsa «Añadir amigo» para enviar una solicitud."),
            TAB_PENDING => t!("No hay solicitudes pendientes."),
            _ => t!("No has bloqueado a nadie."),
        }
        .into(),
    );
    model.set(ids);
}

pub(super) fn status_label(status: &str) -> &'static str {
    match status {
        "online" | "streaming" => t!("En línea"),
        "idle" => t!("Ausente"),
        "dnd" => t!("No molestar"),
        _ => t!("Desconectado"),
    }
}

fn activity_line(p: &dl_core::rich::Presence, now: u64, offset: i32) -> String {
    let game = p
        .rich
        .as_deref()
        .and_then(|list| list.iter().find(|r| r.kind == 0));
    let Some(game) = game.filter(|_| p.status != "offline") else {
        return display_line(&p.line);
    };
    let name = display_line(&game.name);
    if game.start_ms == 0 || game.start_ms > now {
        return tf!("Jugando a {}", name);
    }
    let start = super::format_time(game.start_ms, now, offset, false);
    tf!("Jugando a {} · Desde {}", name, start)
}

pub(super) fn friend_row(c: &Controller, id: u64) -> FriendRow {
    let s = lock(&c.store);
    let Some(r) = s.relations().get(id) else {
        return FriendRow::default();
    };
    let name = alias(&s, id).unwrap_or_else(|| display_line(r.name()));
    let seen = s.peer(id).filter(|_| r.kind == RelKind::Friend);
    let status = seen.map_or("offline", |p| p.status);
    let detail = match r.kind {
        RelKind::Incoming => t!("Solicitud de amistad recibida").to_owned(),
        RelKind::Outgoing => t!("Solicitud de amistad enviada").to_owned(),
        RelKind::Blocked => t!("Bloqueado").to_owned(),
        RelKind::Friend => seen
            .map(|p| activity_line(p, super::now_ms(), c.offset_min))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| status_label(status).to_owned()),
    };
    let name = super::extras::masked(c, &name);
    let row = FriendRow {
        id: id.to_string().into(),
        username: super::extras::masked(c, &display_line(&r.username)).into(),
        detail: super::extras::masked(c, &detail).into(),
        status: if r.kind == RelKind::Friend {
            status
        } else {
            ""
        }
        .into(),
        platform: seen.map_or(0, |p| i32::from(p.platform)),
        avatar: Image::default(),
        initials: initials(&name).into(),
        name: name.into(),
        kind: r.kind as i32,
    };
    let hash = r.avatar();
    drop(s);
    FriendRow {
        avatar: avatar_image(c, id, hash.as_deref()),
        ..row
    }
}

/// Llegaron imágenes: las filas a la vista las recogen.
pub(super) fn refresh_images(c: &Controller) {
    let friends = FRIENDS.with(|f| f.borrow().clone());
    if let Some(m) = friends {
        m.touch();
    }
    let people = PEOPLE.with(|p| p.borrow().clone());
    if let Some(m) = people {
        m.touch();
    }
    inbox::refresh_images(c);
    super::space::refresh_images(c);
}

fn friends_action(c: &Controller, what: &str, arg: &str) {
    let g = friends_of(c);
    let user: Option<u64> = arg.parse().ok();
    match what {
        "page" => c.select(Selection::Dms),
        "tab" => {
            g.set_tab(arg.parse().unwrap_or(TAB_ONLINE));
            g.set_query("".into());
            g.set_add_note("".into());
            refresh_friends(c);
        }
        "search" => refresh_friends(c),
        "add" => add_friend(c),
        "group" => open_create(c, None),
        "message" | "call" => {
            if let Some(user) = user {
                message(c, user, what == "call");
            }
        }
        "accept" => {
            if let Some(user) = user {
                send(c, SocialOp::Befriend { user, accept: true });
            }
        }
        // Rechazar, cancelar o desbloquear: nada que confirmar.
        "remove" => {
            if let Some(user) = user
                && lock(&c.store).relations().kind(user) != Some(RelKind::Friend)
            {
                send(c, SocialOp::Remove(user));
            }
        }
        _ => {}
    }
}

fn add_friend(c: &Controller) {
    let g = friends_of(c);
    g.set_add_ok(false);
    let (name, tag) = match ops::parse_username(&g.get_add_text()) {
        Ok(found) => found,
        Err(text) => {
            g.set_add_note(text.into());
            return;
        }
    };
    let known = {
        let s = lock(&c.store);
        if tag.is_none() && s.me().username == name.as_str() {
            Some(t!("Ese eres tú."))
        } else {
            s.relations()
                .all()
                .iter()
                .find(|r| tag.is_none() && r.username == name.as_str())
                .and_then(|r| match r.kind {
                    RelKind::Friend => Some(t!("Ya sois amigos.")),
                    RelKind::Outgoing => Some(t!("Ya le enviaste una solicitud.")),
                    RelKind::Blocked => Some(t!("Le tienes bloqueado: desbloquéale primero.")),
                    RelKind::Incoming => None,
                })
        }
    };
    if let Some(text) = known {
        g.set_add_note(text.into());
        return;
    }
    g.set_add_note("".into());
    g.set_add_busy(send(c, SocialOp::AddFriend { name, tag }));
}

/// Abre (o crea) el MD con alguien y, si se pide, le llama.
pub(super) fn message(c: &Controller, user: u64, call: bool) {
    let existing = lock(&c.store).dm_with(user);
    STATE.with(|s| s.borrow_mut().call_to = None);
    match existing {
        Some(ch) => {
            c.dm_opened(ch);
            if call {
                start_call(ch);
            }
        }
        None => {
            if c.command(UiCommand::OpenDm(user)) && call {
                STATE.with(|s| s.borrow_mut().call_to = Some((user, Instant::now())));
            }
        }
    }
}

/// Tras el evento en curso, el mismo camino que el botón «Llamar».
fn start_call(ch: u64) {
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(c) = current()
            && c.state.borrow().open == Some(ch)
        {
            c.window.invoke_start_call();
        }
    });
}

// ------------------------------------------------------------------ menús

/// Filas de amistad del menú de una persona (o del autor de un mensaje).
pub(super) fn user_menu(c: &Controller, kind: &str, id: &str, name: &str) {
    let open = c.state.borrow().open;
    let found = {
        let s = lock(&c.store);
        id.parse::<u64>()
            .ok()
            .and_then(|id| match kind {
                "message" => s
                    .messages(open?)
                    .iter()
                    .find(|m| m.id == id)
                    .map(|m| m.author.id),
                _ => Some(id),
            })
            .filter(|&user| user != 0 && user != s.me().id)
            .map(|user| {
                let guild = open.and_then(|ch| s.channel_ref(ch)?.guild);
                let name = match s.relations().get(user) {
                    Some(r) => alias(&s, user).unwrap_or_else(|| display_line(r.name())),
                    None if name.is_empty() => {
                        user_name(&s, guild, open, user).unwrap_or_else(|| t!("Alguien").into())
                    }
                    None => name.to_owned(),
                };
                (user, name, s.relations().kind(user).map_or(0, |k| k as i32))
            })
    };
    ops_of(c).set_user_relation(found.as_ref().map_or(-1, |f| f.2));
    STATE.with(|s| s.borrow_mut().menu = found.map(|f| (f.0, f.1)));
}

fn user_action(c: &Controller, what: &str) {
    let Some((user, name)) = STATE.with(|s| s.borrow_mut().menu.take()) else {
        return;
    };
    let kind = lock(&c.store).relations().kind(user);
    let direct = |op: SocialOp, notice: String| {
        if send(c, op) {
            STATE.with(|s| s.borrow_mut().notice = Some(notice));
        }
    };
    match what {
        "message" => message(c, user, false),
        "sounds" => super::sounds_ui::open_person(c, user),
        "ask" => direct(
            SocialOp::Befriend {
                user,
                accept: false,
            },
            tf!("Solicitud de amistad enviada a {}.", name),
        ),
        "accept" => direct(
            SocialOp::Befriend { user, accept: true },
            tf!("{} y tú ya sois amigos.", name),
        ),
        "remove" if kind != Some(RelKind::Friend) => direct(
            SocialOp::Remove(user),
            match kind {
                Some(RelKind::Blocked) => tf!("Desbloqueaste a {}.", name),
                _ => t!("Solicitud retirada.").into(),
            },
        ),
        "nick" => {
            let nick = {
                let s = lock(&c.store);
                let Some(r) = s
                    .relations()
                    .get(user)
                    .filter(|r| r.kind == RelKind::Friend)
                else {
                    return;
                };
                (
                    alias(&s, user).unwrap_or_default(),
                    display_line(&r.username),
                )
            };
            open_dialog(c, PAGE_NICK, user, 0, &nick.1);
            ops_of(c).set_text(nick.0.into());
        }
        "ask-remove" => open_dialog(c, PAGE_UNFRIEND, user, 0, &name),
        "ask-block" => open_dialog(c, PAGE_BLOCK, user, 0, &name),
        _ => {}
    }
}

/// Se abrió el menú del clic derecho: qué ofrece de un MD o un grupo.
pub(super) fn menu_opened(c: &Controller, target: Target) {
    let kind = match target {
        Target::Channel(None, ch) => match lock(&c.store).dm(ch).map(|d| d.kind) {
            Some(ChannelKind::GroupDm) => 1,
            Some(ChannelKind::Dm) => 2,
            _ => 0,
        },
        _ => 0,
    };
    ops_of(c).set_menu_kind(kind);
}

/// Acciones 60–64 del menú (ver `ContextMenu`).
pub(super) fn menu_action(c: &Controller, target: Target, action: i32) {
    let Target::Channel(None, ch) = target else {
        return;
    };
    match action {
        60 => open_edit(c, ch),
        61 => open_group(c, PAGE_ADD, ch),
        62 => open_group(c, PAGE_PEOPLE, ch),
        63 => open_group(c, PAGE_LEAVE, ch),
        64 => {
            let with = lock(&c.store)
                .dm(ch)
                .and_then(|d| d.recipients().first().map(|u| u.id));
            open_create(c, with);
        }
        _ => {}
    }
}

// --------------------------------------------------------------- diálogos

/// Deja el diálogo vacío en `page` (suelta imágenes, listas y textos).
fn open_dialog(c: &Controller, page: i32, user: u64, channel: u64, name: &str) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.user = user;
        s.channel = channel;
        s.picked = Vec::new();
        s.icon = None;
        s.old_name = String::new();
        s.pick_seq += 1;
        s.back = false;
        s.new_name = String::new();
    });
    let group = lock(&c.store)
        .dm(channel)
        .map(|d| display_line(&d.name))
        .unwrap_or_default();
    let g = ops_of(c);
    g.set_busy(false);
    g.set_error("".into());
    g.set_name(name.into());
    g.set_group(group.into());
    g.set_text("".into());
    g.set_query("".into());
    g.set_picked(0);
    g.set_room(0);
    g.set_silent(false);
    g.set_icon(Image::default());
    g.set_initials("".into());
    g.set_status("".into());
    g.set_owner(false);
    let lists = matches!(page, PAGE_CREATE | PAGE_ADD | PAGE_PEOPLE);
    let model = lists.then(|| Lazy::new(pick_row));
    g.set_people(match &model {
        Some(m) => ModelRc::from(m.clone()),
        None => ModelRc::default(),
    });
    PEOPLE.with(|p| *p.borrow_mut() = model);
    g.set_page(page);
    if lists {
        refresh_people(c);
    }
}

fn close_dialog(c: &Controller) {
    open_dialog(c, PAGE_CLOSED, 0, 0, "");
}

fn open_group(c: &Controller, page: i32, ch: u64) {
    if lock(&c.store)
        .dm(ch)
        .is_some_and(|d| d.kind == ChannelKind::GroupDm)
    {
        open_dialog(c, page, 0, ch, "");
        ops_of(c).set_owner(owns(c, ch));
    }
}

fn owns(c: &Controller, ch: u64) -> bool {
    let s = lock(&c.store);
    s.dm(ch).and_then(|d| d.group_owner()) == Some(s.me().id)
}

fn open_create(c: &Controller, with: Option<u64>) {
    open_dialog(c, PAGE_CREATE, 0, 0, "");
    if let Some(user) = with
        && lock(&c.store).relations().kind(user) == Some(RelKind::Friend)
    {
        STATE.with(|s| s.borrow_mut().picked.push(user));
        refresh_people(c);
    }
}

fn open_edit(c: &Controller, ch: u64) {
    open_group(c, PAGE_EDIT, ch);
    let found = {
        let s = lock(&c.store);
        s.dm(ch).map(|d| {
            let own = d.name != group_name(d.recipients());
            (
                if own {
                    d.name.to_string()
                } else {
                    String::new()
                },
                d.group_icon()
                    .and_then(|h| group_icon_req(ch, h, c.scale())),
            )
        })
    };
    let Some((name, icon)) = found else {
        return;
    };
    let g = ops_of(c);
    g.set_initials(initials(&g.get_group()).into());
    // El de la lista de MD, sin otra descarga.
    g.set_icon(cached(c, icon));
    g.set_text(name.as_str().into());
    STATE.with(|s| s.borrow_mut().old_name = name);
}

/// Rehace la lista de personas del diálogo y cuántas caben.
fn refresh_people(c: &Controller) {
    let Some(model) = PEOPLE.with(|p| p.borrow().clone()) else {
        return;
    };
    let g = ops_of(c);
    let page = g.get_page();
    let (channel, picked) = STATE.with(|s| {
        let s = s.borrow();
        (s.channel, s.picked.len())
    });
    let (ids, others) = {
        let s = lock(&c.store);
        let inside: Vec<u64> = s
            .dm(channel)
            .map(|d| d.recipients().iter().map(|u| u.id).collect())
            .unwrap_or_default();
        if page == PAGE_PEOPLE {
            let mut ids = vec![s.me().id];
            ids.extend(inside.iter().filter(|&&id| id != s.me().id));
            (ids, inside.len())
        } else {
            let mut ids = friend_ids(&s, TAB_ALL, &g.get_query());
            ids.retain(|id| !inside.contains(id));
            (ids, inside.len())
        }
    };
    g.set_picked(i32::try_from(picked).unwrap_or(0));
    let room = ops::MAX_GROUP_OTHERS.saturating_sub(others + picked);
    g.set_room(i32::try_from(room).unwrap_or(0));
    model.set(ids);
}

fn pick_row(c: &Controller, id: u64) -> PickPerson {
    let (channel, picked) = STATE.with(|s| {
        let s = s.borrow();
        (s.channel, s.picked.contains(&id))
    });
    let (name, username, hash, owner) = {
        let s = lock(&c.store);
        let dm = s.dm(channel);
        let owner = dm.and_then(|d| d.group_owner()) == Some(id);
        let (name, username, hash) = if let Some(r) = s.relations().get(id) {
            (
                alias(&s, id).unwrap_or_else(|| display_line(r.name())),
                r.username.clone(),
                r.avatar(),
            )
        } else {
            let user = if id == s.me().id {
                Some(s.me())
            } else {
                dm.and_then(|d| d.recipients().iter().find(|u| u.id == id))
            };
            match user {
                Some(u) => (
                    display_line(u.display_name()),
                    u.username.clone(),
                    u.avatar.clone(),
                ),
                None => return PickPerson::default(),
            }
        };
        (name, display_line(&username), hash, owner)
    };
    PickPerson {
        id: id.to_string().into(),
        detail: if username == name {
            "".into()
        } else {
            username.into()
        },
        avatar: avatar_image(c, id, hash.as_deref()),
        initials: initials(&name).into(),
        name: name.into(),
        picked,
        owner,
    }
}

fn dialog_action(c: &Controller, what: &str, arg: &str) {
    let g = ops_of(c);
    match what {
        "user" => user_action(c, arg),
        "close" => leave_page(c),
        "browser" => {
            crate::system::open_url(WEB);
            close_dialog(c);
        }
        "search" => refresh_people(c),
        "toggle" => {
            let Ok(id) = arg.parse::<u64>() else {
                return;
            };
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                match s.picked.iter().position(|&p| p == id) {
                    Some(i) => {
                        s.picked.remove(i);
                    }
                    None if g.get_room() > 0 => s.picked.push(id),
                    None => {}
                }
            });
            g.set_error("".into());
            refresh_people(c);
        }
        "transfer" | "kick" => {
            let Ok(user) = arg.parse::<u64>() else {
                return;
            };
            let name = pick_row(c, user).name;
            let ch = STATE.with(|s| s.borrow().channel);
            let page = if what == "kick" {
                PAGE_KICK
            } else {
                PAGE_TRANSFER
            };
            open_dialog(c, page, user, ch, &name);
            STATE.with(|s| s.borrow_mut().back = true);
        }
        "pick-icon" => pick_icon(c),
        "remove-icon" => {
            STATE.with(|s| s.borrow_mut().icon = Some(IconChange::Remove));
            g.set_icon(Image::default());
            g.set_status("".into());
        }
        "confirm" => confirm(c),
        _ => {}
    }
}

/// Cierra el diálogo, o vuelve a «Personas del grupo» si salió de allí.
fn leave_page(c: &Controller) {
    let (back, ch) = STATE.with(|s| {
        let s = s.borrow();
        (s.back, s.channel)
    });
    if back && lock(&c.store).dm(ch).is_some() {
        open_group(c, PAGE_PEOPLE, ch);
    } else {
        close_dialog(c);
    }
}

fn confirm(c: &Controller) {
    let g = ops_of(c);
    let text = g.get_text().trim().to_owned();
    let (user, channel, picked, icon, old) = STATE.with(|s| {
        let s = s.borrow();
        (
            s.user,
            s.channel,
            s.picked.clone(),
            s.icon.clone(),
            s.old_name.clone(),
        )
    });
    let fail = |text: &str| g.set_error(text.into());
    let page = g.get_page();
    if matches!(page, PAGE_CREATE | PAGE_EDIT) && text.chars().count() > ops::MAX_GROUP_NAME {
        fail(t!("El nombre admite 100 caracteres como máximo."));
        return;
    }
    if matches!(page, PAGE_TRANSFER | PAGE_KICK) && !owns(c, channel) {
        fail(t!("El grupo ya no es tuyo."));
        return;
    }
    let op = match page {
        PAGE_UNFRIEND => SocialOp::Remove(user),
        PAGE_BLOCK => SocialOp::Block(user),
        PAGE_NICK => {
            if text.chars().count() > ops::MAX_NICK {
                fail(t!("El apodo admite 32 caracteres como máximo."));
                return;
            }
            let owner = {
                let s = lock(&c.store);
                if s.relations().kind(user) != Some(RelKind::Friend) || s.me().id == 0 {
                    fail(t!("Solo puedes asignar apodos a tus amigos."));
                    return;
                }
                s.me().id
            };
            if let Err(error) = save_alias(owner, user, display_line(&text)) {
                fail(error);
                return;
            }
            close_dialog(c);
            refresh_friends(c);
            rich::own_changed();
            c.refresh_channels();
            super::card::sync(c);
            return;
        }
        PAGE_CREATE if !picked.is_empty() => {
            STATE.with(|s| s.borrow_mut().new_name = text);
            SocialOp::CreateGroup(picked)
        }
        PAGE_ADD if !picked.is_empty() => SocialOp::AddPeople {
            channel,
            people: picked,
        },
        PAGE_EDIT => SocialOp::EditGroup {
            channel,
            name: (text != old).then_some(text),
            icon: icon.unwrap_or(IconChange::Keep),
        },
        PAGE_LEAVE => SocialOp::Leave {
            channel,
            silent: g.get_silent(),
        },
        PAGE_TRANSFER => SocialOp::Transfer {
            channel,
            owner: user,
        },
        PAGE_KICK => SocialOp::RemovePerson { channel, user },
        _ => return,
    };
    g.set_error("".into());
    g.set_busy(send(c, op));
}

/// Selector de imágenes; el recorte se hace en su hilo, nunca en el de Slint.
fn pick_icon(c: &Controller) {
    let owner = crate::system::native_hwnd(c.window.window());
    let preview = (ICON_PREVIEW * c.scale()).round().max(1.0) as u32;
    let generation = c.generation;
    let seq = STATE.with(|s| s.borrow().pick_seq);
    let opened = crate::files::pick_image(owner, t!("Elegir icono del grupo"), move |path| {
        let Some(path) = path else {
            return;
        };
        let here = move |f: Box<dyn FnOnce(&Controller) + Send>| {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(c) = current().filter(|c| c.generation == generation)
                    && STATE.with(|s| s.borrow().pick_seq) == seq
                {
                    f(&c);
                }
            });
        };
        here(Box::new(|c| {
            ops_of(c).set_status(t!("Preparando la imagen…").into());
        }));
        let result = crate::profile_image::prepare_icon(&path, preview);
        here(Box::new(move |c| {
            let g = ops_of(c);
            g.set_status("".into());
            match result {
                Ok(p) => {
                    g.set_icon(Image::from_rgba8(p.preview));
                    g.set_error("".into());
                    STATE.with(|s| s.borrow_mut().icon = Some(IconChange::Set(p.data_uri)));
                }
                Err(text) => g.set_error(text.into()),
            }
        }));
    });
    if !opened {
        ops_of(c).set_error(t!("No se pudo abrir el selector de archivos.").into());
    }
}

// -------------------------------------------------------------- respuestas

/// `true` si la actualización era de este módulo.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    if matches!(u, UiUpdate::Ready) {
        let owner = lock(&c.store).me().id;
        load_aliases(owner);
    }
    inbox::on_update(c, u);
    match u {
        UiUpdate::Social(r) => {
            if !super::space::reply(c, r) {
                reply(c, r);
            }
            return true;
        }
        // Un bloqueado no «está escribiendo».
        UiUpdate::Typing { user_id, .. } => return lock(&c.store).is_blocked(*user_id),
        // READY y los cambios de estado o actividad.
        UiUpdate::Ready | UiUpdate::Guilds | UiUpdate::MemberList if friends_of(c).get_open() => {
            refresh_friends(c);
            rich::own_changed();
        }
        UiUpdate::Channels(0) if ops_of(c).get_page() == PAGE_PEOPLE => {
            let ch = STATE.with(|s| s.borrow().channel);
            if lock(&c.store).dm(ch).is_none() {
                close_dialog(c);
            } else {
                ops_of(c).set_owner(owns(c, ch));
                refresh_people(c);
            }
        }
        UiUpdate::DmOpened(ch) => {
            let call = STATE.with(|s| s.borrow_mut().call_to.take());
            if let Some((user, at)) = call
                && at.elapsed() < CALL_WAIT
                && lock(&c.store).dm_with(user) == Some(*ch)
            {
                start_call(*ch);
            }
        }
        _ => {}
    }
    false
}

fn reply(c: &Controller, r: &SocialReply) {
    let g = friends_of(c);
    match r {
        SocialReply::Changed => {
            // Apodos en la lista de MD, contador, mensajes ocultos.
            c.names.borrow_mut().clear();
            c.refresh_servers();
            c.refresh_channels();
            c.refresh_messages();
            refresh_friends(c);
            rich::own_changed();
        }
        SocialReply::Done => {
            let page = ops_of(c).get_page();
            if page != PAGE_CLOSED && ops_of(c).get_busy() {
                leave_page(c);
            }
            if let Some(text) = STATE.with(|s| s.borrow_mut().notice.take()) {
                c.show_error(&text);
            }
        }
        SocialReply::Asked(name) => {
            g.set_add_busy(false);
            g.set_add_ok(true);
            g.set_add_text("".into());
            g.set_add_note(tf!("Solicitud enviada a {}.", name).into());
        }
        SocialReply::Captcha => {
            g.set_add_busy(false);
            STATE.with(|s| s.borrow_mut().notice = None);
            open_dialog(c, PAGE_CAPTCHA, 0, 0, "");
        }
        SocialReply::GroupCreated(id) => {
            let name = STATE.with(|s| std::mem::take(&mut s.borrow_mut().new_name));
            close_dialog(c);
            c.dm_opened(*id);
            if !name.is_empty() {
                send(
                    c,
                    SocialOp::EditGroup {
                        channel: *id,
                        name: Some(name),
                        icon: IconChange::Keep,
                    },
                );
            }
        }
        SocialReply::Left(id) => {
            // La llamada del grupo se acaba con él.
            let in_call = c.panel.borrow().channel == Some(*id);
            if in_call {
                c.hang_up();
            }
            close_dialog(c);
        }
        SocialReply::Failed(text) => {
            STATE.with(|s| s.borrow_mut().notice = None);
            let d = ops_of(c);
            if d.get_page() != PAGE_CLOSED && d.get_busy() {
                d.set_busy(false);
                d.set_error(text.as_str().into());
            } else if g.get_add_busy() {
                g.set_add_busy(false);
                g.set_add_ok(false);
                g.set_add_note(text.as_str().into());
            } else if !inbox::failed(c, text) {
                c.show_error(text);
            }
        }
        SocialReply::Mentions { .. }
        | SocialReply::Preview { .. }
        | SocialReply::MentionDropped(_) => inbox::reply(c, r),
    }
}

/// La ventana se esconde: no queda ningún diálogo ni lista.
pub(super) fn hidden(c: &Controller) {
    if ops_of(c).get_page() != PAGE_CLOSED {
        close_dialog(c);
    }
    inbox::close(c);
}

// ------------------------------------------------- mensajes de bloqueados

/// Otra conversación: lo que se pidió ver vuelve a estar oculto.
pub(super) fn conversation_changed() {
    STATE.with(|s| s.borrow_mut().revealed = Vec::new());
}

fn link(label: &str, url: &str, id: &str) -> (&'static str, String) {
    (
        "button-link",
        format!("{label}{}{url}{id}", messages::LINK_SEP),
    )
}

/// Tapa los mensajes de bloqueados y las respuestas que los citan. La fila
/// se queda: el mensaje cuenta como leído y se puede mostrar.
pub(super) fn hide_blocked(c: &Controller, channel: u64, rows: &mut [RowData]) {
    let s = lock(&c.store);
    if !s
        .relations()
        .all()
        .iter()
        .any(|r| r.kind == RelKind::Blocked)
    {
        return;
    }
    let revealed = STATE.with(|st| st.borrow().revealed.clone());
    hide_rows(&s, channel, rows, &revealed);
}

pub fn hide_rows(s: &Store, channel: u64, rows: &mut [RowData], revealed: &[u64]) {
    let msgs = s.messages(channel);
    let find = |id: u64| {
        msgs.binary_search_by_key(&id, |m| m.id)
            .ok()
            .map(|i| &msgs[i])
    };
    for r in rows.iter_mut().filter(|r| !r.mine) {
        let Ok(id) = r.id.parse::<u64>() else {
            continue;
        };
        if !r.reply_to.is_empty()
            && find(id)
                .and_then(|m| find(m.referenced_id?))
                .is_some_and(|m| s.is_blocked(m.author.id))
        {
            r.reply_to = t!("Mensaje bloqueado").into();
        }
        if !s.is_blocked(r.author_id) {
            continue;
        }
        if revealed.contains(&id) {
            r.spans.push(("break", String::new()));
            r.spans.push(link(t!("Volver a ocultar"), HIDE, &r.id));
            continue;
        }
        r.author = t!("Persona bloqueada").into();
        r.initials = String::new();
        r.avatar = None;
        r.emojis = Vec::new();
        r.attachments = Vec::new();
        r.embeds = Vec::new();
        r.more_embeds = 0;
        r.controls = Vec::new();
        r.reactions = Vec::new();
        r.reply_to = String::new();
        r.mentions_me = false;
        r.spans = vec![
            ("system", t!("Mensaje bloqueado   ").into()),
            link(t!("Mostrar"), SHOW, &r.id),
        ];
    }
}

/// `true`: «Mostrar» o «Volver a ocultar», no va al navegador.
pub(super) fn own_link(c: &Controller, url: &str) -> bool {
    let id = |prefix: &str| url.strip_prefix(prefix).and_then(|s| s.parse::<u64>().ok());
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(id) = id(SHOW) {
            s.revealed.push(id);
        } else if let Some(id) = id(HIDE) {
            s.revealed.retain(|&r| r != id);
        } else {
            return false;
        }
        true
    }) && {
        c.refresh_messages();
        true
    }
}

// ---------------------------------------------------------------- app mock

/// Acciones de la app falsa, sin clics.
#[cfg(feature = "mock")]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // solo la app falsa
pub enum SocialScript {
    Friends(&'static str, &'static str),
    /// Como escribir en «Añadir amigo» y enviar.
    AddFriend(&'static str),
    Search(&'static str),
    /// Menú del clic derecho de un MD y una de sus acciones (60–64).
    Menu(u64, i32),
    /// Menú de una persona y una de sus filas.
    User(u64, &'static str),
    /// Dentro del diálogo abierto.
    Dialog(&'static str, &'static str),
    Text(&'static str),
    Inbox(&'static str, &'static str),
    /// Pulsa el enlace de un mensaje oculto.
    Reveal(u64),
    /// Abre la lista de amigos del menú en (x, y).
    UserMenu(u64, f32, f32),
}

#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn social_script(a: SocialScript) {
    let Some(c) = current() else {
        return;
    };
    match a {
        SocialScript::Friends(what, arg) => friends_action(&c, what, arg),
        SocialScript::AddFriend(name) => {
            friends_of(&c).set_add_text(name.into());
            add_friend(&c);
        }
        SocialScript::Search(q) => {
            friends_of(&c).set_query(q.into());
            refresh_friends(&c);
        }
        SocialScript::Menu(ch, action) => {
            menu_opened(&c, Target::Channel(None, ch));
            menu_action(&c, Target::Channel(None, ch), action);
        }
        SocialScript::User(user, what) => {
            user_menu(&c, "member", &user.to_string(), "");
            user_action(&c, what);
        }
        SocialScript::Dialog(what, arg) => dialog_action(&c, what, arg),
        SocialScript::Text(text) => ops_of(&c).set_text(text.into()),
        SocialScript::Inbox(what, arg) => inbox::action(&c, what, arg),
        SocialScript::Reveal(id) => {
            // 0: el último mensaje del chat abierto.
            let open = c.state.borrow().open;
            let last = open.and_then(|ch| lock(&c.store).messages(ch).last().map(|m| m.id));
            let id = if id == 0 { last.unwrap_or(0) } else { id };
            own_link(&c, &format!("{SHOW}{id}"));
        }
        SocialScript::UserMenu(user, x, y) => {
            let g = c.window.global::<crate::ModOps>();
            g.invoke_load("member".into(), user.to_string().into(), "".into());
            g.set_menu_id(user.to_string().into());
            g.set_menu_x(x);
            g.set_menu_y(y);
            g.set_menu_open(true);
        }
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
            "relationships": [
                {"id": "2", "type": 1, "nickname": "Zoe", "user": {"id": "2", "username": "ana"}},
                {"id": "3", "type": 1, "user": {"id": "3", "username": "bea"}},
                {"id": "4", "type": 2, "user": {"id": "4", "username": "troll"}},
                {"id": "5", "type": 4, "user": {"id": "5", "username": "aaa"}},
                {"id": "6", "type": 3, "user": {"id": "6", "username": "nico"}}
            ],
            "private_channels": [{"id": "20", "type": 1, "recipients": [{"id": "4", "username": "troll"}]}]
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        s
    }

    fn event(s: &mut Store, kind: &str, data: serde_json::Value) {
        s.apply_dispatch(kind, &serde_json::value::to_raw_value(&data).unwrap())
            .unwrap();
    }

    #[test]
    fn game_before_other_activity_and_no_guessed_start() {
        let now = 1_797_501_900_000;
        let mut s = store();
        for (start, expected) in [
            (now, "Jugando a Juego · Desde 10:05"),
            (0, "Jugando a Juego"),
        ] {
            event(
                &mut s,
                "PRESENCE_UPDATE",
                json!({
                    "user": {"id": "2"}, "status": "online", "activities": [
                        {"type": 2, "name": "Radio"},
                        {"type": 0, "name": "Juego", "timestamps": {"start": start}}
                    ]
                }),
            );
            assert_eq!(activity_line(s.peer(2).unwrap(), now, 0), expected);
        }
    }

    #[test]
    fn private_aliases_are_scoped_and_searchable() {
        let s = store();
        let names = read_aliases(r#"{"2":"Ágata","3":"  ","4":"oculto","5":"a\nb"}"#);
        assert_eq!(names.len(), 2);
        ALIASES.with_borrow_mut(|slot| *slot = (9, names));
        assert_eq!(alias(&s, 2), None);
        ALIASES.with_borrow_mut(|slot| slot.0 = 1);
        assert_eq!(friend_ids(&s, TAB_ALL, "ágat"), [2]);
        assert_eq!(friend_ids(&s, TAB_ALL, "ana"), [2]);
        assert_eq!(alias(&s, 4), None);
        assert_eq!(s.relations().get(2).unwrap().name(), "Zoe");
        ALIASES.with_borrow_mut(|slot| *slot = (0, Names::new()));
    }

    #[test]
    fn tabs_filter_sort_and_search() {
        let mut s = store();
        assert_eq!(friend_ids(&s, TAB_ALL, ""), [3, 2]);
        assert_eq!(friend_ids(&s, TAB_ALL, " ANA "), [2], "por usuario");
        assert_eq!(friend_ids(&s, TAB_ALL, "zo"), [2], "por apodo");
        assert_eq!(friend_ids(&s, TAB_PENDING, ""), [6, 5], "recibidas antes");
        assert_eq!(friend_ids(&s, TAB_BLOCKED, ""), [4]);
        assert!(friend_ids(&s, TAB_ONLINE, "").is_empty());
        let on = json!({"user": {"id": "3"}, "status": "idle", "activities": []});
        event(&mut s, "PRESENCE_UPDATE", on);
        assert_eq!(friend_ids(&s, TAB_ONLINE, ""), [3]);
        assert!(friend_ids(&s, 4, "").is_empty());
    }

    #[test]
    fn blocked_messages_are_hidden_until_asked() {
        let mut s = store();
        s.open_channel(20);
        for (id, author, reply) in [(100, 4, None), (101, 2, Some(100)), (102, 4, None)] {
            let mut m = json!({"id": id, "channel_id": 20, "content": "algo feo",
                "author": {"id": author, "username": "x"}});
            if let Some(r) = reply {
                m["type"] = json!(19);
                m["message_reference"] = json!({"message_id": r.to_string()});
            }
            event(&mut s, "MESSAGE_CREATE", m);
        }
        let rows = || super::super::build_rows(&s, 20, &[], &[], 0, 0, 1.0);
        let mut hidden = rows();
        hide_rows(&s, 20, &mut hidden, &[102]);
        assert_eq!(hidden.len(), 3, "la fila se queda");
        assert_eq!(hidden[0].author, "Persona bloqueada");
        assert!(hidden[0].spans.iter().all(|p| !p.1.contains("feo")));
        assert!(hidden[0].spans.iter().any(|p| p.1.contains(SHOW)));
        assert_eq!(hidden[1].reply_to, "Mensaje bloqueado");
        assert!(hidden[1].spans.iter().any(|p| p.1.contains("feo")));
        assert!(hidden[2].spans.iter().any(|p| p.1.contains("feo")));
        assert!(hidden[2].spans.iter().any(|p| p.1.contains(HIDE)));
    }
}
