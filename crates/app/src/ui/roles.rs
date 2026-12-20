//! Editor de roles del servidor (menú del servidor, 30) y permisos de un
//! canal o categoría (31). Cada rol se edita en un borrador que solo se
//! envía al guardar; los que están por encima del usuario y los permisos
//! que él no tiene se ven, pero no se tocan.
//!
//! Memoria: todo (borrador, filas) existe solo con el editor abierto.

use std::cell::RefCell;
use std::rc::Rc;

use dl_core::guild_roles::{self as ops, MemberInfo, RoleView, Rule, Tri};
use dl_core::model::{ChannelKind, Guild};
use dl_core::permissions as perm;
use dl_core::profile as prof;
use dl_core::store::Store;
use dl_core::text::display_line;
use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};

use super::menu::Target;
use super::{Controller, lock, slint_color};
use crate::bridge::{RoleDone, RoleOp, UiCommand, UiUpdate};
use crate::{PermRow, RoleRow, RolesOps};

const UNSAVED: &str = "Guarda o descarta los cambios primero.";
const BAD_NAME: &str = "Escribe un nombre para el rol.";
const CANNOT_MOVE: &str = "Ese rol no se puede mover más.";
const ABOVE: &str = "Este rol está a tu altura o por encima: solo puedes verlo.";
const SOME_LOCKED: &str = "Los permisos en gris no los puedes cambiar porque tú no los tienes.";
const MEMBER_LOCKED: &str =
    "Solo puedes cambiar los permisos de miembros que estén por debajo de ti.";

/// Color de un rol: (color, lo tiene). 0 es «sin color».
pub(super) fn role_color(rgb: u32) -> (Color, bool) {
    (slint_color(rgb), rgb != 0)
}

/// Lo que se edita: el rol del servidor o la regla del canal, como estaba
/// al elegirlo. El borrador de los bits va al lado.
#[derive(Debug, Clone)]
enum Draft {
    Role { old: RoleView, permissions: u64 },
    Rule { old: Rule, new: Rule },
}

#[derive(Default)]
struct State {
    guild: u64,
    /// Canal o categoría de los permisos (`None`: roles del servidor).
    channel: Option<(u64, Option<ChannelKind>)>,
    draft: Option<Draft>,
    /// Bits que se pueden tocar en lo elegido.
    mask: u64,
    /// Reglas del canal: las del Store (`seen`) y como se ven aquí, con lo
    /// guardado desde entonces (el CHANNEL_UPDATE puede tardar).
    seen: Vec<Rule>,
    rules: Vec<Rule>,
    /// Miembro con regla cuyos roles se pidieron para la jerarquía.
    member: Option<(u64, MemberInfo)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn ops_of(c: &Controller) -> RolesOps<'_> {
    c.window.global::<RolesOps>()
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    STATE.with(|s| *s.borrow_mut() = State::default());
    let g = ctrl.window.global::<RolesOps>();
    g.on_to_color(|h| prof::parse_hex(&h).map_or(Color::default(), slint_color));
    g.on_normalize(|h| {
        prof::parse_hex(&h)
            .map(prof::to_hex)
            .unwrap_or_default()
            .into()
    });
    let weak = Rc::downgrade(ctrl);
    g.on_action(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            action(&c, &what, &arg);
        }
    });
}

fn guild_of(s: &Store, id: u64) -> Option<&Guild> {
    s.guilds().iter().find(|g| g.id == id)
}

// --------------------------------------------------------------------- menú

/// Qué ofrece el menú del clic derecho: (roles del servidor, permisos del
/// canal o categoría).
pub fn menu_rights(s: &Store, target: Target) -> (bool, bool) {
    let me = s.me().id;
    let rules = |guild: u64, channel: u64| {
        guild_of(s, guild).is_some_and(|g| {
            ops::overwrite_mask(g, channel, me) != 0 && ops::channel_rules(g, channel).is_some()
        })
    };
    match target {
        Target::Guild(g) => (
            guild_of(s, g).is_some_and(|g| perm::has_guild(g, me, perm::MANAGE_ROLES)),
            false,
        ),
        Target::Category(g, id) | Target::Channel(Some(g), id) => (false, rules(g, id)),
        Target::Dms | Target::Channel(None, _) => (false, false),
    }
}

pub(super) fn menu_opened(c: &Controller, target: Target) {
    let (roles, rules) = menu_rights(&lock(&c.store), target);
    let g = ops_of(c);
    g.set_menu_roles(roles);
    g.set_menu_rules(rules);
}

/// Acciones 30–39 del menú: 30 roles del servidor, 31 permisos del canal.
pub(super) fn menu_action(c: &Controller, target: Target, action: i32) {
    let (roles, rules) = menu_rights(&lock(&c.store), target);
    match (action, target) {
        (30, Target::Guild(guild)) if roles => open(c, guild, None),
        (31, Target::Category(guild, id) | Target::Channel(Some(guild), id)) if rules => {
            open(c, guild, Some(id));
        }
        _ => {}
    }
}

fn open(c: &Controller, guild: u64, channel: Option<u64>) {
    close(c);
    let title = {
        let s = lock(&c.store);
        let named = channel.and_then(|id| s.channel_ref(id).map(|r| (r.kind, r.name)));
        STATE.with(|st| {
            let mut st = st.borrow_mut();
            st.guild = guild;
            st.channel = channel.map(|id| (id, named.map(|n| n.0)));
            if let (Some(id), Some(g)) = (channel, guild_of(&s, guild)) {
                let rules = ops::channel_rules(g, id).unwrap_or_default();
                st.rules.clone_from(&rules);
                st.seen = rules;
            }
        });
        match (channel, named) {
            (None, _) => tf!("Roles de «{}»", super::servers::guild_name_of(&s, guild)),
            (_, Some((ChannelKind::Category, name))) => {
                tf!("Permisos de la categoría «{}»", display_line(name))
            }
            (_, Some((_, name))) => tf!("Permisos de #{}", display_line(name)),
            (_, None) => t!("Permisos del canal").to_owned(),
        }
    };
    let g = ops_of(c);
    g.set_channel(channel.is_some());
    g.set_title(title.into());
    g.set_tab(i32::from(channel.is_some()));
    g.set_open(true);
    fill_list(c);
    // El primero que se pueda tocar (o el primero).
    let rows = g.get_roles();
    let first = rows
        .iter()
        .find(|r| !r.locked)
        .or_else(|| rows.row_data(0))
        .and_then(|r| r.id.parse().ok());
    if let Some(id) = first {
        select(c, id);
    }
}

fn close(c: &Controller) {
    STATE.with(|s| *s.borrow_mut() = State::default());
    let g = ops_of(c);
    g.set_open(false);
    g.set_busy(false);
    g.set_error("".into());
    g.set_roles(ModelRc::default());
    g.set_picking(false);
    clear_selection(c);
}

fn clear_selection(c: &Controller) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.draft = None;
        s.mask = 0;
    });
    let g = ops_of(c);
    g.set_selected("".into());
    g.set_perms(ModelRc::default());
    g.set_name("".into());
    g.set_color("".into());
    g.set_note("".into());
    g.set_dirty(false);
    g.set_confirm_delete(false);
    g.set_can_delete(false);
    g.set_can_up(false);
    g.set_can_down(false);
}

// ------------------------------------------------------------------- listas

/// Filas de roles del servidor, del más alto a @everyone.
pub fn role_rows(g: &Guild, me: u64) -> Vec<RoleRow> {
    ops::role_order(g)
        .into_iter()
        .filter_map(|id| role_row(g, me, id))
        .collect()
}

fn role_row(g: &Guild, me: u64, id: u64) -> Option<RoleRow> {
    let v = ops::role_view(g, id)?;
    let (color, has_color) = role_color(v.color);
    Some(RoleRow {
        id: id.to_string().into(),
        name: v.name.into(),
        color,
        has_color,
        locked: !perm::can_manage_role(g, me, id),
        member: false,
    })
}

/// El nombre de un miembro con regla, si se conoce de algún sitio.
fn member_name(s: &Store, channel: u64, id: u64, known: Option<&(u64, MemberInfo)>) -> String {
    if let Some((_, info)) = known.filter(|k| k.0 == id) {
        return info.name.clone();
    }
    if s.me().id == id {
        return display_line(s.me().display_name());
    }
    s.member_list()
        .and_then(|l| {
            l.rows.iter().find_map(|r| match r {
                dl_core::member_list::Row::Member(m) if m.id == id => Some(display_line(&m.name)),
                _ => None,
            })
        })
        .or_else(|| {
            let m = s.messages(channel).iter().find(|m| m.author.id == id)?;
            Some(display_line(m.author.display_name()))
        })
        .unwrap_or_else(|| tf!("Miembro {}", id))
}

fn fill_list(c: &Controller) {
    let picking = ops_of(c).get_picking();
    let (rows, can_create) = STATE.with(|st| {
        let st = st.borrow();
        let s = lock(&c.store);
        let me = s.me().id;
        let Some(g) = guild_of(&s, st.guild) else {
            return (Vec::new(), false);
        };
        let Some((channel, _)) = st.channel else {
            return (role_rows(g, me), perm::has_guild(g, me, perm::MANAGE_ROLES));
        };
        let candidates: Vec<RoleRow> = ops::role_order(g)
            .into_iter()
            .filter(|id| !st.rules.iter().any(|r| r.id == *id))
            .filter_map(|id| role_row(g, me, id))
            .filter(|r| !r.locked)
            .collect();
        if picking {
            return (candidates, true);
        }
        let rows = st
            .rules
            .iter()
            .filter_map(|r| {
                if r.member {
                    Some(RoleRow {
                        id: r.id.to_string().into(),
                        name: member_name(&s, channel, r.id, st.member.as_ref()).into(),
                        member: true,
                        ..RoleRow::default()
                    })
                } else {
                    role_row(g, me, r.id)
                }
            })
            .collect();
        (rows, !candidates.is_empty())
    });
    let g = ops_of(c);
    g.set_can_create(can_create);
    let old = g.get_roles();
    if old.row_count() == rows.len() {
        // Sin rehacer la lista: conserva el desplazamiento.
        for (i, row) in rows.into_iter().enumerate() {
            if old.row_data(i).as_ref() != Some(&row) {
                old.set_row_data(i, row);
            }
        }
    } else {
        g.set_roles(ModelRc::from(Rc::new(VecModel::from(rows))));
    }
}

/// Filas de permisos de un rol (`kind` = `None`) o de un canal de este
/// tipo. `state` da el estado de cada bit; fuera de `mask`, bloqueado.
pub fn perm_rows(kind: Option<ChannelKind>, mask: u64, state: &dyn Fn(u8) -> i32) -> Vec<PermRow> {
    let mut out = Vec::new();
    for (name, list) in &ops::GROUPS {
        let mut header = Some(PermRow {
            header: true,
            name: t!(name).into(),
            ..PermRow::default()
        });
        for p in *list {
            if kind.is_some_and(|k| !ops::applies_to(p, k)) {
                continue;
            }
            out.extend(header.take());
            out.push(PermRow {
                header: false,
                bit: i32::from(p.bit),
                // En un canal, el bit de los roles es «gestionar permisos».
                name: if kind.is_some() && 1u64 << p.bit == perm::MANAGE_ROLES {
                    t!("Gestionar permisos").into()
                } else {
                    t!(p.name).into()
                },
                state: state(p.bit),
                locked: mask >> p.bit & 1 == 0,
            });
        }
    }
    out
}

fn tri_number(t: Tri) -> i32 {
    match t {
        Tri::Inherit => 0,
        Tri::Allow => 1,
        Tri::Deny => 2,
    }
}

// ----------------------------------------------------------------- selección

/// Carga un rol (o la regla de un canal) en el editor, tal como está.
fn select(c: &Controller, id: u64) {
    let channel = STATE.with(|s| s.borrow().channel);
    match channel {
        None => select_role(c, id),
        Some((channel, kind)) => select_rule(c, id, channel, kind),
    }
}

fn set_perms(c: &Controller, rows: Vec<PermRow>) {
    let g = ops_of(c);
    let old = g.get_perms();
    if old.row_count() == rows.len() {
        for (i, row) in rows.into_iter().enumerate() {
            if old.row_data(i).as_ref() != Some(&row) {
                old.set_row_data(i, row);
            }
        }
    } else {
        g.set_perms(ModelRc::from(Rc::new(VecModel::from(rows))));
    }
}

fn select_role(c: &Controller, id: u64) {
    let found = {
        let guild = STATE.with(|s| s.borrow().guild);
        let s = lock(&c.store);
        let me = s.me().id;
        guild_of(&s, guild).and_then(|g| {
            let manage = perm::can_manage_role(g, me, id);
            Some((
                ops::role_view(g, id)?,
                manage,
                if manage { perm::grantable(g, me) } else { 0 },
                ops::move_role(g, me, id, true).is_some(),
                ops::move_role(g, me, id, false).is_some(),
                guild == id,
            ))
        })
    };
    let Some((role, manage, mask, up, down, everyone)) = found else {
        clear_selection(c);
        return;
    };
    let g = ops_of(c);
    g.set_selected(id.to_string().into());
    g.set_everyone(everyone);
    if everyone {
        g.set_tab(1);
    }
    g.set_locked(!manage);
    g.set_name(role.name.as_str().into());
    g.set_color(hex_of(role.color).into());
    g.set_hoist(role.hoist);
    g.set_mentionable(role.mentionable);
    g.set_can_up(up);
    g.set_can_down(down);
    g.set_can_delete(manage && !everyone && !role.managed);
    g.set_confirm_delete(false);
    g.set_dirty(false);
    let bits = role.permissions;
    let rows = perm_rows(None, mask, &|bit| (bits >> bit & 1) as i32);
    g.set_note(
        if !manage {
            t!(ABOVE)
        } else if rows.iter().any(|r| !r.header && r.locked) {
            t!(SOME_LOCKED)
        } else {
            ""
        }
        .into(),
    );
    set_perms(c, rows);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.mask = mask;
        s.draft = Some(Draft::Role {
            permissions: bits,
            old: role,
        });
    });
}

fn select_rule(c: &Controller, id: u64, channel: u64, kind: Option<ChannelKind>) {
    let g = ops_of(c);
    let (rule, saved, mask, name, ask) = STATE.with(|st| {
        let st = st.borrow();
        let s = lock(&c.store);
        let me = s.me().id;
        let saved = st.rules.iter().find(|r| r.id == id).copied();
        let rule = saved.unwrap_or(Rule::empty(id));
        let known = st.member.as_ref().filter(|m| m.0 == id);
        let guild = guild_of(&s, st.guild);
        let allowed = guild.is_some_and(|g| {
            if rule.member {
                known.is_some_and(|(_, info)| perm::outranks(g, me, id, &info.roles))
            } else {
                perm::can_manage_role(g, me, id)
            }
        });
        let mask = match guild {
            Some(g) if allowed => ops::overwrite_mask(g, channel, me),
            _ => 0,
        };
        let name = if rule.member {
            member_name(&s, channel, id, known)
        } else {
            guild
                .and_then(|g| ops::role_view(g, id))
                .map(|r| r.name)
                .unwrap_or_default()
        };
        let ask = (rule.member && known.is_none()).then_some(st.guild);
        (rule, saved.is_some(), mask, name, ask)
    });
    // Un miembro: sus roles dicen si está por debajo.
    if let Some(guild) = ask {
        c.command(UiCommand::Roles(RoleOp::Member { guild, user: id }));
    }
    g.set_selected(id.to_string().into());
    g.set_tab(1);
    g.set_name(name.into());
    g.set_locked(mask == 0);
    g.set_can_delete(saved && mask != 0);
    g.set_confirm_delete(false);
    g.set_dirty(false);
    let rows = perm_rows(Some(kind.unwrap_or(ChannelKind::Text)), mask, &|bit| {
        tri_number(Tri::of(rule.allow, rule.deny, bit))
    });
    g.set_note(
        if mask == 0 {
            if rule.member {
                t!(MEMBER_LOCKED)
            } else {
                t!(ABOVE)
            }
        } else if rows.iter().any(|r| !r.header && r.locked) {
            t!(SOME_LOCKED)
        } else {
            ""
        }
        .into(),
    );
    set_perms(c, rows);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.mask = mask;
        s.draft = Some(Draft::Rule {
            old: rule,
            new: rule,
        });
    });
}

/// "#rrggbb", o "" si el rol no tiene color.
fn hex_of(rgb: u32) -> String {
    if rgb == 0 {
        String::new()
    } else {
        prof::to_hex(rgb)
    }
}

/// El color elegido. Para Discord 0 es «sin color»: el negro va a #000001.
fn color_of(hex: &str) -> u32 {
    prof::parse_hex(hex).map_or(0, |c| c.max(1))
}

// ------------------------------------------------------------------ borrador

/// El rol como quedaría: lo cambiado respecto a `old`, sobre `fresh` (lo
/// que hay ahora en el Store: otra persona pudo editarlo entretanto).
pub fn rebase(old: &RoleView, edited: &RoleView, fresh: &RoleView) -> RoleView {
    let mut out = fresh.clone();
    if edited.name != old.name {
        out.name.clone_from(&edited.name);
    }
    if edited.color != old.color {
        out.color = edited.color;
    }
    if edited.hoist != old.hoist {
        out.hoist = edited.hoist;
    }
    if edited.mentionable != old.mentionable {
        out.mentionable = edited.mentionable;
    }
    let changed = edited.permissions ^ old.permissions;
    out.permissions = ops::merge(fresh.permissions, edited.permissions, changed);
    out
}

/// El rol del borrador con lo que hay en los campos.
fn edited_role(c: &Controller, old: &RoleView, permissions: u64) -> RoleView {
    let g = ops_of(c);
    let color = g.get_color();
    RoleView {
        name: ops::role_name(&g.get_name()).unwrap_or_default(),
        // El mismo texto no cuenta como cambio.
        color: if color.as_str() == hex_of(old.color) {
            old.color
        } else {
            color_of(&color)
        },
        hoist: g.get_hoist(),
        mentionable: g.get_mentionable(),
        permissions,
        ..old.clone()
    }
}

fn refresh_dirty(c: &Controller) {
    let dirty = STATE.with(|s| {
        let s = s.borrow();
        match &s.draft {
            Some(Draft::Role { old, permissions }) => {
                ops::edit_role(s.guild, old, &edited_role(c, old, *permissions), s.mask).is_some()
            }
            Some(Draft::Rule { old, new }) => old != new,
            None => false,
        }
    });
    let g = ops_of(c);
    g.set_dirty(dirty);
    g.set_error("".into());
}

fn set_perm(c: &Controller, arg: &str) {
    let Some((bit, state)) = arg
        .split_once(':')
        .and_then(|(b, s)| Some((b.parse::<u8>().ok()?, s.parse::<i32>().ok()?)))
        .filter(|(b, _)| *b < 64)
    else {
        return;
    };
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.mask >> bit & 1 == 0 {
            return false;
        }
        match &mut s.draft {
            Some(Draft::Role { permissions, .. }) => {
                *permissions = ops::merge(
                    *permissions,
                    if state == 1 { u64::MAX } else { 0 },
                    1 << bit,
                );
            }
            Some(Draft::Rule { new, .. }) => {
                let tri = match state {
                    1 => Tri::Allow,
                    2 => Tri::Deny,
                    _ => Tri::Inherit,
                };
                tri.set(&mut new.allow, &mut new.deny, bit);
            }
            None => return false,
        }
        true
    });
    if !changed {
        return;
    }
    let rows = ops_of(c).get_perms();
    for i in 0..rows.row_count() {
        if let Some(mut row) = rows.row_data(i)
            && !row.header
            && row.bit == i32::from(bit)
        {
            row.state = state;
            rows.set_row_data(i, row);
        }
    }
    refresh_dirty(c);
}

// ------------------------------------------------------------------ acciones

fn send(c: &Controller, op: RoleOp) {
    let g = ops_of(c);
    g.set_error("".into());
    g.set_busy(true);
    if !c.command(UiCommand::Roles(op)) {
        g.set_busy(false);
    }
}

fn action(c: &Controller, what: &str, arg: &str) {
    let g = ops_of(c);
    let selected: Option<u64> = g.get_selected().parse().ok();
    // Nada se pierde sin querer: con cambios a medias no se sale ni se
    // cambia de rol.
    if matches!(what, "close" | "select" | "create" | "pick") && (g.get_dirty() || g.get_busy()) {
        if !g.get_busy() {
            g.set_error(t!(UNSAVED).into());
        }
        return;
    }
    let guild = STATE.with(|s| s.borrow().guild);
    match what {
        "close" => {
            if g.get_confirm_delete() {
                g.set_confirm_delete(false);
            } else {
                close(c);
            }
        }
        "select" => {
            if let Ok(id) = arg.parse() {
                g.set_error("".into());
                if g.get_picking() {
                    g.set_picking(false);
                    fill_list(c);
                }
                select(c, id);
            }
        }
        "pick" => {
            g.set_picking(!g.get_picking());
            fill_list(c);
        }
        "create" => send(
            c,
            RoleOp::Create {
                guild,
                name: t!("Nuevo rol").into(),
            },
        ),
        "edited" => refresh_dirty(c),
        "perm" => set_perm(c, arg),
        "discard" => {
            g.set_error("".into());
            if let Some(id) = selected {
                select(c, id);
            }
        }
        "save" => save(c),
        "delete" => {
            let channel = STATE.with(|s| s.borrow().channel);
            match (selected, channel) {
                (Some(role), None) if g.get_can_delete() => {
                    send(c, RoleOp::Delete { guild, role });
                }
                (Some(id), Some((channel, _))) if g.get_can_delete() => send(
                    c,
                    RoleOp::Rule {
                        channel,
                        id,
                        req: Box::new(ops::delete_rule(channel, id)),
                    },
                ),
                _ => {}
            }
        }
        "up" | "down" => {
            let positions = selected.and_then(|role| {
                let s = lock(&c.store);
                let me = s.me().id;
                ops::move_role(guild_of(&s, guild)?, me, role, what == "up")
            });
            match positions {
                Some(positions) => send(c, RoleOp::Move { guild, positions }),
                None => g.set_error(t!(CANNOT_MOVE).into()),
            }
        }
        _ => {}
    }
}

fn save(c: &Controller) {
    let g = ops_of(c);
    let op = STATE.with(|st| {
        let st = st.borrow();
        let s = lock(&c.store);
        let me = s.me().id;
        let guild = guild_of(&s, st.guild);
        match &st.draft {
            Some(Draft::Role { old, permissions }) => {
                let edited = edited_role(c, old, *permissions);
                if edited.name.is_empty() {
                    return Err(t!(BAD_NAME));
                }
                // Los permisos del momento, no los de al abrir.
                let fresh = guild
                    .filter(|g| perm::can_manage_role(g, me, old.id))
                    .and_then(|g| Some((ops::role_view(g, old.id)?, perm::grantable(g, me))));
                let Some((fresh, mask)) = fresh else {
                    return Err(t!(ABOVE));
                };
                Ok(
                    ops::edit_role(st.guild, &fresh, &rebase(old, &edited, &fresh), mask).map(
                        |req| RoleOp::Edit {
                            guild: st.guild,
                            role: old.id,
                            req: Box::new(req),
                        },
                    ),
                )
            }
            Some(Draft::Rule { old, new }) => {
                let Some((channel, _)) = st.channel else {
                    return Ok(None);
                };
                let mask = st.mask & guild.map_or(0, |g| ops::overwrite_mask(g, channel, me));
                if mask == 0 {
                    return Err(if old.member {
                        t!(MEMBER_LOCKED)
                    } else {
                        t!(ABOVE)
                    });
                }
                Ok(Some(RoleOp::Rule {
                    channel,
                    id: old.id,
                    req: Box::new(ops::put_rule(channel, old, new, mask)),
                }))
            }
            None => Ok(None),
        }
    });
    match op {
        Ok(Some(op)) => send(c, op),
        // Ya estaba así (alguien hizo el mismo cambio).
        Ok(None) => action(c, "discard", ""),
        Err(text) => g.set_error(text.into()),
    }
}

// ---------------------------------------------------------------- respuestas

pub(super) fn failed(c: &Controller, text: &str) {
    let g = ops_of(c);
    if g.get_open() && g.get_busy() {
        g.set_error(text.into());
    }
    g.set_busy(false);
}

pub(super) fn done(c: &Controller, what: RoleDone) {
    let g = ops_of(c);
    g.set_busy(false);
    if !g.get_open() {
        return;
    }
    let (guild, channel) = STATE.with(|s| {
        let s = s.borrow();
        (s.guild, s.channel.map(|c| c.0))
    });
    match what {
        RoleDone::Created { guild: on, role } if on == guild && channel.is_none() => {
            fill_list(c);
            g.set_tab(0);
            select(c, role);
        }
        RoleDone::Edited { guild: on, role } if on == guild && channel.is_none() => {
            fill_list(c);
            select(c, role);
        }
        RoleDone::Deleted { guild: on, .. } if on == guild && channel.is_none() => {
            clear_selection(c);
            fill_list(c);
        }
        RoleDone::Moved(on) if on == guild && channel.is_none() => {
            fill_list(c);
            refresh_moves(c);
        }
        RoleDone::Rule { channel: on, id } if Some(on) == channel => {
            // Borrada o guardada: sin esperar al CHANNEL_UPDATE.
            let deleting = g.get_confirm_delete();
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                let saved = match &s.draft {
                    Some(Draft::Rule { new, .. }) if new.id == id && !deleting => Some(*new),
                    _ => None,
                };
                match (s.rules.iter().position(|r| r.id == id), saved) {
                    (Some(at), Some(rule)) => s.rules[at] = rule,
                    (None, Some(rule)) => s.rules.push(rule),
                    // @everyone siempre está en la lista, sin nada puesto.
                    (Some(at), None) if id == guild => s.rules[at] = Rule::empty(id),
                    (Some(at), None) => {
                        s.rules.remove(at);
                    }
                    (None, None) => {}
                }
            });
            g.set_confirm_delete(false);
            fill_list(c);
            if deleting && id != guild {
                clear_selection(c);
            } else {
                select(c, id);
            }
        }
        _ => {}
    }
}

/// Subir y bajar según el sitio nuevo, sin tocar el borrador.
fn refresh_moves(c: &Controller) {
    let g = ops_of(c);
    let Ok(id) = g.get_selected().parse::<u64>() else {
        return;
    };
    let guild = STATE.with(|s| s.borrow().guild);
    let s = lock(&c.store);
    let me = s.me().id;
    if let Some(guild) = guild_of(&s, guild) {
        g.set_can_up(ops::move_role(guild, me, id, true).is_some());
        g.set_can_down(ops::move_role(guild, me, id, false).is_some());
    }
}

/// Los roles de un miembro con regla en el canal: ya se sabe si está por
/// debajo.
pub(super) fn member_arrived(c: &Controller, guild: u64, user: u64, info: Option<&MemberInfo>) {
    let g = ops_of(c);
    let (Some(info), true) = (info, g.get_open()) else {
        return;
    };
    let ours = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let ours = s.guild == guild && s.channel.is_some();
        if ours {
            s.member = Some((user, info.clone()));
        }
        ours
    });
    if ours && !g.get_picking() {
        fill_list(c);
        if g.get_selected().as_str() == user.to_string() && !g.get_dirty() {
            select(c, user);
        }
    }
}

/// Cambió el servidor del editor (roles, reglas o nuestros permisos): se
/// vuelve a leer, salvo el borrador con cambios.
pub(super) fn store_changed(c: &Controller, u: &UiUpdate) {
    let g = ops_of(c);
    if !g.get_open() {
        return;
    }
    let guild = STATE.with(|s| s.borrow().guild);
    let gone = match u {
        UiUpdate::Channels(id) if *id == guild => false,
        UiUpdate::Guilds | UiUpdate::Ready => {
            !lock(&c.store).guilds().iter().any(|x| x.id == guild)
        }
        _ => return,
    };
    if gone {
        close(c);
        return;
    }
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        let Some((channel, _)) = st.channel else {
            return;
        };
        let s = lock(&c.store);
        let now = guild_of(&s, st.guild)
            .and_then(|g| ops::channel_rules(g, channel))
            .unwrap_or_default();
        if now != st.seen {
            st.rules.clone_from(&now);
            st.seen = now;
        }
    });
    fill_list(c);
    if !g.get_dirty()
        && !g.get_busy()
        && !g.get_confirm_delete()
        && let Ok(id) = g.get_selected().parse()
    {
        select(c, id);
    }
}

/// Acciones de la app falsa (capturas sin clics).
#[allow(dead_code)] // solo la app falsa
#[derive(Debug, Clone, Copy)]
pub enum RolesScript {
    /// Roles del servidor.
    Server(u64),
    /// Permisos de un canal (servidor, canal).
    Channel(u64, u64),
    /// Acción del editor.
    Action(&'static str, &'static str),
    /// Pestaña (0 aspecto, 1 permisos).
    Tab(i32),
    /// Escribe el nombre y el color del rol.
    Fill(&'static str, &'static str),
}

#[allow(dead_code)] // solo la app falsa
pub fn roles_script(script: RolesScript) {
    let Some(c) = super::current() else {
        return;
    };
    let g = ops_of(&c);
    match script {
        RolesScript::Server(guild) => menu_action(&c, Target::Guild(guild), 30),
        RolesScript::Channel(guild, ch) => menu_action(&c, Target::Channel(Some(guild), ch), 31),
        RolesScript::Action("ask-delete", _) => g.set_confirm_delete(true),
        RolesScript::Action(what, arg) => action(&c, what, arg),
        RolesScript::Tab(tab) => g.set_tab(tab),
        RolesScript::Fill(name, color) => {
            g.set_name(name.into());
            g.set_color(color.into());
            action(&c, "edited", "");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, value::to_raw_value};

    /// Servidor 2 (dueño 9); yo, el 1, con el rol 3 (ver, invitar y
    /// gestionar roles). Canal 10 con reglas y 11 sin ellas conocidas.
    fn store(mine: &[&str]) -> Store {
        let ready = json!({
            "user": {"id": "1", "username": "ana"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{
                "id": "2", "name": "Casa", "properties": {"owner_id": "9"},
                "roles": [
                    {"id": "2", "name": "@everyone", "permissions": "1024", "position": 0},
                    {"id": "3", "name": "Mod", "permissions": "268435457", "position": 2},
                    {"id": "4", "name": "Vip", "permissions": "0", "position": 1, "color": 255}
                ],
                "channels": [
                    {"id": "10", "type": 0, "name": "general", "permission_overwrites": []},
                    {"id": "11", "type": 0, "name": "otro"}
                ]
            }],
            "merged_members": [[{"user_id": "1", "roles": mine}]]
        });
        let mut s = Store::new();
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        s
    }

    #[test]
    fn menu_offers_roles_only_with_the_permission() {
        let s = store(&["3"]);
        assert_eq!(menu_rights(&s, Target::Guild(2)), (true, false));
        assert_eq!(menu_rights(&s, Target::Channel(Some(2), 10)), (false, true));
        // Reglas desconocidas: no se editan a ciegas.
        assert_eq!(
            menu_rights(&s, Target::Channel(Some(2), 11)),
            (false, false)
        );
        assert_eq!(menu_rights(&s, Target::Channel(None, 10)), (false, false));
        let s = store(&["4"]);
        assert_eq!(menu_rights(&s, Target::Guild(2)), (false, false));
        assert_eq!(
            menu_rights(&s, Target::Channel(Some(2), 10)),
            (false, false)
        );
    }

    #[test]
    fn roles_at_or_above_mine_are_read_only() {
        let s = store(&["3"]);
        let rows = role_rows(&s.guilds()[0], 1);
        let seen: Vec<(&str, bool)> = rows.iter().map(|r| (r.name.as_str(), r.locked)).collect();
        assert_eq!(seen, [("Mod", true), ("Vip", false), ("@everyone", false)]);
    }

    #[test]
    fn permission_rows_lock_what_i_do_not_have() {
        let mask = perm::CREATE_INSTANT_INVITE;
        let rows = perm_rows(None, mask, &|bit| i32::from(bit == 3));
        assert!(rows[0].header);
        let free: Vec<&str> = rows
            .iter()
            .filter(|r| !r.header && !r.locked)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(free, ["Crear invitaciones"]);
        assert!(rows.iter().any(|r| r.bit == 3 && r.state == 1 && r.locked));
        // En un canal de texto no salen los de voz ni su grupo vacío.
        let rows = perm_rows(Some(ChannelKind::Text), u64::MAX, &|_| 0);
        assert!(!rows.iter().any(|r| r.name == "Canales de voz"));
        assert!(rows.iter().any(|r| r.name == "Gestionar permisos"));
        assert!(!rows.iter().any(|r| !r.header && r.bit == 3));
        // Ninguna cabecera se queda sola.
        assert!(rows.windows(2).all(|w| !(w[0].header && w[1].header)));
    }

    #[test]
    fn rebase_keeps_what_others_changed_meanwhile() {
        let old = RoleView {
            id: 4,
            name: "Vip".into(),
            color: 1,
            hoist: false,
            mentionable: false,
            managed: false,
            permissions: 0b0011,
        };
        let edited = RoleView {
            name: "Élite".into(),
            permissions: 0b0110,
            ..old.clone()
        };
        let fresh = RoleView {
            hoist: true,
            color: 7,
            permissions: 0b1011,
            ..old.clone()
        };
        let out = rebase(&old, &edited, &fresh);
        assert_eq!(
            (out.name.as_str(), out.hoist, out.color),
            ("Élite", true, 7)
        );
        assert_eq!(out.permissions, 0b1110);
    }

    #[test]
    fn black_is_a_colour_and_empty_is_none() {
        assert_eq!(color_of(""), 0);
        assert_eq!(color_of("#000000"), 1);
        assert_eq!(color_of("#5865f2"), 0x58_65f2);
        assert_eq!(hex_of(0), "");
    }
}
