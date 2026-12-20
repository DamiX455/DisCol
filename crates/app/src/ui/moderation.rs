//! Moderar a alguien desde su menú (mensajes, lista de miembros y
//! llamada): roles, aislar, expulsar y banear. Solo se ofrece lo que el
//! usuario puede hacer en ese servidor; y solo se activa cuando se conocen
//! los roles de la otra persona y está por debajo.
//!
//! Memoria: lo que se sabe de la persona vive hasta el siguiente menú (o
//! hasta cerrar el diálogo); sin permisos no se pide nada a Discord.

use std::cell::RefCell;
use std::rc::Rc;

use dl_core::guild_roles::{self as ops, MemberInfo};
use dl_core::permissions as perm;
use dl_core::store::Store;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::{Controller, Selection, format_time, lock, now_ms, roles};
use crate::bridge::{RoleDone, RoleOp, RoleReply, UiCommand, UiUpdate};
use crate::{MemberRoleRow, ModOps};

const PAGE_CLOSED: i32 = 0;
const PAGE_KICK: i32 = 1;
const PAGE_BAN: i32 = 2;
const PAGE_TIMEOUT: i32 = 3;
const PAGE_ROLES: i32 = 4;
const PAGE_DONE: i32 = 5;

const NOT_ALLOWED: &str = "Ya no puedes hacerlo: cambiaron tus permisos o sus roles.";

/// Filas del menú: 0 no se ofrece, 1 apagada (aún no se sabe o está por
/// encima), 2 disponible.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Offers {
    pub roles: i32,
    pub timeout: i32,
    pub kick: i32,
    pub ban: i32,
}

impl Offers {
    fn any(self) -> bool {
        self != Offers::default()
    }
}

/// Qué ofrece el menú sobre `user`. `info`: sus roles, si ya se saben.
pub fn offers(s: &Store, guild: u64, user: u64, info: Option<&MemberInfo>) -> Offers {
    let me = s.me().id;
    let Some(g) = s.guilds().iter().find(|g| g.id == guild) else {
        return Offers::default();
    };
    let row = |needed: u64| {
        if user == me || !perm::has_guild(g, me, needed) {
            0
        } else if info.is_some_and(|i| perm::can_moderate(g, me, needed, user, &i.roles)) {
            2
        } else {
            1
        }
    };
    Offers {
        // Los propios roles también se pueden cambiar (los de debajo).
        roles: if perm::has_guild(g, me, perm::MANAGE_ROLES) {
            1 + i32::from(info.is_some())
        } else {
            0
        },
        timeout: row(perm::MODERATE_MEMBERS),
        kick: row(perm::KICK_MEMBERS),
        ban: row(perm::BAN_MEMBERS),
    }
}

#[derive(Default)]
struct State {
    guild: u64,
    user: u64,
    info: Option<MemberInfo>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn ops_of(c: &Controller) -> ModOps<'_> {
    c.window.global::<ModOps>()
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    STATE.with(|s| *s.borrow_mut() = State::default());
    let g = ctrl.window.global::<ModOps>();
    let weak = Rc::downgrade(ctrl);
    g.on_load(move |kind, id, name| {
        if let Some(c) = weak.upgrade() {
            load(&c, &kind, &id, &name);
        }
    });
    let weak = Rc::downgrade(ctrl);
    g.on_action(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            action(&c, &what, &arg);
        }
    });
}

/// Servidor y persona del menú. `None`: un MD o alguien que no se conoce.
fn target_of(c: &Controller, s: &Store, kind: &str, id: u64) -> Option<(u64, u64)> {
    match kind {
        "message" => {
            let ch = c.state.borrow().open?;
            let guild = s.channel_ref(ch)?.guild?;
            let m = s.messages(ch).iter().find(|m| m.id == id)?;
            Some((guild, m.author.id))
        }
        "voice" => {
            // El servidor donde está hablando; un MD no tiene.
            let guild = s.guilds().iter().find(|g| {
                g.channels
                    .iter()
                    .any(|ch| s.voice().in_channel(ch.id).any(|v| v.user == id))
            })?;
            Some((guild.id, id))
        }
        _ => match c.state.borrow().selection? {
            Selection::Guild(guild) => Some((guild, id)),
            Selection::Dms => None,
        },
    }
}

/// Se abrió el menú de alguien: filas según los permisos y, si hay alguna,
/// sus roles de ahora mismo.
fn load(c: &Controller, kind: &str, id: &str, name: &str) {
    super::social::user_menu(c, kind, id, name);
    let found = {
        let s = lock(&c.store);
        id.parse()
            .ok()
            .and_then(|id| target_of(c, &s, kind, id))
            .map(|(guild, user)| (guild, user, offers(&s, guild, user, None)))
    };
    let g = ops_of(c);
    g.set_name(if name.is_empty() { t!("Alguien") } else { name }.into());
    g.set_timed_out(false);
    let Some((guild, user, o)) = found else {
        STATE.with(|s| *s.borrow_mut() = State::default());
        show(c, Offers::default());
        return;
    };
    STATE.with(|s| {
        *s.borrow_mut() = State {
            guild,
            user,
            info: None,
        }
    });
    show(c, o);
    if o.any() {
        c.command(UiCommand::Roles(RoleOp::Member { guild, user }));
    }
}

fn show(c: &Controller, o: Offers) {
    let g = ops_of(c);
    g.set_row_roles(o.roles);
    g.set_row_timeout(o.timeout);
    g.set_row_kick(o.kick);
    g.set_row_ban(o.ban);
}

/// Lo que se puede hacer ahora mismo con la persona del menú.
fn current_offers(c: &Controller) -> Offers {
    STATE.with(|st| {
        let st = st.borrow();
        offers(&lock(&c.store), st.guild, st.user, st.info.as_ref())
    })
}

fn close(c: &Controller) {
    STATE.with(|s| *s.borrow_mut() = State::default());
    let g = ops_of(c);
    g.set_page(PAGE_CLOSED);
    g.set_busy(false);
    g.set_error("".into());
    g.set_reason("".into());
    g.set_detail("".into());
    g.set_choices(ModelRc::default());
    g.set_roles(ModelRc::default());
}

fn open_page(c: &Controller, page: i32) {
    let g = ops_of(c);
    let guild = STATE.with(|s| s.borrow().guild);
    let name = super::servers::guild_name_of(&lock(&c.store), guild);
    g.set_guild(name.into());
    g.set_error("".into());
    g.set_reason("".into());
    g.set_busy(false);
    let choices: Vec<SharedString> = match page {
        PAGE_BAN => ops::BAN_DELETE.iter().map(|d| t!(d.1).into()).collect(),
        PAGE_TIMEOUT => ops::TIMEOUTS.iter().map(|x| t!(x.1).into()).collect(),
        _ => Vec::new(),
    };
    g.set_choices(ModelRc::from(Rc::new(VecModel::from(choices))));
    g.set_choice(0);
    g.set_page(page);
}

fn send(c: &Controller, op: RoleOp) {
    let g = ops_of(c);
    g.set_error("".into());
    g.set_busy(true);
    if !c.command(UiCommand::Roles(op)) {
        g.set_busy(false);
    }
}

fn pick<T: Copy>(list: &[(T, &str)], i: i32) -> T {
    let i = usize::try_from(i).unwrap_or(0).min(list.len() - 1);
    list[i].0
}

fn action(c: &Controller, what: &str, arg: &str) {
    let g = ops_of(c);
    let (guild, user) = STATE.with(|s| {
        let s = s.borrow();
        (s.guild, s.user)
    });
    let can = current_offers(c);
    match what {
        "close" => close(c),
        "roles" if can.roles == 2 => {
            open_page(c, PAGE_ROLES);
            fill_roles(c);
        }
        "kick" if can.kick == 2 => open_page(c, PAGE_KICK),
        "ban" if can.ban == 2 => open_page(c, PAGE_BAN),
        "timeout" if can.timeout == 2 => {
            if g.get_timed_out() {
                send(
                    c,
                    RoleOp::Timeout {
                        guild,
                        user,
                        until_ms: None,
                        reason: None,
                    },
                );
            } else {
                open_page(c, PAGE_TIMEOUT);
            }
        }
        "confirm" => {
            let reason = ops::audit_reason(&g.get_reason());
            let choice = g.get_choice();
            let op = match g.get_page() {
                PAGE_KICK if can.kick == 2 => RoleOp::Kick {
                    guild,
                    user,
                    reason,
                },
                PAGE_BAN if can.ban == 2 => RoleOp::Ban {
                    guild,
                    user,
                    delete_seconds: pick(&ops::BAN_DELETE, choice),
                    reason,
                },
                PAGE_TIMEOUT if can.timeout == 2 => RoleOp::Timeout {
                    guild,
                    user,
                    until_ms: Some(now_ms() + pick(&ops::TIMEOUTS, choice) * 1000),
                    reason,
                },
                _ => {
                    g.set_error(t!(NOT_ALLOWED).into());
                    return;
                }
            };
            send(c, op);
        }
        "role" => {
            let Ok(role) = arg.parse::<u64>() else {
                return;
            };
            let allowed = {
                let s = lock(&c.store);
                let me = s.me().id;
                s.guilds()
                    .iter()
                    .find(|g| g.id == guild)
                    .is_some_and(|g| perm::can_assign_role(g, me, role))
            };
            let had = STATE.with(|s| {
                let s = s.borrow();
                s.info.as_ref().map(|i| i.roles.contains(&role))
            });
            match had {
                Some(had) if allowed => send(
                    c,
                    RoleOp::Assign {
                        guild,
                        user,
                        role,
                        give: !had,
                    },
                ),
                _ => g.set_error(t!(NOT_ALLOWED).into()),
            }
        }
        _ => {}
    }
}

/// Roles del servidor con los que tiene la persona marcados.
pub fn member_role_rows(s: &Store, guild: u64, has: &[u64]) -> Vec<MemberRoleRow> {
    let me = s.me().id;
    let Some(g) = s.guilds().iter().find(|g| g.id == guild) else {
        return Vec::new();
    };
    ops::role_order(g)
        .into_iter()
        .filter(|&r| r != guild)
        .filter_map(|r| {
            let v = ops::role_view(g, r)?;
            let (color, has_color) = roles::role_color(v.color);
            Some(MemberRoleRow {
                id: r.to_string().into(),
                name: v.name.into(),
                color,
                has_color,
                given: has.contains(&r),
                locked: !perm::can_assign_role(g, me, r),
            })
        })
        .collect()
}

fn fill_roles(c: &Controller) {
    let rows = STATE.with(|st| {
        let st = st.borrow();
        let has = st.info.as_ref().map_or(&[][..], |i| &i.roles);
        member_role_rows(&lock(&c.store), st.guild, has)
    });
    let g = ops_of(c);
    if rows.is_empty() {
        g.set_error(t!("Este servidor todavía no tiene roles.").into());
    }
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

/// «las 21:30» o «el 19/12/2026 08:00».
fn when(end: u64, now: u64, offset_min: i32) -> String {
    let t = format_time(end, now, offset_min, false);
    if t.contains('/') {
        format!("el {t}")
    } else {
        tf!("las {}", t)
    }
}

/// Llegó lo que se sabe de un miembro: si es el del menú, sus filas.
fn member_arrived(c: &Controller, guild: u64, user: u64, info: Option<&MemberInfo>) {
    let mine = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let mine = (s.guild, s.user) == (guild, user);
        if mine {
            s.info = info.cloned();
        }
        mine
    });
    if mine {
        ops_of(c).set_timed_out(info.is_some_and(|i| i.timed_out(now_ms())));
        show(c, current_offers(c));
    }
}

fn done(c: &Controller, what: RoleDone) {
    let g = ops_of(c);
    g.set_busy(false);
    if let RoleDone::Assigned { role, give } = what {
        STATE.with(|s| {
            if let Some(info) = &mut s.borrow_mut().info {
                info.roles.retain(|&r| r != role);
                if give {
                    info.roles.push(role);
                }
            }
        });
        if g.get_page() == PAGE_ROLES {
            fill_roles(c);
        }
        return;
    }
    let name = g.get_name();
    let text = match what {
        RoleDone::Kicked => tf!("Expulsaste a {}.", name),
        RoleDone::Banned => tf!("Baneaste a {}.", name),
        RoleDone::Timeout(Some(end)) => {
            tf!(
                "{} está en aislamiento hasta {}.",
                name,
                when(end, now_ms(), c.offset_min)
            )
        }
        RoleDone::Timeout(None) => tf!("Quitaste el aislamiento a {}.", name),
        _ => return,
    };
    open_page(c, PAGE_DONE);
    g.set_detail(text.into());
}

/// Atiende `UiUpdate::Roles`; lo del editor se lo pasa a `roles`.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    let UiUpdate::Roles(reply) = u else {
        roles::store_changed(c, u);
        return false;
    };
    match reply {
        RoleReply::Member { guild, user, info } => {
            member_arrived(c, *guild, *user, info.as_deref());
            roles::member_arrived(c, *guild, *user, info.as_deref());
        }
        RoleReply::Done(
            what @ (RoleDone::Kicked
            | RoleDone::Banned
            | RoleDone::Timeout(_)
            | RoleDone::Assigned { .. }),
        ) => done(c, *what),
        RoleReply::Done(what) => roles::done(c, *what),
        RoleReply::Failed(text) => {
            let g = ops_of(c);
            if g.get_busy() {
                g.set_busy(false);
                if g.get_page() == PAGE_CLOSED {
                    c.show_error(text);
                } else {
                    g.set_error(text.into());
                }
            } else {
                roles::failed(c, text);
            }
        }
    }
    true
}

/// Acciones de la app falsa (capturas sin clics).
#[allow(dead_code)] // solo la app falsa
#[derive(Debug, Clone, Copy)]
pub enum ModScript {
    /// Menú de una persona de la lista de miembros, en (x, y).
    Menu(u64, &'static str, f32, f32),
    /// Acción del menú o del diálogo.
    Action(&'static str, &'static str),
    /// Motivo y opción del diálogo abierto.
    Fill(&'static str, i32),
}

#[allow(dead_code)] // solo la app falsa
pub fn mod_script(script: ModScript) {
    let Some(c) = super::current() else {
        return;
    };
    let g = ops_of(&c);
    match script {
        ModScript::Menu(user, name, x, y) => {
            let id = user.to_string();
            load(&c, "member", &id, name);
            g.set_menu_id(id.into());
            g.set_menu_x(x);
            g.set_menu_y(y);
            g.set_menu_open(true);
        }
        ModScript::Action(what, arg) => {
            g.set_menu_open(false);
            action(&c, what, arg);
        }
        ModScript::Fill(reason, choice) => {
            g.set_reason(reason.into());
            g.set_choice(choice);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json, value::to_raw_value};

    /// Servidor 2 (dueño 9); yo, el 1, con `mine`. Rol 3 (pos 3, con
    /// `perms`), 4 (pos 2), 5 de un bot (pos 1).
    pub(crate) fn store(perms: u64, mine: &Value) -> Store {
        let ready = json!({
            "user": {"id": "1", "username": "ana"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{
                "id": "2", "name": "Casa", "properties": {"owner_id": "9"},
                "roles": [
                    {"id": "2", "name": "@everyone", "permissions": "1024", "position": 0},
                    {"id": "3", "name": "Mod", "permissions": perms.to_string(), "position": 3},
                    {"id": "4", "name": "Vip", "permissions": "0", "position": 2, "color": 255},
                    {"id": "5", "name": "Bot", "permissions": "0", "position": 1, "managed": true}
                ],
                "channels": []
            }],
            "merged_members": [[{"user_id": "1", "roles": mine}]]
        });
        let mut s = Store::new();
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        s
    }

    fn info(roles: &[u64]) -> MemberInfo {
        MemberInfo {
            name: "Rocky".into(),
            roles: roles.to_vec(),
            timeout_ms: None,
        }
    }

    #[test]
    fn rows_need_the_permission_and_then_the_hierarchy() {
        let s = store(
            perm::KICK_MEMBERS | perm::MODERATE_MEMBERS | perm::MANAGE_ROLES,
            &json!(["3"]),
        );
        // Aún sin sus roles: apagadas; banear no se ofrece.
        let o = offers(&s, 2, 8, None);
        assert_eq!((o.roles, o.timeout, o.kick, o.ban), (1, 1, 1, 0));
        let o = offers(&s, 2, 8, Some(&info(&[4])));
        assert_eq!((o.roles, o.timeout, o.kick, o.ban), (2, 2, 2, 0));
        // Otro moderador, o el dueño: solo ver sus roles.
        let o = offers(&s, 2, 8, Some(&info(&[3])));
        assert_eq!((o.roles, o.timeout, o.kick), (2, 1, 1));
        assert_eq!(offers(&s, 2, 9, Some(&info(&[]))).kick, 1);
        // Uno mismo: solo los roles.
        let o = offers(&s, 2, 1, Some(&info(&[3])));
        assert_eq!((o.roles, o.timeout, o.kick, o.ban), (2, 0, 0, 0));
        // Sin permisos (o en otro servidor), nada que pedir.
        assert!(!offers(&store(0, &json!(["3"])), 2, 8, None).any());
        assert!(!offers(&s, 404, 8, None).any());
    }

    #[test]
    fn member_roles_lock_what_cannot_be_given() {
        let s = store(perm::MANAGE_ROLES, &json!(["3"]));
        let rows = member_role_rows(&s, 2, &[4]);
        let seen: Vec<(&str, bool, bool)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.given, r.locked))
            .collect();
        assert_eq!(
            seen,
            [
                ("Mod", false, true),
                ("Vip", true, false),
                ("Bot", false, true)
            ]
        );
        assert!(rows[1].has_color && !rows[0].has_color);
    }

    #[test]
    fn choices_out_of_range_use_a_safe_one() {
        assert_eq!(pick(&ops::TIMEOUTS, 0), 60);
        assert_eq!(pick(&ops::TIMEOUTS, 5), 604_800);
        assert_eq!(pick(&ops::TIMEOUTS, -1), 60);
        assert_eq!(pick(&ops::BAN_DELETE, 99), 604_800);
    }
}
