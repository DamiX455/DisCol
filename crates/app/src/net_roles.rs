//! Moderación y editor de roles en el hilo de red: cada `RoleOp` es una
//! petición REST con el limitador de siempre y una `RoleReply`. Los roles
//! que devuelve Discord se aplican al Store como si llegaran por el
//! gateway (el evento real los repite sin duplicar nada).

use std::sync::Mutex;

use dl_core::guild_roles as ops;
use dl_core::rest::Request;
use dl_core::store::Store;
use serde_json::{Value, json};

use super::servers::{apply, failure};
use super::{Emit, NetError, Rest};
use crate::bridge::{RoleDone, RoleOp, RoleReply, UiUpdate};

/// Cabecera del motivo que guarda el registro de auditoría.
pub(super) const REASON_HEADER: &str = "X-Audit-Log-Reason";

// Como model::snowflake, Discord admite enteros y cadenas decimales.
// El gateway invalida la caché completa si faltan estos campos en un rol.
fn valid_role(role: &Value) -> Option<u64> {
    let number = |v: &Value| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok());
    number(&role["permissions"])?;
    number(&role["id"]).filter(|&id| id != 0)
}

fn kept_role(store: &Mutex<Store>, emit: Emit<'_>, guild: u64, kind: &str, role: &Value) {
    let event = json!({ "guild_id": guild.to_string(), "role": role });
    apply(store, emit, kind, event.to_string().as_bytes());
}

pub(super) async fn run(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    op: RoleOp,
) -> Result<(), NetError> {
    let (req, reason, what, done): (Request, Option<String>, &str, RoleDone) = match op {
        RoleOp::Member { guild, user } => {
            let reply = match rest.call(&ops::get_member(guild, user)).await {
                Ok(body) => ops::parse_member(&body),
                Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
                Err(_) => None,
            };
            emit(UiUpdate::Roles(RoleReply::Member {
                guild,
                user,
                info: reply.map(Box::new),
            }));
            return Ok(());
        }
        RoleOp::Kick {
            guild,
            user,
            reason,
        } => (
            ops::kick(guild, user),
            reason,
            t!("No se pudo expulsar"),
            RoleDone::Kicked,
        ),
        RoleOp::Ban {
            guild,
            user,
            delete_seconds,
            reason,
        } => (
            ops::ban(guild, user, delete_seconds),
            reason,
            t!("No se pudo banear"),
            RoleDone::Banned,
        ),
        RoleOp::Timeout {
            guild,
            user,
            until_ms,
            reason,
        } => (
            ops::timeout(guild, user, until_ms),
            reason,
            if until_ms.is_some() {
                t!("No se pudo aislar")
            } else {
                t!("No se pudo quitar el aislamiento")
            },
            RoleDone::Timeout(until_ms),
        ),
        RoleOp::Assign {
            guild,
            user,
            role,
            give,
        } => (
            ops::assign_role(guild, user, role, give),
            None,
            t!("No se pudo cambiar el rol"),
            RoleDone::Assigned { role, give },
        ),
        RoleOp::Create { guild, name } => (
            ops::create_role(guild, &name),
            None,
            t!("No se pudo crear el rol"),
            RoleDone::Created { guild, role: 0 },
        ),
        RoleOp::Edit { guild, role, req } => (
            *req,
            None,
            t!("No se pudo guardar el rol"),
            RoleDone::Edited { guild, role },
        ),
        RoleOp::Delete { guild, role } => (
            ops::delete_role(guild, role),
            None,
            t!("No se pudo borrar el rol"),
            RoleDone::Deleted { guild, role },
        ),
        RoleOp::Move { guild, positions } => (
            ops::set_positions(guild, &positions),
            None,
            t!("No se pudieron ordenar los roles"),
            RoleDone::Moved(guild),
        ),
        RoleOp::Rule { channel, id, req } => (
            *req,
            None,
            t!("No se pudieron guardar los permisos"),
            RoleDone::Rule { channel, id },
        ),
    };
    let reply = match rest.call_reasoned(&req, reason.as_deref()).await {
        Ok(body) => finished(store, emit, done, &body),
        Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
        Err(e) => RoleReply::Failed(failure(what, e)),
    };
    emit(UiUpdate::Roles(reply));
    Ok(())
}

/// Lleva al Store lo que cambió antes de avisar a la interfaz.
fn finished(store: &Mutex<Store>, emit: Emit<'_>, done: RoleDone, body: &[u8]) -> RoleReply {
    let json = || serde_json::from_slice::<Value>(body).ok();
    match done {
        RoleDone::Created { guild, .. } => {
            let id = json().and_then(|role| {
                let id = valid_role(&role)?;
                kept_role(store, emit, guild, "GUILD_ROLE_CREATE", &role);
                Some(id)
            });
            match id {
                Some(role) => RoleReply::Done(RoleDone::Created { guild, role }),
                None => RoleReply::Failed(failure(
                    t!("No se pudo crear el rol"),
                    NetError::BadResponse,
                )),
            }
        }
        RoleDone::Edited { guild, role } => {
            let Some(value) = json().filter(|v| valid_role(v) == Some(role)) else {
                return RoleReply::Failed(failure(
                    t!("No se pudo guardar el rol"),
                    NetError::BadResponse,
                ));
            };
            kept_role(store, emit, guild, "GUILD_ROLE_UPDATE", &value);
            RoleReply::Done(done)
        }
        RoleDone::Moved(guild) => {
            let positions = json().and_then(|v| {
                v.as_array()?
                    .iter()
                    .map(|r| Some((valid_role(r)?, i32::try_from(r["position"].as_u64()?).ok()?)))
                    .collect::<Option<Vec<_>>>()
            });
            let Some(positions) = positions else {
                return RoleReply::Failed(failure(
                    t!("No se pudieron ordenar los roles"),
                    NetError::BadResponse,
                ));
            };
            let changed = super::lock(store).set_role_positions(guild, &positions);
            if changed {
                emit(UiUpdate::Channels(guild));
            }
            RoleReply::Done(done)
        }
        RoleDone::Deleted { guild, role } => {
            let gone = json!({ "guild_id": guild.to_string(), "role_id": role.to_string() });
            apply(
                store,
                emit,
                "GUILD_ROLE_DELETE",
                gone.to_string().as_bytes(),
            );
            RoleReply::Done(done)
        }
        done => RoleReply::Done(done),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    fn fixture() -> Mutex<Store> {
        let s = Mutex::new(Store::new());
        apply(&s,&|_|{},"GUILD_CREATE",br#"{"id":"1","roles":[{"id":"1","permissions":"0"},{"id":"2","permissions":"8","name":"mod","position":1},{"id":"3","permissions":"0","position":2}]}"#);
        assert_eq!(s.lock().unwrap().role_name(1, 2), Some("mod"));
        s
    }
    #[test]
    fn astra2_invalid_role_preserves_permissions() {
        let s = fixture();
        let reply = finished(
            &s,
            &|_| {},
            RoleDone::Created { guild: 1, role: 0 },
            br#"{"id":"4","permissions":"oops"}"#,
        );
        assert_eq!(s.lock().unwrap().role_name(1, 2), Some("mod"));
        assert!(matches!(reply, RoleReply::Failed(_)));
        let reply = finished(
            &s,
            &|_| {},
            RoleDone::Created { guild: 1, role: 0 },
            br#"{"id":"4","permissions":"0","name":"ok"}"#,
        );
        assert!(matches!(
            reply,
            RoleReply::Done(RoleDone::Created { role: 4, .. })
        ));
        assert_eq!(s.lock().unwrap().role_name(1, 4), Some("ok"));
    }
    #[test]
    fn astra2_one_update_for_changed_positions() {
        let s = fixture();
        let count = Cell::new(0);
        let emit = |_| count.set(count.get() + 1);
        let body=br#"[{"id":"1","permissions":"0","position":0},{"id":"2","permissions":"8","position":2},{"id":"3","permissions":"0","position":1}]"#;
        finished(&s, &emit, RoleDone::Moved(1), body);
        assert_eq!(count.get(), 1);
        finished(&s, &emit, RoleDone::Moved(1), body);
        assert_eq!(count.get(), 1);
        let s = s.lock().unwrap();
        assert_eq!(s.role_meta(1, 2).unwrap().position, 2);
        assert_eq!(s.role_meta(1, 3).unwrap().position, 1);
        assert_eq!(s.role_name(1, 2), Some("mod"));
    }
}
