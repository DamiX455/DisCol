//! Ajustes de un servidor en el hilo de red: cada `AdminOp` es una o más
//! peticiones REST con el limitador de siempre y una sola respuesta
//! (`ServerReply::Admin`) con el `seq` de quien la pidió. Aquí no se guarda
//! nada: las listas viven solo mientras su página está abierta.

use std::sync::Mutex;

use dl_core::audit_log::{self, Target};
use dl_core::rest::Request;
use dl_core::store::Store;
use dl_core::{automod, guild_profile, guild_settings as gs};
use serde_json::Value;

use super::servers::{apply, failure};
use super::{Emit, NetError, Rest, lock};
use crate::bridge::{AdminOp, AdminReply, ServerReply, UiUpdate};

#[path = "guild_security.rs"]
mod security;

/// Error con su causa para la interfaz, o la sesión caducada.
enum Stop {
    Session,
    Text(String),
}

/// Lo que se intentaba, para el texto del error.
fn what(op: &AdminOp) -> &'static str {
    match op {
        AdminOp::Security | AdminOp::ActivateRaid(_) | AdminOp::RestoreRaid => {
            t!("No se pudo completar la operación de seguridad")
        }
        AdminOp::Welcome => t!("No se pudo leer la bienvenida. Puede estar desactivada"),
        AdminOp::Counts => t!("No se pudieron leer los recuentos"),
        AdminOp::CreateEmoji(_) => t!("No se pudo crear el emoji"),
        AdminOp::DeleteEmoji(_) => t!("No se pudo eliminar el emoji"),
        AdminOp::RenameEmoji(_) => t!("No se pudo cambiar el nombre del emoji"),
        AdminOp::Info => t!("No se pudieron leer los ajustes"),
        AdminOp::SaveInfo(_) => t!("No se pudo guardar el servidor"),
        AdminOp::Bans(_) => t!("No se pudieron leer los baneos"),
        AdminOp::Unban(_) => t!("No se pudo desbanear"),
        AdminOp::Invites => t!("No se pudieron leer las invitaciones"),
        AdminOp::Revoke(_) => t!("No se pudo revocar la invitación"),
        AdminOp::Rules => t!("No se pudieron leer las reglas"),
        AdminOp::SaveRule(_) | AdminOp::ToggleRule(..) => t!("No se pudo guardar la regla"),
        AdminOp::DeleteRule(_) => t!("No se pudo borrar la regla"),
        AdminOp::Audit(_) => t!("No se pudo leer el registro de auditoría"),
        AdminOp::Profile => t!("No se pudo leer tu perfil en el servidor"),
        AdminOp::SaveProfile { .. } => t!("No se pudo guardar tu perfil"),
    }
}

struct Call<'a> {
    rest: &'a mut Rest,
    what: &'static str,
}

impl Call<'_> {
    async fn send(&mut self, req: &Request) -> Result<Vec<u8>, Stop> {
        match self.rest.call_detailed(req).await {
            Ok(body) => Ok(body),
            Err(NetError::Unauthorized) => Err(Stop::Session),
            Err(e) => Err(Stop::Text(failure(self.what, e))),
        }
    }

    fn read<T>(&self, v: Option<T>) -> Result<T, Stop> {
        v.ok_or_else(|| Stop::Text(failure(self.what, NetError::BadResponse)))
    }
}

pub(super) async fn run(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    seq: u64,
    guild: u64,
    op: AdminOp,
) -> Result<(), NetError> {
    let mut call = Call {
        rest,
        what: what(&op),
    };
    let result = match answer(&mut call, store, emit, guild, op).await {
        Ok(reply) => Ok(reply),
        Err(Stop::Text(text)) => Err(text),
        Err(Stop::Session) => return Err(NetError::Unauthorized),
    };
    emit(UiUpdate::Server(ServerReply::Admin { seq, result }));
    Ok(())
}

async fn answer(
    call: &mut Call<'_>,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    guild: u64,
    op: AdminOp,
) -> Result<AdminReply, Stop> {
    Ok(match op {
        AdminOp::Security | AdminOp::ActivateRaid(_) | AdminOp::RestoreRaid => {
            security::run(call, store, guild, op).await?
        }
        AdminOp::Welcome => {
            let body = call.send(&gs::get_welcome(guild)).await?;
            AdminReply::Welcome(call.read(gs::parse_welcome(&body))?)
        }
        AdminOp::Counts => {
            let body = call.send(&gs::get_counts(guild)).await?;
            let (total, online) = call.read(gs::parse_counts(&body, guild))?;
            AdminReply::Counts(total, online)
        }
        AdminOp::CreateEmoji(req) => {
            let body = call.send(&req).await?;
            let (id, name) = call.read(gs::parse_created_emoji(&body))?;
            AdminReply::EmojiCreated(id, name)
        }
        AdminOp::DeleteEmoji(id) => {
            call.send(&gs::delete_emoji(guild, id)).await?;
            AdminReply::Done
        }
        AdminOp::RenameEmoji(req) => {
            call.send(&req).await?;
            AdminReply::EmojiRenamed
        }
        AdminOp::Info => {
            let body = call.send(&gs::get_guild(guild)).await?;
            AdminReply::Info(Box::new(call.read(gs::parse_guild(&body))?))
        }
        AdminOp::SaveInfo(req) => {
            let body = call.send(&req).await?;
            apply(store, emit, "GUILD_UPDATE", &body);
            AdminReply::Info(Box::new(call.read(gs::parse_guild(&body))?))
        }
        AdminOp::Bans(after) => {
            let body = call.send(&gs::get_bans(guild, after)).await?;
            AdminReply::Bans(call.read(gs::parse_bans(&body))?)
        }
        AdminOp::Unban(user) => {
            call.send(&gs::unban(guild, user)).await?;
            AdminReply::Done
        }
        AdminOp::Invites => {
            let body = call.send(&gs::get_invites(guild)).await?;
            AdminReply::Invites(call.read(gs::parse_invites(&body))?)
        }
        AdminOp::Revoke(code) => {
            let req = call.read(gs::revoke_invite(&code))?;
            call.send(&req).await?;
            AdminReply::Done
        }
        AdminOp::Rules => {
            let body = call.send(&automod::get_rules(guild)).await?;
            AdminReply::Rules(call.read(automod::parse_rules(&body))?)
        }
        AdminOp::SaveRule(req) => {
            let body = call.send(&req).await?;
            AdminReply::Rule(Box::new(call.read(automod::parse_rule(&body))?))
        }
        AdminOp::ToggleRule(rule, on) => {
            let body = call.send(&automod::toggle_rule(guild, rule, on)).await?;
            AdminReply::Rule(Box::new(call.read(automod::parse_rule(&body))?))
        }
        AdminOp::DeleteRule(rule) => {
            call.send(&automod::delete_rule(guild, rule)).await?;
            AdminReply::Done
        }
        AdminOp::Audit(query) => {
            let body = call.send(&audit_log::get_page(guild, query)).await?;
            let page = audit_page(store, guild, &body);
            AdminReply::Audit(call.read(page)?)
        }
        AdminOp::Profile => profile(call, store, guild).await?,
        AdminOp::SaveProfile { member, profile: p } => {
            let saved_member = member.is_some();
            if let Some(req) = member {
                let body = call.send(&req).await?;
                apply_member(store, emit, guild, &body);
            }
            if let Some(req) = p {
                call.send(&req).await.map_err(|e| match e {
                    Stop::Text(t) if saved_member => {
                        Stop::Text(tf!("El apodo y el avatar se guardaron; lo demás no. {}", t))
                    }
                    e => e,
                })?;
            }
            // Los hashes nuevos de las imágenes solo los sabe Discord.
            match profile(call, store, guild).await {
                Err(Stop::Text(_)) => AdminReply::Done,
                r => r?,
            }
        }
    })
}

async fn profile(
    call: &mut Call<'_>,
    store: &Mutex<Store>,
    guild: u64,
) -> Result<AdminReply, Stop> {
    let me = lock(store).me().id;
    let body = call.send(&guild_profile::get(guild, me)).await?;
    Ok(AdminReply::Profile(Box::new(
        call.read(guild_profile::parse(&body))?,
    )))
}

/// Nuestro miembro nuevo al Store, como si llegara su evento.
fn apply_member(store: &Mutex<Store>, emit: Emit<'_>, guild: u64, body: &[u8]) {
    let Ok(Value::Object(mut m)) = serde_json::from_slice(body) else {
        return;
    };
    // Sin la lista de roles el Store creería que ya no se conocen.
    if !m.contains_key("roles") || !m.contains_key("user") {
        return;
    }
    m.insert("guild_id".into(), guild.to_string().into());
    let event = Value::Object(m).to_string();
    apply(store, emit, "GUILD_MEMBER_UPDATE", event.as_bytes());
}

fn audit_page(store: &Mutex<Store>, guild: u64, body: &[u8]) -> Option<audit_log::Page> {
    audit_log::parse_page(body, &|kind, id| match kind {
        Target::Channel => lock(store).channel_ref(id).map(|c| c.name.to_owned()),
        Target::Role => lock(store).role_name(guild, id).map(str::to_owned),
        _ => None,
    })
}

#[test]
fn astra2_audit_without_lookups_does_not_lock() {
    let store = Mutex::new(Store::new());
    std::thread::scope(|scope| {
        let guard = lock(&store);
        let (tx, rx) = std::sync::mpsc::channel();
        let s = &store;
        scope.spawn(move || {
            let _ = tx.send(audit_page(s, 1, br#"{"audit_log_entries":[]}"#).is_some());
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(guard);
        assert_eq!(result, Ok(true));
    });
}
