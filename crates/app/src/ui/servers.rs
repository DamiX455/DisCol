//! «Añade un servidor» (el «+» del carril): crear uno o unirse con una
//! invitación. Y, en el menú del clic derecho y según los permisos, crear
//! canales y categorías, editar el nombre y el icono, invitar y salir.
//!
//! Memoria: el estado de los diálogos (icono elegido, vista previa) vive
//! solo mientras están abiertos; al cerrarlos se suelta todo.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use dl_core::guild_ops::{self as ops, IconChange, InvitePreview, NewChannel};
use dl_core::model::ChannelKind;
use dl_core::permissions as perm;
use dl_core::store::Store;
use dl_core::text::display_line;
use slint::{ComponentHandle, Image, Model};

use super::menu::Target;
use super::{Controller, Selection, current, guild_icon_req, initials, lock};
use crate::ServerOps;
use crate::bridge::{ImageKey, ServerOp, ServerReply, UiCommand, UiUpdate};

const PAGE_CLOSED: i32 = 0;
const PAGE_ADD: i32 = 1;
const PAGE_CREATE: i32 = 2;
const PAGE_JOIN: i32 = 3;
const PAGE_CHANNEL: i32 = 4;
const PAGE_EDIT: i32 = 5;
const PAGE_INVITE: i32 = 6;
const PAGE_LEAVE: i32 = 7;

const BAD_GUILD_NAME: &str = "El nombre debe tener entre 2 y 100 caracteres.";
const BAD_CHANNEL_NAME: &str = "Escribe un nombre.";
const BAD_INVITE: &str = "Ese enlace de invitación no es válido.";
const GONE_INVITE: &str = "La invitación no es válida o caducó.";
const NO_PICKER: &str = "No se pudo abrir el selector de archivos.";
const PREPARING: &str = "Preparando la imagen…";

/// Lo que ofrece el menú del clic derecho para un destino.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rights {
    /// Crear canales (y categorías, en el menú del servidor).
    pub create: bool,
    pub edit: bool,
    /// Canal desde el que se crea la invitación.
    pub invite: Option<u64>,
    pub leave: bool,
}

/// Permisos del usuario sobre el destino del menú. Sin roles conocidos no
/// se ofrece nada que los necesite (salir sí, si se sabe que no es dueño).
pub fn rights(s: &Store, target: Target, open: Option<u64>) -> Rights {
    let me = s.me().id;
    let (gid, category) = match target {
        Target::Guild(g) => (g, None),
        Target::Category(g, c) => (g, Some(c)),
        Target::Dms | Target::Channel(..) => return Rights::default(),
    };
    let Some(g) = s.guilds().iter().find(|g| g.id == gid) else {
        return Rights::default();
    };
    match category {
        Some(cat) => Rights {
            create: perm::has_channel(g, cat, me, perm::MANAGE_CHANNELS),
            ..Rights::default()
        },
        None => Rights {
            create: perm::has_guild(g, me, perm::MANAGE_CHANNELS),
            edit: perm::has_guild(g, me, perm::MANAGE_GUILD),
            invite: invite_channel(s, gid, open),
            leave: perm::can_leave(g, me),
        },
    }
}

/// El canal de la invitación: el abierto si es de este servidor y deja
/// invitar; si no, el primero de texto o de voz visible que lo deje.
pub fn invite_channel(s: &Store, guild: u64, open: Option<u64>) -> Option<u64> {
    let me = s.me().id;
    let g = s.guilds().iter().find(|g| g.id == guild)?;
    let ok = |id: u64, kind: ChannelKind| {
        matches!(
            kind,
            ChannelKind::Text | ChannelKind::Voice | ChannelKind::Announcement
        ) && s.channel_visible(id)
            && perm::has_channel(g, id, me, perm::CREATE_INSTANT_INVITE)
    };
    if let Some(open) = open
        && let Some(c) = g.channels.iter().find(|c| c.id == open)
        && ok(c.id, c.kind)
    {
        return Some(open);
    }
    let first = |kind: ChannelKind| {
        g.channels
            .iter()
            .find(|c| c.kind == kind && ok(c.id, c.kind))
            .map(|c| c.id)
    };
    first(ChannelKind::Text)
        .or_else(|| first(ChannelKind::Announcement))
        .or_else(|| first(ChannelKind::Voice))
}

#[derive(Default)]
struct State {
    /// Servidor del diálogo abierto (canal, editar, invitar, salir).
    guild: Option<u64>,
    /// Categoría del canal nuevo.
    parent: Option<u64>,
    /// Icono elegido (crear: `Set`; editar: `Set` o `Remove`).
    icon: Option<IconChange>,
    /// Código ya comprobado de la invitación que se ve.
    code: Option<String>,
    /// Servidor de la vista previa (su icono llega como `GuildIcon`).
    preview_guild: Option<u64>,
    /// Descarta una imagen elegida para un diálogo que ya se cerró.
    pick_seq: u64,
    /// Menú abierto: lo que ofrece.
    menu: Rights,
    /// Se entra desde la tarjeta de un mensaje: lo que enseña el diálogo si
    /// Discord pide captcha.
    card: Option<InvitePreview>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    /// Servidor que se abre en cuanto esté en la lista (creado o recién
    /// unido). Sobrevive al cierre del diálogo.
    static PENDING_OPEN: RefCell<Option<u64>> = const { RefCell::new(None) };
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    STATE.with(|s| *s.borrow_mut() = State::default());
    PENDING_OPEN.with(|p| *p.borrow_mut() = None);
    let weak = Rc::downgrade(ctrl);
    ctrl.window
        .global::<ServerOps>()
        .on_action(move |what, arg| {
            if let Some(c) = weak.upgrade() {
                action(&c, &what, &arg);
            }
        });
}

fn ops_of(c: &Controller) -> ServerOps<'_> {
    c.window.global::<ServerOps>()
}

/// Deja el diálogo vacío en `page` (suelta imágenes y textos).
fn reset(c: &Controller, page: i32) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let menu = s.menu;
        let pick_seq = s.pick_seq + 1;
        *s = State {
            menu,
            pick_seq,
            ..State::default()
        };
    });
    let g = ops_of(c);
    g.set_busy(false);
    g.set_error("".into());
    g.set_target("".into());
    g.set_name("".into());
    g.set_icon(Image::default());
    g.set_has_icon(false);
    g.set_initials("".into());
    g.set_status("".into());
    g.set_invite_input("".into());
    clear_preview(c);
    g.set_channel_kind(0);
    g.set_link("".into());
    g.set_page(page);
}

fn clear_preview(c: &Controller) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.code = None;
        s.preview_guild = None;
    });
    let g = ops_of(c);
    g.set_preview_ready(false);
    g.set_preview_name("".into());
    g.set_preview_counts("".into());
    g.set_preview_icon(Image::default());
    g.set_preview_initials("".into());
    g.set_captcha(false);
}

fn fail(c: &Controller, text: &str) {
    let g = ops_of(c);
    g.set_busy(false);
    g.set_error(text.into());
}

/// Envía la orden; con la cola llena el aviso ya salió y se desbloquea.
fn send(c: &Controller, op: ServerOp) {
    let g = ops_of(c);
    g.set_error("".into());
    g.set_busy(true);
    if !c.command(UiCommand::Server(op)) {
        g.set_busy(false);
    }
}

pub(super) fn guild_name_of(s: &Store, guild: u64) -> String {
    s.guilds()
        .iter()
        .find(|g| g.id == guild)
        .map(|g| display_line(&g.name))
        .unwrap_or_default()
}

/// «Unirse» en la tarjeta de un mensaje: entra sin abrir el diálogo.
/// `true` si la orden salió.
pub(super) fn join_from_card(c: &Controller, preview: InvitePreview) -> bool {
    reset(c, PAGE_CLOSED);
    let code = preview.code.clone();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.code = Some(code.clone());
        s.preview_guild = preview.guild_id;
        s.card = Some(preview);
    });
    send(c, ServerOp::Join(code));
    ops_of(c).get_busy()
}

fn action(c: &Controller, what: &str, arg: &str) {
    let g = ops_of(c);
    match what {
        "add" => reset(c, PAGE_ADD),
        "close" => reset(c, PAGE_CLOSED),
        "page" => {
            let page = arg.parse().unwrap_or(PAGE_ADD);
            g.set_error("".into());
            g.set_busy(false);
            if page == PAGE_CREATE && g.get_name().is_empty() {
                let me = lock(&c.store).me().display_name().to_owned();
                let name: String = tf!("Servidor de {}", me)
                    .chars()
                    .take(ops::GUILD_NAME_MAX)
                    .collect();
                g.set_initials(initials(&name).into());
                g.set_name(name.into());
            }
            g.set_page(page);
        }
        "pick-icon" => pick_icon(c),
        "remove-icon" => {
            let editing = g.get_page() == PAGE_EDIT;
            STATE.with(|s| s.borrow_mut().icon = editing.then_some(IconChange::Remove));
            g.set_icon(Image::default());
            g.set_has_icon(false);
            g.set_status("".into());
        }
        "create" => {
            let Some(name) = ops::guild_name(&g.get_name()) else {
                fail(c, t!(BAD_GUILD_NAME));
                return;
            };
            let icon = STATE.with(|s| match &s.borrow().icon {
                Some(IconChange::Set(uri)) => Some(uri.clone()),
                _ => None,
            });
            send(c, ServerOp::Create { name, icon });
        }
        "edited" => {
            g.set_error("".into());
            clear_preview(c);
        }
        "preview" => {
            let Some(code) = ops::invite_code(&g.get_invite_input()) else {
                fail(c, t!(BAD_INVITE));
                return;
            };
            clear_preview(c);
            STATE.with(|s| s.borrow_mut().code = Some(code.clone()));
            send(c, ServerOp::Preview(code));
        }
        "join" => {
            let (code, guild) = STATE.with(|s| {
                let s = s.borrow();
                (s.code.clone(), s.preview_guild)
            });
            let Some(code) = code else {
                return;
            };
            // Ya es miembro: se abre sin pedir nada a Discord.
            if let Some(guild) = guild
                && lock(&c.store).guilds().iter().any(|g| g.id == guild)
            {
                reset(c, PAGE_CLOSED);
                open_when_listed(guild);
                return;
            }
            send(c, ServerOp::Join(code));
        }
        "browser" => {
            if let Some(code) = STATE.with(|s| s.borrow().code.clone()) {
                crate::system::open_url(&ops::invite_url(&code));
            }
        }
        "channel" => {
            let kind = NewChannel::from_number(g.get_channel_kind()).unwrap_or(NewChannel::Text);
            let Some(name) = ops::channel_name(&g.get_name(), kind) else {
                fail(c, t!(BAD_CHANNEL_NAME));
                return;
            };
            let (guild, parent) = STATE.with(|s| {
                let s = s.borrow();
                (s.guild, s.parent)
            });
            if let Some(guild) = guild {
                send(
                    c,
                    ServerOp::Channel {
                        guild,
                        name,
                        kind,
                        parent,
                    },
                );
            }
        }
        "save" => {
            let Some(guild) = STATE.with(|s| s.borrow().guild) else {
                return;
            };
            let Some(name) = ops::guild_name(&g.get_name()) else {
                fail(c, t!(BAD_GUILD_NAME));
                return;
            };
            let old = guild_name_of(&lock(&c.store), guild);
            let name = (name != old).then_some(name);
            let icon = STATE
                .with(|s| s.borrow().icon.clone())
                .unwrap_or(IconChange::Keep);
            send(c, ServerOp::Edit { guild, name, icon });
        }
        "leave" => {
            if let Some(guild) = STATE.with(|s| s.borrow().guild) {
                send(c, ServerOp::Leave(guild));
            }
        }
        _ => {}
    }
}

/// Selector de imágenes; el recorte a 128 px se hace en su hilo.
fn pick_icon(c: &Controller) {
    let owner = crate::system::native_hwnd(c.window.window());
    let preview = (80.0 * c.scale()).round().max(1.0) as u32;
    let generation = c.generation;
    let seq = STATE.with(|s| s.borrow().pick_seq);
    let opened = crate::files::pick_image(owner, t!("Elegir icono del servidor"), move |path| {
        if let Some(path) = path {
            prepare_here(generation, seq, &path, preview);
        }
    });
    if !opened {
        fail(c, t!(NO_PICKER));
    }
}

/// Prepara el icono en el hilo actual (nunca el de Slint) y lo entrega.
fn prepare_here(generation: u64, seq: u64, path: &std::path::Path, preview: u32) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            ops_of(&c).set_status(t!(PREPARING).into());
        }
    });
    let result = crate::profile_image::prepare_icon(path, preview);
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            icon_ready(&c, seq, result);
        }
    });
}

fn icon_ready(
    c: &Controller,
    seq: u64,
    result: Result<crate::profile_image::Prepared, &'static str>,
) {
    // Otro diálogo (o ninguno) desde que se eligió.
    if STATE.with(|s| s.borrow().pick_seq) != seq {
        return;
    }
    let g = ops_of(c);
    g.set_status("".into());
    match result {
        Ok(p) => {
            g.set_icon(Image::from_rgba8(p.preview));
            g.set_has_icon(true);
            g.set_error("".into());
            STATE.with(|s| s.borrow_mut().icon = Some(IconChange::Set(p.data_uri)));
        }
        Err(text) => g.set_error(text.into()),
    }
}

// --------------------------------------------------------------------- menú

/// El menú del clic derecho se abrió sobre `target`: qué ofrece.
pub(super) fn menu_opened(c: &Controller, target: Target) {
    let open = c.state.borrow().open;
    let r = rights(&lock(&c.store), target, open);
    STATE.with(|s| s.borrow_mut().menu = r);
    let g = ops_of(c);
    g.set_menu_create(r.create);
    g.set_menu_edit(r.edit);
    g.set_menu_invite(r.invite.is_some());
    g.set_menu_leave(r.leave);
}

/// Acciones 20–25 del menú (ver `ContextMenu`).
pub(super) fn menu_action(c: &Controller, target: Target, action: i32) {
    let rights = STATE.with(|s| s.borrow().menu);
    let (guild, category) = match target {
        Target::Guild(g) => (g, None),
        Target::Category(g, cat) => (g, Some(cat)),
        Target::Dms | Target::Channel(..) => return,
    };
    let (guild_name, category_name) = {
        let s = lock(&c.store);
        let cat = category
            .and_then(|id| s.channel_ref(id).map(|r| display_line(r.name)))
            .unwrap_or_default();
        (guild_name_of(&s, guild), cat)
    };
    let g = ops_of(c);
    match action {
        20 | 22 if rights.create => {
            reset(c, PAGE_CHANNEL);
            let category_kind = action == 22;
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.guild = Some(guild);
                s.parent = if category_kind { None } else { category };
            });
            g.set_channel_kind(if category_kind { 4 } else { 0 });
            g.set_target(
                if category.is_some() && !category_kind {
                    category_name
                } else {
                    guild_name
                }
                .into(),
            );
        }
        23 if rights.edit => {
            reset(c, PAGE_EDIT);
            STATE.with(|s| s.borrow_mut().guild = Some(guild));
            // El icono que ya se ve en el carril (sin otra descarga).
            let id = guild.to_string();
            let icon = (0..c.servers.row_count())
                .filter_map(|i| c.servers.row_data(i))
                .find(|item| item.id == id)
                .map(|item| item.icon)
                .filter(|img| img.size().width > 0);
            g.set_has_icon(icon.is_some());
            g.set_icon(icon.unwrap_or_default());
            g.set_initials(initials(&guild_name).into());
            g.set_name(guild_name.into());
        }
        24 => {
            let Some(channel) = rights.invite else {
                return;
            };
            reset(c, PAGE_INVITE);
            STATE.with(|s| s.borrow_mut().guild = Some(guild));
            g.set_target(guild_name.into());
            send(c, ServerOp::Invite(channel));
        }
        25 if rights.leave => {
            reset(c, PAGE_LEAVE);
            STATE.with(|s| s.borrow_mut().guild = Some(guild));
            g.set_target(guild_name.into());
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- respuestas

/// Abre `guild` en cuanto esté en la lista (ya, si lo está).
pub(super) fn open_when_listed(guild: u64) {
    PENDING_OPEN.with(|p| *p.borrow_mut() = Some(guild));
    // Después del evento en curso: la lista de servidores ya se rehízo.
    slint::Timer::single_shot(Duration::ZERO, try_open_pending);
}

fn try_open_pending() {
    let Some(c) = current() else {
        return;
    };
    let Some(guild) = PENDING_OPEN.with(|p| *p.borrow()) else {
        return;
    };
    if lock(&c.store).guilds().iter().any(|g| g.id == guild) {
        PENDING_OPEN.with(|p| *p.borrow_mut() = None);
        c.select(Selection::Guild(guild));
    }
}

/// Atiende `UiUpdate::Server` y mira (sin consumir) los servidores nuevos
/// y el icono de la vista previa.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    match u {
        UiUpdate::Server(reply) => {
            reply_arrived(c, reply);
            true
        }
        UiUpdate::Guilds => {
            if PENDING_OPEN.with(|p| p.borrow().is_some()) {
                slint::Timer::single_shot(Duration::ZERO, try_open_pending);
            }
            false
        }
        UiUpdate::Image {
            key: ImageKey::GuildIcon(id, _),
            pixels,
        } => {
            if STATE.with(|s| s.borrow().preview_guild) == Some(*id)
                && ops_of(c).get_preview_ready()
            {
                ops_of(c).set_preview_icon(pixels.image());
            }
            false
        }
        _ => false,
    }
}

fn reply_arrived(c: &Controller, reply: &ServerReply) {
    let g = ops_of(c);
    match reply {
        ServerReply::Created(guild) => {
            reset(c, PAGE_CLOSED);
            open_when_listed(*guild);
        }
        ServerReply::Preview(Some(p)) => preview_arrived(c, p),
        ServerReply::Preview(None) => fail(c, t!(GONE_INVITE)),
        ServerReply::Joined(guild) => {
            let guild = guild.or(STATE.with(|s| s.borrow().preview_guild));
            reset(c, PAGE_CLOSED);
            if let Some(guild) = guild {
                open_when_listed(guild);
            }
        }
        ServerReply::Captcha(code) => {
            g.set_busy(false);
            if STATE.with(|s| s.borrow().code.as_deref() == Some(code.as_str())) {
                if let Some(p) = STATE.with(|s| s.borrow_mut().card.take()) {
                    g.set_invite_input(ops::invite_url(code).into());
                    g.set_page(PAGE_JOIN);
                    preview_arrived(c, &p);
                }
                g.set_captcha(true);
            }
        }
        ServerReply::ChannelCreated { guild, channel } => {
            reset(c, PAGE_CLOSED);
            let text = channel.filter(|&ch| {
                lock(&c.store)
                    .channel_ref(ch)
                    .is_some_and(|r| r.kind == ChannelKind::Text)
            });
            match text {
                Some(ch) => super::show_channel(ch),
                None => open_when_listed(*guild),
            }
        }
        ServerReply::Edited(_) => reset(c, PAGE_CLOSED),
        ServerReply::InviteLink(link) => {
            g.set_busy(false);
            g.set_link(link.as_str().into());
        }
        ServerReply::Left(guild) => {
            reset(c, PAGE_CLOSED);
            if c.state.borrow().selection == Some(Selection::Guild(*guild)) {
                c.select(Selection::Dms);
            }
        }
        // De `guild_settings` y de `invites`, que las atienden antes.
        ServerReply::Admin { .. } | ServerReply::Card { .. } => {}
        ServerReply::Failed(text) => {
            if g.get_page() != PAGE_CLOSED {
                fail(c, text);
            }
            c.show_error(text);
        }
    }
}

fn preview_arrived(c: &Controller, p: &InvitePreview) {
    ops_of(c).set_busy(false);
    // Una respuesta vieja (se editó el enlace mientras tanto). Discord
    // puede devolver el código personalizado con otras mayúsculas.
    if !STATE.with(|s| {
        s.borrow()
            .code
            .as_deref()
            .is_some_and(|code| code.eq_ignore_ascii_case(&p.code))
    }) {
        return;
    }
    STATE.with(|s| s.borrow_mut().preview_guild = p.guild_id);
    let g = ops_of(c);
    g.set_preview_name(p.name.as_str().into());
    g.set_preview_initials(initials(&p.name).into());
    let joined = p
        .guild_id
        .is_some_and(|id| lock(&c.store).guilds().iter().any(|g| g.id == id));
    let counts = ops::member_counts(p.members, p.online);
    g.set_preview_counts(
        if joined {
            if counts.is_empty() {
                t!("Ya estás en este servidor").to_owned()
            } else {
                tf!("Ya estás en este servidor · {}", counts)
            }
        } else {
            counts
        }
        .into(),
    );
    g.set_preview_ready(true);
    let (Some(id), Some(hash)) = (p.guild_id, p.icon.as_deref()) else {
        return;
    };
    let Some(req) = guild_icon_req(id, hash, c.scale()) else {
        return;
    };
    let cached = c.images.borrow_mut().get(&req.key).cloned();
    match cached {
        Some(px) => g.set_preview_icon(px.image()),
        None => c.request(vec![req]),
    }
}

/// Acciones de la app falsa (capturas sin clics).
#[allow(dead_code)] // solo la app falsa
#[derive(Debug, Clone)]
pub enum ServersScript {
    /// «Añade un servidor» en esta página (1 elegir, 2 crear, 3 unirse).
    Open(i32),
    /// Pega este enlace y busca la invitación.
    Invite(&'static str),
    /// Unirse con la invitación de la vista previa.
    Join,
    /// Crear el servidor con el nombre propuesto.
    Create,
    /// Acción del menú (20–25) sobre el servidor.
    Menu(u64, i32),
    /// Acción del menú sobre una categoría (servidor, categoría).
    CategoryMenu(u64, u64, i32),
    /// Escribe este nombre y envía la página abierta.
    Submit(&'static str),
    /// Cierra el diálogo (medir que suelta su memoria).
    Close,
}

#[allow(dead_code)] // solo la app falsa
pub fn servers_script(action_: ServersScript) {
    let Some(c) = current() else {
        return;
    };
    let g = ops_of(&c);
    match action_ {
        ServersScript::Open(page) => {
            action(&c, "add", "");
            if page != PAGE_ADD {
                action(&c, "page", &page.to_string());
            }
        }
        ServersScript::Invite(link) => {
            action(&c, "add", "");
            action(&c, "page", &PAGE_JOIN.to_string());
            g.set_invite_input(link.into());
            action(&c, "preview", "");
        }
        ServersScript::Join => action(&c, "join", ""),
        ServersScript::Create => action(&c, "create", ""),
        ServersScript::Close => action(&c, "close", ""),
        ServersScript::Menu(guild, a) | ServersScript::CategoryMenu(guild, _, a) => {
            let target = match action_ {
                ServersScript::CategoryMenu(_, cat, _) => Target::Category(guild, cat),
                _ => Target::Guild(guild),
            };
            menu_opened(&c, target);
            menu_action(&c, target, a);
        }
        ServersScript::Submit(name) => {
            g.set_name(name.into());
            let what = match g.get_page() {
                PAGE_CREATE => "create",
                PAGE_CHANNEL => "channel",
                PAGE_EDIT => "save",
                PAGE_LEAVE => "leave",
                _ => return,
            };
            action(&c, what, "");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json, value::to_raw_value};

    const ME: u64 = 1;

    fn store(owner: u64, roles: Value, my_roles: Value) -> Store {
        let ready = json!({
            "user": {"id": ME.to_string(), "username": "ana"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{
                "id": "2", "name": "Casa", "properties": {"owner_id": owner.to_string()},
                "roles": roles,
                "channels": [
                    {"id": "30", "type": 4, "name": "Texto", "position": 0},
                    {"id": "31", "type": 0, "name": "general", "position": 0, "parent_id": "30",
                     "permission_overwrites": [{"id": "2", "type": 0, "allow": "0", "deny": "1"}]},
                    {"id": "32", "type": 0, "name": "charla", "position": 1, "parent_id": "30"},
                    {"id": "33", "type": 2, "name": "Sala", "position": 2}
                ]
            }],
            "merged_members": [[{"user_id": ME.to_string(), "roles": my_roles}]]
        });
        let mut s = Store::new();
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        s
    }

    #[test]
    fn member_without_rights_can_only_leave_and_invite() {
        // @everyone: ver canales e invitar; #general quita invitar.
        let s = store(9, json!([{"id": "2", "permissions": "1025"}]), json!([]));
        let r = rights(&s, Target::Guild(2), None);
        assert_eq!(
            r,
            Rights {
                create: false,
                edit: false,
                invite: Some(32),
                leave: true,
            }
        );
        // El canal abierto manda si deja invitar.
        assert_eq!(invite_channel(&s, 2, Some(33)), Some(33));
        assert_eq!(invite_channel(&s, 2, Some(31)), Some(32));
        assert_eq!(rights(&s, Target::Category(2, 30), None), Rights::default());
        assert_eq!(rights(&s, Target::Dms, None), Rights::default());
        assert_eq!(rights(&s, Target::Guild(404), None), Rights::default());
    }

    #[test]
    fn moderator_and_owner_get_the_management_options() {
        let roles = json!([
            {"id": "2", "permissions": "1024"},
            {"id": "5", "permissions": "48"}
        ]);
        let s = store(9, roles.clone(), json!(["5"]));
        let r = rights(&s, Target::Guild(2), None);
        assert!(r.create && r.edit && r.leave);
        // Sin invitar en @everyone ni en el rol: no se ofrece.
        assert_eq!(r.invite, None);
        assert!(rights(&s, Target::Category(2, 30), None).create);

        let s = store(ME, roles, json!([]));
        let r = rights(&s, Target::Guild(2), Some(31));
        assert!(r.create && r.edit);
        assert_eq!(r.invite, Some(31));
        // El dueño no puede salir de su servidor.
        assert!(!r.leave);
    }

    #[test]
    fn unknown_roles_offer_nothing_but_leaving() {
        let mut s = store(9, json!([{"id": "2", "permissions": "1041"}]), json!([]));
        // Un GUILD_CREATE sin miembros conserva los roles; uno con roles
        // rotos los invalida y ya no se ofrece nada que los necesite.
        let bad = json!({"id": "2", "name": "Casa", "properties": {"owner_id": "9"},
                         "roles": "roto", "channels": []});
        s.apply_dispatch("GUILD_CREATE", &to_raw_value(&bad).unwrap())
            .unwrap();
        let r = rights(&s, Target::Guild(2), None);
        assert!(!r.create && !r.edit && r.invite.is_none());
        assert!(r.leave);
    }
}
