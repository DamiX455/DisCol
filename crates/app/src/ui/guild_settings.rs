//! Ajustes de un servidor (resumen, moderación, AutoMod, registro de
//! auditoría, invitaciones y baneos) y «mi perfil en este servidor». Se
//! abren desde el menú del servidor, cada parte según los permisos.
//!
//! Memoria: solo existe lo de la página abierta. Al cambiar de sección se
//! sueltan sus datos; los baneos y la auditoría van en páginas de 50 que se
//! sustituyen, no se acumulan; al cerrar no queda nada.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use dl_core::audit_log::{self, Query};
use dl_core::automod::{self, Draft, Rule};
use dl_core::guild_ops::IconChange;
use dl_core::guild_profile::{self, GuildProfile, GuildProfileSave};
use dl_core::guild_settings::{self as gs, Ban, GuildInfo, Invite};
use dl_core::model::{Channel, ChannelKind};
use dl_core::permissions as perm;
use dl_core::profile::ImageChange;
use dl_core::store::Store;
use dl_core::text::display_line;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use super::menu::Target;
use super::{Controller, current, format_time, initials, lock, now_ms, profile};
use crate::bridge::{AdminOp, AdminReply, ServerOp, ServerReply, UiCommand, UiUpdate};
use crate::profile_image::{self, Kind, Prepared};
use crate::{AdminRow, AuditRow, GuildAdmin, PickRow, ProfileView};

const PAGE_CLOSED: i32 = 0;
const PAGE_SETTINGS: i32 = 1;
const PAGE_PROFILE: i32 = 2;

const OVERVIEW: i32 = 0;
const MODERATION: i32 = 1;
const AUTOMOD: i32 = 2;
const AUDIT: i32 = 3;
const INVITES: i32 = 4;
const BANS: i32 = 5;
const WELCOME: i32 = 6;
const STATS: i32 = 7;
const EMOJIS: i32 = 8;
const SECURITY: i32 = 9;
const CREATE_EXPRESSIONS: u64 = 1 << 43;
const MANAGE_EXPRESSIONS: u64 = 1 << 30;

/// Acciones del menú del clic derecho (40–49).
const MENU_SETTINGS: i32 = 40;
const MENU_PROFILE: i32 = 41;

const QUEUE_BUSY: &str = "Demasiadas acciones seguidas, espera un momento.";
const NO_PICKER: &str = "No se pudo abrir el selector de archivos.";
const PREPARING: &str = "Preparando la imagen…";
const SAVED: &str = "Cambios guardados.";
const NO_CHANGES: &str = "No hay cambios que guardar.";
const SEARCHING: &str = "Buscando a esa persona…";
const NOBODY: &str = "No encontré a nadie con ese nombre en el servidor. Prueba con su ID o pulsa su nombre en la lista.";
/// Lo que se espera a que Discord encuentre a alguien por su nombre.
const SEARCH_WAIT: Duration = Duration::from_secs(4);
/// Los `seq` de nuestras búsquedas de miembros: lejos de los del selector
/// de personas.
const SEARCH_BASE: u64 = 1 << 62;

/// Qué partes deja ver el servidor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Access {
    pub manage: bool,
    pub audit: bool,
    pub ban: bool,
    pub nick: bool,
    pub expressions: bool,
    pub create_expressions: bool,
}

impl Access {
    pub fn settings(self) -> bool {
        self.manage || self.audit || self.ban || self.expressions || self.create_expressions
    }

    fn allows(self, section: i32) -> bool {
        match section {
            OVERVIEW | MODERATION | AUTOMOD | INVITES | SECURITY => self.manage,
            AUDIT => self.audit,
            BANS => self.ban,
            WELCOME | STATS => true,
            EMOJIS => self.expressions || self.create_expressions,
            _ => false,
        }
    }

    fn first(self) -> Option<i32> {
        [OVERVIEW, AUDIT, BANS, EMOJIS]
            .into_iter()
            .find(|&s| self.allows(s))
    }
}

/// Permisos sobre `guild`; con los roles sin conocer, ninguno.
pub fn access(s: &Store, guild: u64) -> Access {
    let me = s.me().id;
    let Some(g) = s.guilds().iter().find(|g| g.id == guild) else {
        return Access::default();
    };
    let has = |bit| perm::has_guild(g, me, bit);
    Access {
        manage: has(perm::MANAGE_GUILD),
        expressions: has(MANAGE_EXPRESSIONS),
        create_expressions: has(CREATE_EXPRESSIONS),
        audit: has(perm::VIEW_AUDIT_LOG),
        ban: has(perm::BAN_MEMBERS),
        nick: has(perm::CHANGE_NICKNAME) || has(perm::MANAGE_NICKNAMES),
    }
}

/// A dónde se iba al preguntar por los cambios sin guardar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Close,
    Section(i32),
    Rules,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Confirm {
    Raid(AdminOp),
    Unban(u64),
    Revoke(String),
    DeleteRule(u64),
    DeleteEmoji(u64),
    Leave(Next),
}

/// Qué se espera de la respuesta en camino.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Waiting {
    #[default]
    Nothing,
    Load,
    Save,
    /// Quitar esta fila.
    Remove(String),
    Toggle,
}

/// Datos de la página abierta. `Default` los suelta todos.
#[derive(Default)]
struct Page {
    findings: Vec<(u64, String, u64, String, String)>,
    info: Option<GuildInfo>,
    icon: Option<IconChange>,
    /// Ids tras cada opción de los desplegables (`None`: ninguno).
    channels: Vec<Option<u64>>,
    voice: Vec<Option<u64>>,
    afk_times: Vec<u32>,
    /// Inicio de cada página vista; la última es la que se ve.
    cursors: Vec<Option<u64>>,
    /// Los de antes de pasar de página, por si la nueva no llega.
    back: Option<Vec<Option<u64>>>,
    /// Último id de la página: el inicio de la siguiente.
    last: Option<u64>,
    rules: Vec<Rule>,
    kinds: Vec<u32>,
    /// Regla abierta (`None`: nueva) y su formulario.
    draft: Option<(Option<u64>, Draft)>,
    timeouts: Vec<u32>,
    query: Query,
    actions: Vec<Option<u32>>,
    /// Quién hizo cada entrada que se ve.
    authors: Vec<(String, Option<u64>, String)>,
    profile: Option<GuildProfile>,
    avatar: ImageChange,
    banner: ImageChange,
    avatar_preview: Option<Image>,
    banner_preview: Option<Image>,
}

#[derive(Default)]
struct State {
    guild: u64,
    access: Access,
    /// De la última petición; las respuestas con otro se tiran.
    seq: u64,
    waiting: Waiting,
    confirm: Option<Confirm>,
    /// Sube al cambiar de página: descarta imágenes elegidas antes.
    pick_seq: u64,
    /// Búsqueda de un miembro por su nombre en curso.
    search: u64,
    searching: Option<String>,
    page: Page,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn ui(c: &Controller) -> GuildAdmin<'_> {
    c.window.global::<GuildAdmin>()
}

fn list<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

fn strings<S: AsRef<str>>(items: impl IntoIterator<Item = S>) -> ModelRc<SharedString> {
    list(items.into_iter().map(|s| s.as_ref().into()).collect())
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    with(|s| *s = State::default());
    let weak = Rc::downgrade(ctrl);
    ui(ctrl).on_action(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            action(&c, &what, &arg);
        }
    });
}

// --------------------------------------------------------------------- menú

/// El menú del clic derecho se abrió sobre `target`: qué ofrece.
pub(super) fn menu_opened(c: &Controller, target: Target) {
    let g = ui(c);
    let access = match target {
        Target::Guild(id) => Some(access(&lock(&c.store), id)),
        _ => None,
    };
    g.set_menu_settings(access.is_some_and(Access::settings));
    g.set_menu_profile(access.is_some());
}

/// Acciones 40–49 del menú.
pub(super) fn menu_action(c: &Controller, target: Target, action: i32) {
    let Target::Guild(guild) = target else {
        return;
    };
    match action {
        MENU_SETTINGS => open_settings(c, guild),
        MENU_PROFILE => open_profile(c, guild),
        42 if begin(c, guild).is_some() => {
            show_section(c, WELCOME);
            ui(c).set_page(PAGE_SETTINGS);
        }
        _ => {}
    }
}

// -------------------------------------------------------------- abrir/cerrar

/// Suelta los datos de la página y vacía sus modelos.
fn clear(c: &Controller) {
    with(|s| {
        s.page = Page::default();
        s.waiting = Waiting::Nothing;
        s.confirm = None;
        s.searching = None;
        s.seq += 1;
        s.pick_seq += 1;
    });
    let g = ui(c);
    g.set_community_hint("".into());
    g.set_raid_pending(false);
    g.set_raid_panel(false);
    g.set_role_detail("".into());
    g.set_emoji_name("".into());
    g.set_emoji_id("".into());
    g.set_loading(false);
    g.set_busy(false);
    g.set_dirty(false);
    g.set_error("".into());
    g.set_status("".into());
    g.set_confirm_title("".into());
    g.set_editing(false);
    g.set_rows(ModelRc::default());
    g.set_audit(ModelRc::default());
    g.set_has_prev(false);
    g.set_has_next(false);
    g.set_page_label("".into());
    g.set_channels(ModelRc::default());
    g.set_voice_channels(ModelRc::default());
    g.set_filters(ModelRc::default());
    g.set_new_kinds(ModelRc::default());
    g.set_audit_actions(ModelRc::default());
    g.set_audit_action(0);
    g.set_audit_user("".into());
    g.set_icon(Image::default());
    g.set_has_icon(false);
    g.set_avatar(Image::default());
    g.set_banner(Image::default());
    g.set_bio("".into());
    clear_rule(&g);
}

fn clear_rule(g: &GuildAdmin<'_>) {
    g.set_editing(false);
    g.set_words("".into());
    g.set_regex("".into());
    g.set_allow("".into());
    g.set_alert_channels(ModelRc::default());
    g.set_timeouts(ModelRc::default());
    g.set_exempt_roles(ModelRc::default());
    g.set_exempt_channels(ModelRc::default());
}

/// Prepara el panel para `guild`; `None` si ya no está en la lista.
fn begin(c: &Controller, guild: u64) -> Option<Access> {
    clear(c);
    let (name, access) = {
        let s = lock(&c.store);
        let g = s.guilds().iter().find(|g| g.id == guild)?;
        (display_line(&g.name), access(&s, guild))
    };
    with(|s| {
        s.guild = guild;
        s.access = access;
    });
    let g = ui(c);
    g.set_initials(initials(&name).into());
    g.set_server(name.into());
    g.set_can_manage(access.manage);
    g.set_can_expressions(access.expressions);
    g.set_can_create_expressions(access.create_expressions);
    g.set_can_audit(access.audit);
    g.set_can_ban(access.ban);
    Some(access)
}

fn open_settings(c: &Controller, guild: u64) {
    if let Some(first) = begin(c, guild).and_then(Access::first) {
        show_section(c, first);
        ui(c).set_page(PAGE_SETTINGS);
    }
}

fn open_profile(c: &Controller, guild: u64) {
    let Some(access) = begin(c, guild) else {
        return;
    };
    let g = ui(c);
    g.set_can_nick(access.nick);
    load(c, AdminOp::Profile);
    g.set_page(PAGE_PROFILE);
}

fn close(c: &Controller) {
    ui(c).set_page(PAGE_CLOSED);
    clear(c);
}

fn show_section(c: &Controller, section: i32) {
    if !with(|s| s.access.allows(section)) {
        return;
    }
    clear(c);
    let g = ui(c);
    g.set_section(section);
    match section {
        OVERVIEW | MODERATION => load(c, AdminOp::Info),
        SECURITY => load(c, AdminOp::Security),
        AUTOMOD => load(c, AdminOp::Rules),
        WELCOME => load(c, AdminOp::Welcome),
        STATS => {
            g.set_rows(list(activity(&lock(&c.store), with(|s| s.guild))));
            g.set_community_hint(t!("Recuentos de Discord no disponibles. La actividad refleja solo los mensajes en memoria.").into());
            load(c, AdminOp::Counts);
        }
        EMOJIS => {
            let rows = lock(&c.store)
                .guild_emojis(with(|s| s.guild))
                .iter()
                .map(|e| AdminRow {
                    id: e.id.to_string().into(),
                    title: e.name.as_str().into(),
                    detail: if e.animated {
                        t!("Animado")
                    } else {
                        t!("Estático")
                    }
                    .into(),
                    ..Default::default()
                })
                .collect();
            g.set_rows(list(rows));
        }
        AUDIT => {
            let mut codes = vec![None];
            let mut labels = vec![t!("Todas las acciones")];
            for (code, label) in audit_log::actions() {
                codes.push(Some(code));
                labels.push(label);
            }
            g.set_audit_actions(strings(labels));
            with(|s| {
                s.page.actions = codes;
                s.page.cursors = vec![None];
            });
            load(c, AdminOp::Audit(Query::default()));
        }
        INVITES => load(c, AdminOp::Invites),
        _ => {
            with(|s| s.page.cursors = vec![None]);
            load(c, AdminOp::Bans(None));
        }
    }
}

// ---------------------------------------------------------------- peticiones

fn send(c: &Controller, op: AdminOp, waiting: Waiting) {
    let (seq, guild) = with(|s| {
        s.seq += 1;
        s.waiting = waiting.clone();
        (s.seq, s.guild)
    });
    let g = ui(c);
    g.set_error("".into());
    g.set_status("".into());
    let loading = waiting == Waiting::Load;
    g.set_loading(loading);
    g.set_busy(!loading);
    let op = Box::new(op);
    if !c.command(UiCommand::Server(ServerOp::Admin { seq, guild, op })) {
        with(|s| s.waiting = Waiting::Nothing);
        fail(c, t!(QUEUE_BUSY));
    }
}

fn load(c: &Controller, op: AdminOp) {
    send(c, op, Waiting::Load);
}

fn fail(c: &Controller, text: &str) {
    let g = ui(c);
    g.set_loading(false);
    g.set_busy(false);
    g.set_status("".into());
    g.set_error(text.into());
}

fn load_bans(c: &Controller) {
    let after = with(|s| s.page.cursors.last().copied().flatten());
    load(c, AdminOp::Bans(after));
}

fn load_audit(c: &Controller) {
    let query = with(|s| Query {
        before: s.page.cursors.last().copied().flatten(),
        ..s.page.query
    });
    load(c, AdminOp::Audit(query));
}

fn load_page(c: &Controller) {
    if ui(c).get_section() == AUDIT {
        load_audit(c);
    } else {
        load_bans(c);
    }
}

// ----------------------------------------------------------------- acciones

fn ask(c: &Controller, what: Confirm, title: &str, text: &str, button: &str) {
    with(|s| s.confirm = Some(what));
    let g = ui(c);
    g.set_confirm_text(text.into());
    g.set_confirm_button(button.into());
    g.set_confirm_title(title.into());
}

/// Va a `next`, preguntando antes si hay cambios sin guardar.
fn leave(c: &Controller, next: Next) {
    if ui(c).get_dirty() {
        ask(
            c,
            Confirm::Leave(next),
            t!("¿Descartar los cambios?"),
            t!("Tienes cambios sin guardar; si sigues, se pierden."),
            t!("Descartar"),
        );
    } else {
        go(c, next);
    }
}

fn go(c: &Controller, next: Next) {
    match next {
        Next::Close => close(c),
        Next::Section(i) => show_section(c, i),
        Next::Rules => {
            with(|s| s.page.draft = None);
            let g = ui(c);
            g.set_dirty(false);
            g.set_error("".into());
            g.set_status("".into());
            clear_rule(&g);
        }
    }
}

/// El título de la fila `id` de la lista.
fn row_title(c: &Controller, id: &str) -> String {
    ui(c)
        .get_rows()
        .iter()
        .find(|r| r.id == id)
        .map(|r| r.title.to_string())
        .unwrap_or_default()
}

fn recommendations(store: &Store, guild: u64, w: &gs::Welcome) -> Vec<AdminRow> {
    let Some(server) = store.guilds().iter().find(|g| g.id == guild) else {
        return Vec::new();
    };
    w.channels
        .iter()
        .filter_map(|(id, desc, emoji)| {
            let ch = server.channels.iter().find(|ch| {
                ch.id == *id
                    && store.channel_visible(*id)
                    && perm::can_view(server, ch, store.me().id)
            })?;
            Some(AdminRow {
                id: id.to_string().into(),
                title: format!("{emoji} #{}", display_line(&ch.name)).trim().into(),
                detail: desc.as_str().into(),
                ..Default::default()
            })
        })
        .collect()
}

fn activity(store: &Store, guild: u64) -> Vec<AdminRow> {
    let Some(server) = store.guilds().iter().find(|g| g.id == guild) else {
        return Vec::new();
    };
    let mut top = Vec::with_capacity(11);
    for ch in &server.channels {
        let n = store.messages(ch.id).len();
        if n > 0 && store.channel_visible(ch.id) && perm::can_view(server, ch, store.me().id) {
            top.push((std::cmp::Reverse(n), ch.id, &ch.name));
            top.sort_unstable_by_key(|(count, id, _)| (*count, *id));
            top.truncate(10);
        }
    }
    top.into_iter()
        .map(|(n, id, name)| AdminRow {
            id: id.to_string().into(),
            title: format!("#{}", display_line(name)).into(),
            detail: tf!("Mensajes en memoria · {}", n.0).into(),
            ..Default::default()
        })
        .collect()
}

fn action(c: &Controller, what: &str, arg: &str) {
    let g = ui(c);
    // Con un guardado en camino solo se puede cerrar.
    if g.get_busy() && what != "close" {
        return;
    }
    match what {
        "close" if g.get_busy() => close(c),
        "close" => leave(c, Next::Close),
        "section" => {
            if let Ok(i) = arg.parse() {
                leave(c, Next::Section(i));
            }
        }
        "security-role" if g.get_section() == SECURITY => {
            let Some(index) = arg.parse::<usize>().ok() else {
                return;
            };
            with(|s| {
                if let Some((id, name, bits, _, reason)) = s.page.findings.get(index) {
                    let names = dl_core::guild_roles::GROUPS
                        .iter()
                        .flat_map(|(_, group)| group.iter())
                        .filter(|p| bits & (1u64 << p.bit) != 0)
                        .map(|p| t!(p.name))
                        .collect::<Vec<_>>()
                        .join(", ");
                    g.set_role_detail(
                        tf!(
                            "{} · ID {}\n{}\nPermisos revisados: {}",
                            name,
                            id,
                            reason,
                            if names.is_empty() {
                                t!("Ninguno")
                            } else {
                                names.as_str()
                            }
                        )
                        .into(),
                    );
                }
            });
        }
        "raid-pick" if g.get_section() == SECURITY => {
            let rows = g.get_exempt_channels();
            if let Some((i, mut row)) = rows.iter().enumerate().find(|(_, r)| r.id == arg) {
                row.on = !row.on;
                rows.set_row_data(i, row);
            }
        }
        "raid" if g.get_section() == SECURITY && !g.get_loading() => {
            if g.get_raid_pending() {
                ask(
                    c,
                    Confirm::Raid(AdminOp::RestoreRaid),
                    t!("¿Restaurar el servidor?"),
                    t!(
                        "Se quitará la pausa aplicada por DisCol y se recuperará la espera anterior de cada canal. Se respetarán los cambios posteriores."
                    ),
                    t!("Restaurar"),
                );
            } else {
                let ids: Vec<u64> = g
                    .get_exempt_channels()
                    .iter()
                    .filter(|r| r.on)
                    .filter_map(|r| r.id.parse().ok())
                    .collect();
                if ids.is_empty() {
                    return fail(c, t!("Elige al menos un canal de texto."));
                }
                let text = tf!(
                    "Se pausarán las invitaciones durante una hora si no estaban pausadas. En {} canales se aplicará una espera mínima de 30 segundos hasta que pulses Restaurar.",
                    ids.len()
                );
                ask(
                    c,
                    Confirm::Raid(AdminOp::ActivateRaid(ids)),
                    t!("¿Activar el modo antirraid?"),
                    &text,
                    t!("Activar"),
                );
            }
        }
        "community-channel" if matches!(g.get_section(), WELCOME | STATS) => {
            let Ok(id) = arg.parse::<u64>() else { return };
            if g.get_rows().iter().any(|r| r.id == arg) && {
                let store = lock(&c.store);
                store.channel_visible(id) && store.channel_owner(id) == Some(with(|s| s.guild))
            } {
                close(c);
                super::show_channel(id);
            }
        }
        "pick-emoji" if g.get_section() == EMOJIS && g.get_can_create_expressions() => {
            pick(c, Picture::Emoji)
        }
        "create-emoji" if g.get_section() == EMOJIS => {
            let guild = with(|s| s.guild);
            if !access(&lock(&c.store), guild).create_expressions {
                return fail(c, t!("Ya no puedes crear emojis en este servidor."));
            }
            let req = with(|s| match &s.page.icon {
                Some(IconChange::Set(uri)) => gs::create_emoji(guild, &g.get_emoji_name(), uri),
                _ => None,
            });
            if let Some(req) = req {
                send(c, AdminOp::CreateEmoji(req), Waiting::Save);
            } else {
                fail(
                    c,
                    t!(
                        "Elige una imagen y usa de 2 a 32 letras sin tildes, números o guiones bajos."
                    ),
                );
            }
        }
        "choose-emoji" if g.get_section() == EMOJIS => {
            with(|s| {
                s.page.icon = None;
                s.pick_seq += 1;
            });
            g.set_has_icon(false);
            g.set_icon(Image::default());
            g.set_emoji_id(arg.into());
            g.set_emoji_name(row_title(c, arg).into());
            g.set_error("".into());
            g.set_status("".into());
        }
        "rename-emoji" | "delete-emoji" if g.get_section() == EMOJIS => {
            let guild = with(|s| s.guild);
            let Ok(id) = g.get_emoji_id().parse::<u64>() else {
                return;
            };
            let allowed = {
                let store = lock(&c.store);
                access(&store, guild).expressions
                    && store.guild_emojis(guild).iter().any(|e| e.id == id)
            };
            if !allowed {
                return fail(c, t!("Ya no puedes editar ese emoji."));
            }
            if what == "delete-emoji" {
                let title = tf!("¿Eliminar el emoji «{}»?", row_title(c, &g.get_emoji_id()));
                ask(
                    c,
                    Confirm::DeleteEmoji(id),
                    &title,
                    t!("Se eliminará del servidor de forma permanente."),
                    t!("Eliminar emoji"),
                );
            } else if let Some(req) = gs::rename_emoji(guild, id, &g.get_emoji_name()) {
                send(c, AdminOp::RenameEmoji(req), Waiting::Save);
            } else {
                fail(
                    c,
                    t!("Usa de 2 a 32 letras sin tildes, números o guiones bajos."),
                );
            }
        }
        "rule-back" => leave(c, Next::Rules),
        "confirm-no" => {
            with(|s| s.confirm = None);
            g.set_confirm_title("".into());
        }
        "confirm-yes" => {
            g.set_confirm_title("".into());
            match with(|s| s.confirm.take()) {
                Some(Confirm::Raid(op)) if g.get_section() == SECURITY => {
                    send(c, op, Waiting::Save)
                }
                Some(Confirm::Raid(_)) => {}
                Some(Confirm::Unban(u)) => {
                    send(c, AdminOp::Unban(u), Waiting::Remove(u.to_string()));
                }
                Some(Confirm::Revoke(code)) => {
                    send(c, AdminOp::Revoke(code.clone()), Waiting::Remove(code));
                }
                Some(Confirm::DeleteEmoji(id)) => {
                    send(c, AdminOp::DeleteEmoji(id), Waiting::Remove(id.to_string()));
                }
                Some(Confirm::DeleteRule(id)) => {
                    send(c, AdminOp::DeleteRule(id), Waiting::Remove(id.to_string()));
                }
                Some(Confirm::Leave(next)) => go(c, next),
                None => {}
            }
        }
        "unban" => {
            if let Ok(user) = arg.parse() {
                let title = tf!("¿Desbanear a {}?", row_title(c, arg));
                let text = t!("Podrá volver a entrar en el servidor con una invitación.");
                ask(c, Confirm::Unban(user), &title, text, t!("Desbanear"));
            }
        }
        "revoke" => {
            let title = tf!("¿Revocar la invitación {}?", arg);
            let text = t!("El enlace dejará de funcionar para siempre.");
            ask(c, Confirm::Revoke(arg.into()), &title, text, t!("Revocar"));
        }
        "delete-rule" => {
            if let Ok(id) = arg.parse() {
                let title = tf!("¿Borrar la regla «{}»?", row_title(c, arg));
                let text = t!("AutoMod dejará de aplicarla y no se puede recuperar.");
                ask(c, Confirm::DeleteRule(id), &title, text, t!("Borrar regla"));
            }
        }
        "toggle-rule" => {
            let rule = with(|s| {
                let id = arg.parse().ok()?;
                let r = s.page.rules.iter().find(|r| r.id == id)?;
                Some((id, !r.enabled()))
            });
            if let Some((id, on)) = rule {
                send(c, AdminOp::ToggleRule(id, on), Waiting::Toggle);
            }
        }
        "new-rule" => {
            let kind = with(|s| {
                let i: usize = arg.parse().ok()?;
                s.page.kinds.get(i).copied()
            });
            if let Some(kind) = kind {
                open_rule(c, None, Draft::new(kind));
            }
        }
        "edit-rule" => {
            let rule = with(|s| {
                let id = arg.parse().ok()?;
                let r = s.page.rules.iter().find(|r| r.id == id)?;
                Some((id, r.draft()))
            });
            if let Some((id, draft)) = rule {
                open_rule(c, Some(id), draft);
            }
        }
        "exempt-role" => toggle_exempt(&g, arg, true),
        "exempt-channel" => toggle_exempt(&g, arg, false),
        "next" => {
            with(|s| {
                let last = s.page.last;
                s.page.back = Some(s.page.cursors.clone());
                s.page.cursors.push(last);
            });
            load_page(c);
        }
        "prev" => {
            with(|s| {
                s.page.back = Some(s.page.cursors.clone());
                if s.page.cursors.len() > 1 {
                    s.page.cursors.pop();
                }
            });
            load_page(c);
        }
        "audit-action" => {
            with(|s| {
                let i: usize = arg.parse().unwrap_or(0);
                s.page.query.action = s.page.actions.get(i).copied().flatten();
                s.page.cursors = vec![None];
            });
            load_audit(c);
        }
        "audit-user" => filter_by_text(c, arg),
        "audit-by" => {
            let who = with(|s| {
                let a = s.page.authors.iter().find(|a| a.0 == arg)?;
                Some((a.1?, a.2.clone()))
            });
            if let Some((id, name)) = who {
                filter_by(c, Some(id), &name);
            }
        }
        "audit-open" => open_entry(&g, arg),
        "pick-icon" => pick(c, Picture::Icon),
        "pick-avatar" => pick(c, Picture::Avatar),
        "pick-banner" => pick(c, Picture::Banner),
        "remove-icon" => {
            with(|s| s.page.icon = Some(IconChange::Remove));
            g.set_icon(Image::default());
            g.set_has_icon(false);
            g.set_dirty(true);
        }
        "remove-avatar" | "remove-banner" => {
            with(|s| {
                if what == "remove-avatar" {
                    s.page.avatar = ImageChange::Remove;
                    s.page.avatar_preview = None;
                } else {
                    s.page.banner = ImageChange::Remove;
                    s.page.banner_preview = None;
                }
            });
            g.set_dirty(true);
            refresh_images(c);
        }
        "discard" => discard(c),
        "save" => save(c),
        _ => {}
    }
}

fn discard(c: &Controller) {
    let g = ui(c);
    g.set_dirty(false);
    g.set_error("".into());
    g.set_status("".into());
    if g.get_page() == PAGE_PROFILE {
        fill_profile(c);
        return;
    }
    if !g.get_editing() {
        fill_info(c);
        return;
    }
    let draft = with(|s| {
        let (id, draft) = s.page.draft.as_ref()?;
        let rule = s.page.rules.iter().find(|r| Some(r.id) == *id);
        Some((
            *id,
            rule.map_or_else(|| Draft::new(draft.kind), Rule::draft),
        ))
    });
    if let Some((id, draft)) = draft {
        open_rule(c, id, draft);
    }
}

fn save(c: &Controller) {
    let g = ui(c);
    let built = if g.get_page() == PAGE_PROFILE {
        save_profile(&g)
    } else if g.get_editing() {
        save_rule(&g)
    } else {
        save_info(&g)
    };
    match built {
        Ok(Some(op)) => send(c, op, Waiting::Save),
        Ok(None) => {
            g.set_dirty(false);
            g.set_status(t!(NO_CHANGES).into());
        }
        Err(text) => fail(c, &text),
    }
}

// ------------------------------------------------------- resumen/moderación

/// Opciones de un desplegable de canales: «ninguno», los de `kinds` y, si
/// el actual no está entre los que vemos, él mismo.
fn channel_choices(
    s: &Store,
    guild: u64,
    kinds: &[ChannelKind],
    none: &str,
    current: Option<u64>,
) -> (Vec<Option<u64>>, Vec<String>, i32) {
    let mut ids = vec![None];
    let mut names = vec![none.to_owned()];
    let channels: &[Channel] = s
        .guilds()
        .iter()
        .find(|g| g.id == guild)
        .map_or(&[], |g| &g.channels);
    for ch in channels {
        if kinds.contains(&ch.kind) && s.channel_visible(ch.id) {
            ids.push(Some(ch.id));
            let mark = if ch.kind == ChannelKind::Voice {
                ""
            } else {
                "#"
            };
            names.push(format!("{mark}{}", display_line(&ch.name)));
        }
    }
    if current.is_some() && !ids.contains(&current) {
        ids.push(current);
        names.push(t!("El canal actual (no puedes verlo)").into());
    }
    let index = ids.iter().position(|&id| id == current).unwrap_or(0);
    (ids, names, index as i32)
}

const TEXT_KINDS: [ChannelKind; 2] = [ChannelKind::Text, ChannelKind::Announcement];

fn minutes(secs: u32) -> String {
    match secs {
        60 => t!("1 minuto").into(),
        3600 => t!("1 hora").into(),
        s if s % 60 == 0 => tf!("{} minutos", s / 60),
        s => tf!("{} segundos", s),
    }
}

/// Pasa el servidor leído a los controles (y tira lo editado).
fn fill_info(c: &Controller) {
    let Some(info) = with(|s| {
        s.page.icon = None;
        s.page.info.clone()
    }) else {
        return;
    };
    let g = ui(c);
    {
        let s = lock(&c.store);
        let (ids, names, at) = channel_choices(
            &s,
            info.id,
            &TEXT_KINDS,
            t!("Ninguno: sin mensajes del sistema"),
            info.system_channel,
        );
        g.set_channels(strings(names));
        g.set_system_channel(at);
        let (voice, names, at) = channel_choices(
            &s,
            info.id,
            &[ChannelKind::Voice],
            t!("Ninguno"),
            info.afk_channel,
        );
        g.set_voice_channels(strings(names));
        g.set_afk_channel(at);
        with(|s| {
            s.page.channels = ids;
            s.page.voice = voice;
        });
    }
    let mut times = gs::AFK_TIMEOUTS.to_vec();
    if !times.contains(&info.afk_timeout) {
        times.push(info.afk_timeout);
    }
    g.set_afk_times(strings(times.iter().map(|&t| minutes(t))));
    g.set_afk_time(
        times
            .iter()
            .position(|&t| t == info.afk_timeout)
            .unwrap_or(0) as i32,
    );
    with(|s| s.page.afk_times = times);
    g.set_name(info.name.as_str().into());
    let off = |bit| info.system_flags & bit != 0;
    g.set_say_joins(!off(gs::SUPPRESS_JOINS));
    g.set_say_boosts(!off(gs::SUPPRESS_BOOSTS));
    g.set_say_tips(!off(gs::SUPPRESS_TIPS));
    g.set_verification_levels(strings(gs::VERIFICATION_LEVELS.map(|x| t!(x))));
    g.set_verification(info.verification as i32);
    g.set_filters(strings(gs::CONTENT_FILTERS.map(|x| t!(x))));
    g.set_filter(info.filter as i32);
    g.set_notification_levels(strings(gs::NOTIFICATION_LEVELS.map(|x| t!(x))));
    g.set_notifications(info.notifications as i32);
    g.set_community(info.community);
    // El icono que ya se ve en el carril (sin otra descarga).
    let id = info.id.to_string();
    let icon = (0..c.servers.row_count())
        .filter_map(|i| c.servers.row_data(i))
        .find(|item| item.id == id)
        .map(|item| item.icon)
        .filter(|img| img.size().width > 0 && info.icon.is_some());
    g.set_has_icon(icon.is_some());
    g.set_icon(icon.unwrap_or_default());
}

fn pick_at<T: Copy>(items: &[T], at: i32) -> Option<T> {
    items.get(usize::try_from(at).ok()?).copied()
}

fn save_info(g: &GuildAdmin<'_>) -> Result<Option<AdminOp>, String> {
    with(|s| {
        let p = &s.page;
        let Some(old) = p.info.as_ref() else {
            return Ok(None);
        };
        let mut new = old.clone();
        new.name = g.get_name().to_string();
        new.system_channel =
            pick_at(&p.channels, g.get_system_channel()).unwrap_or(old.system_channel);
        new.afk_channel = pick_at(&p.voice, g.get_afk_channel()).unwrap_or(old.afk_channel);
        new.afk_timeout = pick_at(&p.afk_times, g.get_afk_time()).unwrap_or(old.afk_timeout);
        for (on, bit) in [
            (g.get_say_joins(), gs::SUPPRESS_JOINS),
            (g.get_say_boosts(), gs::SUPPRESS_BOOSTS),
            (g.get_say_tips(), gs::SUPPRESS_TIPS),
        ] {
            if on {
                new.system_flags &= !bit;
            } else {
                new.system_flags |= bit;
            }
        }
        let level = |n: i32, old: u32| u32::try_from(n).unwrap_or(old);
        new.verification = level(g.get_verification(), old.verification);
        new.filter = level(g.get_filter(), old.filter);
        new.notifications = level(g.get_notifications(), old.notifications);
        let icon = p.icon.as_ref().unwrap_or(&IconChange::Keep);
        Ok(gs::save_guild(old, &new, icon)?.map(AdminOp::SaveInfo))
    })
}

// ------------------------------------------------------------------ AutoMod

fn fill_rules(c: &Controller) {
    let (rows, kinds) = with(|s| {
        let rows: Vec<AdminRow> = s
            .page
            .rules
            .iter()
            .map(|r| AdminRow {
                id: r.id.to_string().into(),
                title: r.name().into(),
                detail: r.summary().into(),
                extra: SharedString::new(),
                on: r.enabled(),
            })
            .collect();
        s.page.kinds = automod::creatable(&s.page.rules);
        (rows, s.page.kinds.clone())
    });
    let g = ui(c);
    g.set_rows(list(rows));
    g.set_new_kinds(strings(kinds.into_iter().map(automod::kind_label)));
}

fn open_rule(c: &Controller, id: Option<u64>, d: Draft) {
    let g = ui(c);
    let guild = with(|s| s.guild);
    let kind = d.kind;
    let (roles, channels) = {
        let s = lock(&c.store);
        let (ids, names, at) = channel_choices(&s, guild, &TEXT_KINDS, t!("No avisar"), d.alert);
        with(|s| s.page.channels = ids);
        g.set_alert_channels(strings(names));
        g.set_alert(at);
        let pick = |id: u64, name: String, on: &[u64]| PickRow {
            id: id.to_string().into(),
            name: name.into(),
            on: on.contains(&id),
        };
        let roles: Vec<PickRow> = s
            .guild_roles(guild)
            .into_iter()
            .map(|(id, name)| pick(id, display_line(name), &d.exempt_roles))
            .collect();
        let channels: Vec<PickRow> = s
            .guilds()
            .iter()
            .find(|g| g.id == guild)
            .map_or(&[][..], |g| &g.channels)
            .iter()
            .filter(|ch| s.channel_visible(ch.id))
            .map(|ch| {
                let name = display_line(&ch.name);
                let name = match ch.kind {
                    ChannelKind::Category => tf!("{} (categoría)", name),
                    ChannelKind::Voice => tf!("{} (voz)", name),
                    _ => format!("#{name}"),
                };
                pick(ch.id, name, &d.exempt_channels)
            })
            .collect();
        (roles, channels)
    };
    g.set_exempt_roles(list(roles));
    g.set_exempt_channels(list(channels));
    let mut secs = vec![0];
    let mut labels = vec![t!("No aislar").to_owned()];
    for (t, label) in automod::TIMEOUTS {
        secs.push(t);
        labels.push(t!(label).to_owned());
    }
    if !secs.contains(&d.timeout) {
        secs.push(d.timeout);
        labels.push(minutes(d.timeout));
    }
    g.set_timeouts(strings(labels));
    g.set_timeout(secs.iter().position(|&t| t == d.timeout).unwrap_or(0) as i32);
    g.set_rule_new(id.is_none());
    g.set_rule_kind(automod::kind_label(kind).into());
    g.set_rule_name(d.name.as_str().into());
    g.set_rule_enabled(d.enabled);
    g.set_has_words(automod::has_words(kind));
    g.set_has_allow(automod::has_allow_list(kind));
    g.set_has_presets(kind == automod::PRESET);
    g.set_has_mentions(kind == automod::MENTIONS);
    g.set_has_timeout(automod::can_timeout(kind));
    g.set_has_message(kind != automod::PROFILE);
    g.set_words(d.words.as_str().into());
    g.set_regex(d.regex.as_str().into());
    g.set_allow(d.allow.as_str().into());
    g.set_preset_1(d.presets[0]);
    g.set_preset_2(d.presets[1]);
    g.set_preset_3(d.presets[2]);
    g.set_mentions(d.mentions.to_string().into());
    g.set_raid(d.raid);
    g.set_block(d.block);
    g.set_block_message(d.block_message.as_str().into());
    with(|s| {
        s.page.timeouts = secs;
        s.page.draft = Some((id, d));
    });
    g.set_error("".into());
    g.set_status("".into());
    // Una regla nueva ya se puede guardar tal cual.
    g.set_dirty(id.is_none());
    g.set_editing(true);
}

fn toggle_exempt(g: &GuildAdmin<'_>, id: &str, role: bool) {
    let rows = if role {
        g.get_exempt_roles()
    } else {
        g.get_exempt_channels()
    };
    let Some(at) = rows.iter().position(|r| r.id == id) else {
        return;
    };
    let (Some(mut row), Ok(id)) = (rows.row_data(at), id.parse::<u64>()) else {
        return;
    };
    row.on = !row.on;
    with(|s| {
        if let Some((_, d)) = s.page.draft.as_mut() {
            // Los que no se ven en la lista (borrados) se conservan.
            let ids = if role {
                &mut d.exempt_roles
            } else {
                &mut d.exempt_channels
            };
            ids.retain(|&x| x != id);
            if row.on {
                ids.push(id);
            }
        }
    });
    rows.set_row_data(at, row);
    g.invoke_edited();
}

fn save_rule(g: &GuildAdmin<'_>) -> Result<Option<AdminOp>, String> {
    with(|s| {
        let guild = s.guild;
        let p = &s.page;
        let Some((id, base)) = p.draft.as_ref() else {
            return Ok(None);
        };
        // El canal elegido, por posición en la lista que se armó al abrir.
        let mentions: u32 = match base.kind {
            automod::MENTIONS => g.get_mentions().trim().parse().unwrap_or(0),
            _ => base.mentions,
        };
        let d = Draft {
            name: g.get_rule_name().to_string(),
            enabled: g.get_rule_enabled(),
            words: g.get_words().to_string(),
            regex: g.get_regex().to_string(),
            allow: g.get_allow().to_string(),
            presets: [g.get_preset_1(), g.get_preset_2(), g.get_preset_3()],
            mentions,
            raid: g.get_raid(),
            block: g.get_block(),
            block_message: g.get_block_message().to_string(),
            alert: pick_at(&p.channels, g.get_alert()).unwrap_or(base.alert),
            timeout: pick_at(&p.timeouts, g.get_timeout()).unwrap_or(base.timeout),
            ..base.clone()
        };
        let rule = p.rules.iter().find(|r| Some(r.id) == *id);
        Ok(automod::save_rule(guild, rule, &d)?.map(AdminOp::SaveRule))
    })
}

// --------------------------------------------------------- listas y registro

fn fill_bans(c: &Controller, bans: &[Ban]) {
    let rows = bans
        .iter()
        .map(|b| AdminRow {
            id: b.user.to_string().into(),
            title: if b.name == b.username {
                b.name.as_str().into()
            } else {
                format!("{} (@{})", b.name, b.username).into()
            },
            detail: if b.reason.is_empty() {
                t!("Sin motivo").into()
            } else {
                b.reason.as_str().into()
            },
            ..AdminRow::default()
        })
        .collect();
    ui(c).set_rows(list(rows));
    set_pager(
        c,
        bans.last().map(|b| b.user),
        bans.len() >= gs::PAGE,
        bans.len(),
    );
}

fn set_pager(c: &Controller, last: Option<u64>, more: bool, shown: usize) {
    let page = with(|s| {
        s.page.last = last;
        s.page.cursors.len().max(1)
    });
    let g = ui(c);
    g.set_has_prev(page > 1);
    g.set_has_next(more && last.is_some());
    let first = (page - 1) * gs::PAGE + 1;
    g.set_page_label(
        if shown == 0 {
            tf!("Página {}", page)
        } else {
            tf!("Página {} · del {} al {}", page, first, first + shown - 1)
        }
        .into(),
    );
}

/// «caduca dentro de 3 días».
pub fn expires_in(expires: Option<u64>, now: u64) -> String {
    let Some(end) = expires else {
        return t!("no caduca").into();
    };
    let mins = end.saturating_sub(now) / 60_000;
    let unit = |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    match mins {
        0 => t!("caduca en menos de un minuto").into(),
        1..60 => tf!("caduca en {}", unit(mins, t!("minuto"), t!("minutos"))),
        60..1440 => tf!("caduca en {}", unit(mins / 60, t!("hora"), t!("horas"))),
        _ => tf!("caduca en {}", unit(mins / 1440, t!("día"), t!("días"))),
    }
}

fn invite_row(i: &Invite, now: u64) -> AdminRow {
    let mut detail = Vec::new();
    if !i.channel.is_empty() {
        detail.push(format!("#{}", i.channel));
    }
    if !i.inviter.is_empty() {
        detail.push(tf!("creada por {}", i.inviter));
    }
    if i.temporary {
        detail.push(t!("membresía temporal").into());
    }
    detail.push(expires_in(i.expires_ms, now));
    AdminRow {
        id: i.code.as_str().into(),
        title: i.code.as_str().into(),
        detail: detail.join(" · ").into(),
        extra: match (i.uses, i.max_uses) {
            (1, 0) => t!("1 uso").into(),
            (n, 0) => tf!("{} usos", n).into(),
            (n, max) => tf!("{} de {} usos", n, max).into(),
        },
        on: false,
    }
}

fn fill_audit(c: &Controller, page: &audit_log::Page) {
    let now = now_ms();
    let rows = page
        .entries
        .iter()
        .map(|e| AuditRow {
            id: e.id.to_string().into(),
            who: e.who.as_str().into(),
            what: e.what.as_str().into(),
            time: format_time(e.time_ms, now, c.offset_min, false).into(),
            reason: e.reason.as_str().into(),
            details: e.details.join("\n").into(),
            open: false,
        })
        .collect();
    with(|s| {
        s.page.authors = page
            .entries
            .iter()
            .map(|e| (e.id.to_string(), e.user, e.who.clone()))
            .collect();
    });
    ui(c).set_audit(list(rows));
    set_pager(
        c,
        page.entries.last().map(|e| e.id),
        page.more,
        page.entries.len(),
    );
}

fn open_entry(g: &GuildAdmin<'_>, id: &str) {
    let rows = g.get_audit();
    if let Some(at) = rows.iter().position(|r| r.id == id)
        && let Some(mut row) = rows.row_data(at)
        && !(row.details.is_empty() && row.reason.is_empty())
    {
        row.open = !row.open;
        rows.set_row_data(at, row);
    }
}

fn filter_by(c: &Controller, user: Option<u64>, name: &str) {
    with(|s| {
        s.page.query.user = user;
        s.page.cursors = vec![None];
        s.searching = None;
    });
    ui(c).set_audit_user(name.into());
    load_audit(c);
}

/// Un id, alguien de la página que se ve o, si no, quien encuentre Discord.
fn filter_by_text(c: &Controller, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        filter_by(c, None, "");
        return;
    }
    if text.len() >= 15
        && let Ok(id) = text.parse::<u64>()
    {
        filter_by(c, Some(id), text);
        return;
    }
    let wanted = text.trim_start_matches('@').to_lowercase();
    let seen = with(|s| {
        let a = &s.page.authors;
        let hit = |f: &dyn Fn(&str) -> bool| {
            a.iter()
                .find(|a| a.1.is_some() && f(&a.2.to_lowercase()))
                .map(|a| (a.1, a.2.clone()))
        };
        hit(&|n| n == wanted).or_else(|| hit(&|n| n.starts_with(&wanted)))
    });
    if let Some((id, name)) = seen {
        filter_by(c, id, &name);
        return;
    }
    let (seq, guild) = with(|s| {
        s.search += 1;
        s.searching = Some(wanted.clone());
        (SEARCH_BASE + s.search, s.guild)
    });
    let g = ui(c);
    g.set_error("".into());
    g.set_status(t!(SEARCHING).into());
    if !c.command(UiCommand::SearchMembers {
        seq,
        query: wanted,
        guilds: vec![guild],
    }) {
        with(|s| s.searching = None);
        fail(c, t!(QUEUE_BUSY));
        return;
    }
    // Discord no responde nada si no encuentra a nadie.
    slint::Timer::single_shot(SEARCH_WAIT, move || {
        let waiting = with(|s| SEARCH_BASE + s.search == seq && s.searching.take().is_some());
        if waiting && let Some(c) = current() {
            fail(&c, t!(NOBODY));
        }
    });
}

// ------------------------------------------------------------------- perfil

fn fill_profile(c: &Controller) {
    let Some(p) = with(|s| {
        s.page.avatar = ImageChange::Keep;
        s.page.banner = ImageChange::Keep;
        s.page.avatar_preview = None;
        s.page.banner_preview = None;
        s.page.profile.clone()
    }) else {
        return;
    };
    let g = ui(c);
    let nitro = p.nitro.unwrap_or_else(|| lock(&c.store).server_profiles());
    g.set_nitro(nitro);
    g.set_global_name(p.global.name.as_str().into());
    g.set_initials(
        initials(if p.nick.is_empty() {
            &p.global.name
        } else {
            &p.nick
        })
        .into(),
    );
    g.set_profile(ProfileView {
        username: p.global.username.as_str().into(),
        bio: p.global.bio.as_str().into(),
        pronouns: p.global.pronouns.as_str().into(),
        ..ProfileView::default()
    });
    g.set_nick(p.nick.as_str().into());
    g.set_pronouns(p.pronouns.as_str().into());
    g.set_bio(p.bio.as_str().into());
    refresh_images(c);
}

/// Avatar y banner de la vista previa: lo elegido, lo propio del servidor
/// o lo global.
pub(super) fn refresh_images(c: &Controller) {
    let g = ui(c);
    if g.get_page() != PAGE_PROFILE {
        return;
    }
    let me = lock(&c.store).me().id;
    let Some((avatar, banner)) = with(|s| {
        let p = &s.page;
        let guild = s.guild;
        let profile = p.profile.as_ref()?;
        let own = |change: &ImageChange, hash: &Option<String>| match change {
            ImageChange::Remove => None,
            _ => hash
                .as_deref()
                .map(|h| dl_core::cdn::member_image_ref(guild, h).to_string()),
        };
        let avatar = own(&p.avatar, &profile.avatar);
        let banner = own(&p.banner, &profile.banner);
        g.set_own_avatar(avatar.is_some() || p.avatar_preview.is_some());
        g.set_own_banner(banner.is_some() || p.banner_preview.is_some());
        Some((
            (
                p.avatar_preview.clone(),
                avatar.or_else(|| profile.global.avatar.clone()),
            ),
            (
                p.banner_preview.clone(),
                banner.or_else(|| profile.global.banner.clone()),
            ),
        ))
    }) else {
        return;
    };
    let mut wanted = Vec::new();
    let scale = c.scale();
    g.set_avatar(avatar.0.unwrap_or_else(|| {
        let req = avatar
            .1
            .and_then(|h| profile::avatar_req(me, &h, profile::CARD_AVATAR, scale));
        profile::cached_or_ask(c, req, &mut wanted)
    }));
    g.set_banner(banner.0.unwrap_or_else(|| {
        let req = banner.1.and_then(|h| profile::banner_req(me, &h, scale));
        profile::cached_or_ask(c, req, &mut wanted)
    }));
    c.request(wanted);
}

fn save_profile(g: &GuildAdmin<'_>) -> Result<Option<AdminOp>, String> {
    with(|s| {
        let Some(old) = s.page.profile.as_ref() else {
            return Ok(None);
        };
        let new = GuildProfileSave {
            nick: g.get_nick().to_string(),
            bio: g.get_bio().to_string(),
            pronouns: g.get_pronouns().to_string(),
            avatar: s.page.avatar.clone(),
            banner: s.page.banner.clone(),
        };
        let (member, profile) = guild_profile::save(s.guild, old, &new, g.get_nitro())
            .map_err(|e| e.text().to_owned())?;
        Ok((member.is_some() || profile.is_some())
            .then_some(AdminOp::SaveProfile { member, profile }))
    })
}

// ----------------------------------------------------------------- imágenes

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picture {
    Emoji,
    Icon,
    Avatar,
    Banner,
}

fn pick(c: &Controller, what: Picture) {
    let owner = crate::system::native_hwnd(c.window.window());
    let generation = c.generation;
    let seq = with(|s| s.pick_seq);
    let scale = c.scale();
    let title = match what {
        Picture::Emoji => t!("Elegir imagen para un emoji estático"),
        Picture::Icon => t!("Elegir icono del servidor"),
        Picture::Avatar => t!("Elegir avatar para este servidor"),
        Picture::Banner => t!("Elegir banner para este servidor"),
    };
    let opened = crate::files::pick_image(owner, title, move |path| {
        if let Some(path) = path {
            prepare_here(generation, seq, what, &path, scale);
        }
    });
    if !opened {
        fail(c, t!(NO_PICKER));
    }
}

/// Prepara la imagen en el hilo actual (nunca el de Slint) y la entrega.
fn prepare_here(generation: u64, seq: u64, what: Picture, path: &std::path::Path, scale: f32) {
    let on_ui = move |f: Box<dyn FnOnce(&Controller) + Send>| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(c) = current().filter(|c| c.generation == generation)
                && with(|s| s.pick_seq) == seq
            {
                f(&c);
            }
        });
    };
    on_ui(Box::new(|c| ui(c).set_status(t!(PREPARING).into())));
    let result = match what {
        Picture::Icon | Picture::Emoji => {
            let side = (88.0 * scale).round().max(1.0) as u32;
            profile_image::prepare_icon(path, side)
        }
        Picture::Avatar => {
            let size = profile::preview_size(Kind::Avatar, scale);
            profile_image::prepare(path, Kind::Avatar, size)
        }
        Picture::Banner => {
            let size = profile::preview_size(Kind::Banner, scale);
            profile_image::prepare(path, Kind::Banner, size)
        }
    };
    on_ui(Box::new(move |c| image_ready(c, what, result)));
}

fn image_ready(c: &Controller, what: Picture, result: Result<Prepared, &'static str>) {
    let g = ui(c);
    g.set_status("".into());
    let p = match result {
        Ok(p) => p,
        Err(text) => {
            fail(c, text);
            return;
        }
    };
    let image = Image::from_rgba8(p.preview);
    with(|s| match what {
        Picture::Icon | Picture::Emoji => {
            s.page.icon = Some(IconChange::Set(p.data_uri));
            g.set_icon(image);
            g.set_has_icon(true);
        }
        Picture::Avatar => {
            s.page.avatar = ImageChange::Set(p.data_uri);
            s.page.avatar_preview = Some(image);
        }
        Picture::Banner => {
            s.page.banner = ImageChange::Set(p.data_uri);
            s.page.banner_preview = Some(image);
        }
    });
    if what == Picture::Emoji {
        g.set_emoji_id("".into());
        g.set_emoji_name("".into());
        return;
    }
    g.invoke_edited();
    refresh_images(c);
}

// --------------------------------------------------------------- respuestas

/// Respuestas de la red para estas páginas. `false`: no eran de aquí.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    match u {
        UiUpdate::Server(ServerReply::Admin { seq, result }) => {
            if with(|s| s.seq) == *seq {
                let waiting = with(|s| std::mem::take(&mut s.waiting));
                match result {
                    Ok(reply) => arrived(c, reply, waiting),
                    Err(text) => failed(c, text, &waiting),
                }
            }
            true
        }
        UiUpdate::Members { seq, found } if *seq >= SEARCH_BASE => {
            let Some(wanted) = with(|s| {
                (SEARCH_BASE + s.search == *seq)
                    .then(|| s.searching.take())
                    .flatten()
            }) else {
                return true;
            };
            let exact = found.iter().find(|f| f.1.to_lowercase() == wanted);
            match exact.or(found.first()) {
                Some((id, name, _)) => filter_by(c, Some(*id), &display_line(name)),
                None => fail(c, t!(NOBODY)),
            }
            true
        }
        // Nos echaron, lo borraron o cambió un permiso: cerrar en vez de
        // dejar controles que ya no valen.
        UiUpdate::Guilds => {
            let g = ui(c);
            if g.get_page() != PAGE_CLOSED {
                let guild = with(|s| s.guild);
                let store = lock(&c.store);
                let gone = !store.guilds().iter().any(|g| g.id == guild);
                let now = access(&store, guild);
                drop(store);
                let lost = g.get_page() == PAGE_SETTINGS && !now.allows(g.get_section());
                if gone || lost {
                    close(c);
                    c.show_error(if gone {
                        t!("Ya no estás en ese servidor.")
                    } else {
                        t!("Ya no tienes permiso para ver esos ajustes.")
                    });
                }
            }
            false
        }
        _ => false,
    }
}

fn failed(c: &Controller, text: &str, waiting: &Waiting) {
    fail(c, text);
    // Una página que no llegó: se sigue en la que se ve.
    if *waiting == Waiting::Load {
        with(|s| {
            if let Some(cursors) = s.page.back.take() {
                s.page.cursors = cursors;
            }
        });
    }
}

fn arrived(c: &Controller, reply: &AdminReply, waiting: Waiting) {
    let g = ui(c);
    g.set_busy(false);
    g.set_error("".into());
    let saved = waiting == Waiting::Save;
    if saved {
        g.set_dirty(false);
        g.set_status(t!(SAVED).into());
    }
    match reply {
        AdminReply::Security {
            findings,
            channels,
            pending,
            note,
        } => {
            g.set_community_hint(note.as_str().into());
            g.set_rows(list(
                findings
                    .iter()
                    .enumerate()
                    .map(|(i, (_, name, _, severity, detail))| AdminRow {
                        id: i.to_string().into(),
                        title: name.as_str().into(),
                        detail: detail.as_str().into(),
                        extra: severity.as_str().into(),
                        ..Default::default()
                    })
                    .collect(),
            ));
            with(|s| s.page.findings.clone_from(findings));
            g.set_exempt_channels(list(
                channels
                    .iter()
                    .map(|(id, name)| PickRow {
                        id: id.to_string().into(),
                        name: name.as_str().into(),
                        on: false,
                    })
                    .collect(),
            ));
            g.set_raid_pending(*pending);
            g.set_raid_panel(*pending);
        }
        AdminReply::RaidResult(text, pending) => {
            g.set_status("".into());
            g.set_community_hint(text.as_str().into());
            g.set_raid_pending(*pending);
        }
        AdminReply::Welcome(w) => {
            g.set_community_hint(w.description.as_str().into());
            g.set_rows(list(recommendations(&lock(&c.store), with(|s| s.guild), w)));
        }
        AdminReply::Counts(total, online) => {
            let count = |n: Option<u64>| n.map_or_else(|| "—".to_owned(), |n| n.to_string());
            g.set_community_hint(tf!("Miembros ≈ {} · En línea ≈ {}. Discord no proporcionó los valores marcados con —. La actividad refleja solo los mensajes en memoria.",count(*total),count(*online)).into());
        }
        AdminReply::EmojiCreated(id, name) => {
            let mut rows: Vec<_> = g.get_rows().iter().collect();
            rows.push(AdminRow {
                id: id.to_string().into(),
                title: name.as_str().into(),
                detail: t!("Estático").into(),
                ..Default::default()
            });
            g.set_rows(list(rows));
            with(|s| s.page.icon = None);
            g.set_has_icon(false);
            g.set_icon(Image::default());
            g.set_emoji_name("".into());
        }
        AdminReply::EmojiRenamed => {
            let rows = g.get_rows();
            if let Some((i, mut row)) = rows
                .iter()
                .enumerate()
                .find(|(_, r)| r.id == g.get_emoji_id())
            {
                row.title = g.get_emoji_name().trim().into();
                rows.set_row_data(i, row);
            }
            g.set_emoji_id("".into());
            g.set_emoji_name("".into());
        }
        AdminReply::Info(info) => {
            with(|s| s.page.info = Some((**info).clone()));
            g.set_server(display_line(&info.name).into());
            fill_info(c);
        }
        AdminReply::Bans(bans) => fill_bans(c, bans),
        AdminReply::Invites(invites) => {
            let now = now_ms();
            g.set_rows(list(invites.iter().map(|i| invite_row(i, now)).collect()));
        }
        AdminReply::Rules(rules) => {
            with(|s| s.page.rules = rules.clone());
            fill_rules(c);
        }
        AdminReply::Rule(rule) => {
            with(|s| {
                let rules = &mut s.page.rules;
                match rules.iter_mut().find(|r| r.id == rule.id) {
                    Some(r) => *r = (**rule).clone(),
                    None => rules.push((**rule).clone()),
                }
            });
            fill_rules(c);
            if saved {
                go(c, Next::Rules);
                g.set_status(t!(SAVED).into());
            }
        }
        AdminReply::Audit(page) => fill_audit(c, page),
        AdminReply::Profile(p) => {
            with(|s| s.page.profile = Some((**p).clone()));
            fill_profile(c);
        }
        AdminReply::Done => match waiting {
            Waiting::Remove(id) => removed(c, &id),
            // Guardado, pero no se pudo volver a leer: se vuelve a abrir.
            Waiting::Save if g.get_page() == PAGE_PROFILE => load(c, AdminOp::Profile),
            _ => {}
        },
    }
    // `Done` no trae página, y pudo empezar otra lectura.
    if !matches!(reply, AdminReply::Done) {
        with(|s| s.page.back = None);
        g.set_loading(false);
    }
}

/// Quita la fila `id`, ya borrada en Discord.
fn removed(c: &Controller, id: &str) {
    let g = ui(c);
    if g.get_section() == AUTOMOD {
        with(|s| s.page.rules.retain(|r| r.id.to_string() != id));
        fill_rules(c);
        g.set_status(t!("Regla borrada.").into());
        return;
    }
    let rows = g.get_rows();
    let left: Vec<AdminRow> = rows.iter().filter(|r| r.id != id).collect();
    let empty = left.is_empty();
    g.set_rows(list(left));
    if g.get_section() == EMOJIS {
        g.set_emoji_id("".into());
        g.set_emoji_name("".into());
        g.set_status(t!("Emoji eliminado.").into());
    } else if g.get_section() == BANS {
        g.set_status(t!("Persona desbaneada.").into());
        if empty && (g.get_has_prev() || g.get_has_next()) {
            with(|s| {
                if s.page.cursors.len() > 1 {
                    s.page.cursors.pop();
                }
            });
            load_bans(c);
        }
    } else {
        g.set_status(t!("Invitación revocada.").into());
    }
}

// ---------------------------------------------------------------- app falsa

/// Acciones de la app falsa (capturas sin clics).
#[allow(dead_code)] // solo la app falsa
#[derive(Debug, Clone)]
pub enum AdminScript {
    /// Acción del menú (40 ajustes, 41 perfil) sobre el servidor.
    Menu(u64, i32),
    /// Una acción de la interfaz con su argumento.
    Do(&'static str, &'static str),
    /// Edita un texto: «words», «nick», «name»…
    Type(&'static str, &'static str),
}

#[allow(dead_code)] // solo la app falsa
pub fn admin_script(step: AdminScript) {
    let Some(c) = current() else {
        return;
    };
    let g = ui(&c);
    match step {
        AdminScript::Menu(guild, a) => {
            menu_opened(&c, Target::Guild(guild));
            menu_action(&c, Target::Guild(guild), a);
        }
        // «#n»: la entrada n de la auditoría (sus ids cambian con la hora).
        AdminScript::Do(what, arg) => match arg.strip_prefix('#').map(str::parse) {
            Some(Ok(n)) => {
                let row = g.get_audit().row_data(n);
                action(&c, what, &row.map(|r| r.id).unwrap_or_default());
            }
            _ => action(&c, what, arg),
        },
        AdminScript::Type(field, text) => {
            match field {
                "words" => g.set_words(text.into()),
                "nick" => g.set_nick(text.into()),
                "name" => g.set_name(text.into()),
                _ => return,
            }
            g.invoke_edited();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, value::to_raw_value};

    fn store(permissions: u64, my_roles: serde_json::Value) -> Store {
        let ready = json!({
            "user": {"id": "1", "username": "ana"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{
                "id": "2", "name": "Casa", "properties": {"owner_id": "99"},
                "roles": [{"id": "2", "permissions": "1024", "name": "@everyone", "position": 0},
                    {"id": "8", "permissions": permissions.to_string(), "name": "Mods", "position": 2},
                    {"id": "7", "permissions": "0", "name": "VIP", "position": 5}],
                "channels": [{"id": "3", "type": 0, "name": "general", "position": 0},
                    {"id": "4", "type": 2, "name": "Charla", "position": 1}],
            }],
            "merged_members": [[{"user_id": "1", "roles": my_roles}]],
        });
        let mut s = Store::new();
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        s
    }

    #[test]
    fn community_only_shows_visible_channels() {
        let mut s = store(0, json!(["8"]));
        let w = gs::Welcome {
            description: String::new(),
            channels: vec![
                (3, "Chat".into(), String::new()),
                (5, "Otro".into(), String::new()),
            ],
        };
        assert_eq!(recommendations(&s, 2, &w).len(), 1);
        s.deny(3);
        assert!(recommendations(&s, 2, &w).is_empty());
        assert!(activity(&s, 2).is_empty());
        assert!(!access(&s, 2).allows(EMOJIS));
        assert!(access(&store(MANAGE_EXPRESSIONS, json!(["8"])), 2).allows(EMOJIS));
    }

    #[test]
    fn sections_follow_the_permissions() {
        assert!(!Access::default().allows(SECURITY));
        assert!(
            Access {
                manage: true,
                ..Access::default()
            }
            .allows(SECURITY)
        );
        let none = access(&store(perm::MANAGE_GUILD, json!([])), 2);
        assert_eq!(none, Access::default());
        assert!(!none.settings() && none.first().is_none());

        let a = access(&store(perm::VIEW_AUDIT_LOG, json!(["8"])), 2);
        assert!(a.settings() && !a.allows(OVERVIEW) && !a.allows(BANS));
        assert_eq!(a.first(), Some(AUDIT));

        let a = access(
            &store(perm::MANAGE_GUILD | perm::BAN_MEMBERS, json!(["8"])),
            2,
        );
        assert_eq!(a.first(), Some(OVERVIEW));
        assert!(a.allows(BANS) && !a.allows(AUDIT));
        assert_eq!(access(&store(0, json!(["8"])), 999), Access::default());
    }

    #[test]
    fn channel_choices_keep_the_unknown_current_one() {
        let s = store(0, json!(["8"]));
        let (ids, names, at) = channel_choices(&s, 2, &TEXT_KINDS, "Ninguno", Some(3));
        assert_eq!((ids, at), (vec![None, Some(3)], 1));
        assert_eq!(names, ["Ninguno", "#general"]);
        let (ids, _, at) = channel_choices(&s, 2, &[ChannelKind::Voice], "Ninguno", Some(50));
        assert_eq!((ids, at), (vec![None, Some(4), Some(50)], 2));
        let (_, _, at) = channel_choices(&s, 2, &TEXT_KINDS, "Ninguno", None);
        assert_eq!(at, 0);
    }

    #[test]
    fn roles_go_from_the_highest_without_everyone() {
        let s = store(0, json!([]));
        assert_eq!(s.guild_roles(2), [(7, "VIP"), (8, "Mods")]);
        assert_eq!(s.role_name(2, 8), Some("Mods"));
    }

    #[test]
    fn invite_expiry_text() {
        let m = 60_000;
        assert_eq!(expires_in(None, 5), "no caduca");
        assert_eq!(expires_in(Some(3), 5), "caduca en menos de un minuto");
        assert_eq!(expires_in(Some(m), 0), "caduca en 1 minuto");
        assert_eq!(expires_in(Some(120 * m), 0), "caduca en 2 horas");
        assert_eq!(expires_in(Some(1440 * m), 0), "caduca en 1 día");
        assert_eq!(expires_in(Some(7 * 1440 * m), 0), "caduca en 7 días");
    }

    #[test]
    fn durations() {
        assert_eq!(minutes(60), "1 minuto");
        assert_eq!(minutes(900), "15 minutos");
        assert_eq!(minutes(3600), "1 hora");
        assert_eq!(minutes(90), "90 segundos");
    }
}
