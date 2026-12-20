//! Crear y gestionar servidores en el hilo de red: cada `ServerOp` es una
//! petición REST con el limitador de siempre y una `ServerReply`. Lo que
//! Discord devuelve (servidor, canal) se aplica al Store como si llegara
//! por el gateway, para que la interfaz no espere al GUILD_CREATE; el
//! evento real lo vuelve a aplicar después sin duplicar nada.

use std::sync::Mutex;

use dl_core::guild_ops as ops;
use dl_core::invite_card;
use dl_core::store::Store;
use serde_json::value::RawValue;

use super::{Emit, NetError, Rest, lock, to_update};
use crate::bridge::{ServerOp, ServerReply, UiUpdate};

/// Texto del error para el diálogo y el aviso.
pub(super) fn failure(what: &str, e: NetError) -> String {
    let reason = match e {
        NetError::Forbidden => t!("no tienes permiso para hacerlo en este servidor.").to_owned(),
        NetError::NotFound => t!("ya no existe.").to_owned(),
        e => e.reason(),
    };
    format!("{what}: {reason}")
}

/// Aplica `body` al Store como el evento `kind` del gateway.
pub(super) fn apply(store: &Mutex<Store>, emit: Emit<'_>, kind: &str, body: &[u8]) {
    let Ok(raw) = serde_json::from_slice::<Box<RawValue>>(body) else {
        return;
    };
    // La respuesta REST puede ser parcial. Comprobar e insertar bajo el
    // mismo bloqueo para no pisar un GUILD_CREATE del gateway.
    let created = if kind == "GUILD_CREATE" {
        let Some(id) = ops::created_id(body) else {
            return;
        };
        Some(id)
    } else {
        None
    };
    let update = {
        let mut s = lock(store);
        if created.is_some_and(|id| s.guilds().iter().any(|g| g.id == id)) {
            return;
        }
        match s.apply_dispatch(kind, &raw) {
            Ok(Some(change)) => to_update(change, &raw, &s),
            _ => None,
        }
    };
    if let Some(u) = update {
        emit(u);
    }
}

pub(super) async fn run(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    op: ServerOp,
) -> Result<(), NetError> {
    let reply = match op {
        ServerOp::Admin { seq, guild, op } => {
            return super::admin::run(rest, store, emit, seq, guild, *op).await;
        }
        ServerOp::Create { name, icon } => {
            match rest
                .call_detailed(&ops::create_guild(&name, icon.as_deref()))
                .await
            {
                Ok(body) => {
                    apply(store, emit, "GUILD_CREATE", &body);
                    match ops::created_id(&body) {
                        Some(id) => ServerReply::Created(id),
                        None => ServerReply::Failed(failure(
                            t!("No se pudo crear el servidor"),
                            NetError::BadResponse,
                        )),
                    }
                }
                Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
                Err(e) => ServerReply::Failed(failure(t!("No se pudo crear el servidor"), e)),
            }
        }
        ServerOp::Preview(code) => match rest.call(&ops::get_invite(&code)).await {
            Ok(body) => ServerReply::Preview(ops::parse_invite(&body).map(Box::new)),
            Err(NetError::NotFound) => ServerReply::Preview(None),
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            Err(e) => ServerReply::Failed(failure(t!("No se pudo leer la invitación"), e)),
        },
        ServerOp::Card(link) => {
            let card = match rest.call(&invite_card::request(&link)).await {
                Ok(body) => Ok(invite_card::parse(&body).map(Box::new)),
                Err(NetError::NotFound) => Ok(None),
                Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
                Err(_) => Err(()),
            };
            ServerReply::Card { link, card }
        }
        ServerOp::Join(code) => match rest.call_detailed(&ops::accept_invite(&code)).await {
            Ok(body) => ServerReply::Joined(ops::joined_guild(&body)),
            Err(NetError::Captcha) => ServerReply::Captcha(code),
            Err(NetError::NotFound) => {
                ServerReply::Failed(t!("La invitación no es válida o caducó.").to_owned())
            }
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            Err(e) => ServerReply::Failed(failure(t!("No se pudo entrar al servidor"), e)),
        },
        ServerOp::Channel {
            guild,
            name,
            kind,
            parent,
        } => {
            let req = ops::create_channel(guild, &name, kind, parent);
            match rest.call_detailed(&req).await {
                Ok(body) => {
                    apply(store, emit, "CHANNEL_CREATE", &body);
                    ServerReply::ChannelCreated {
                        guild,
                        channel: ops::created_id(&body),
                    }
                }
                Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
                Err(e) => ServerReply::Failed(failure(
                    match kind {
                        ops::NewChannel::Category => t!("No se pudo crear la categoría"),
                        _ => t!("No se pudo crear el canal"),
                    },
                    e,
                )),
            }
        }
        ServerOp::Edit { guild, name, icon } => {
            match ops::edit_guild(guild, name.as_deref(), &icon) {
                // Nada que cambiar.
                None => ServerReply::Edited(guild),
                Some(req) => match rest.call_detailed(&req).await {
                    Ok(body) => {
                        apply(store, emit, "GUILD_UPDATE", &body);
                        ServerReply::Edited(guild)
                    }
                    Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
                    Err(e) => ServerReply::Failed(failure(t!("No se pudo guardar el servidor"), e)),
                },
            }
        }
        ServerOp::Invite(channel) => match rest.call_detailed(&ops::create_invite(channel)).await {
            Ok(body) => match ops::created_invite(&body) {
                Some(code) => ServerReply::InviteLink(ops::invite_url(&code)),
                None => ServerReply::Failed(failure(
                    t!("No se pudo crear la invitación"),
                    NetError::BadResponse,
                )),
            },
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            Err(e) => ServerReply::Failed(failure(t!("No se pudo crear la invitación"), e)),
        },
        ServerOp::Leave(guild) => match rest.call(&ops::leave_guild(guild)).await {
            Ok(_) => {
                let gone = format!(r#"{{"id":"{guild}"}}"#);
                apply(store, emit, "GUILD_DELETE", gone.as_bytes());
                ServerReply::Left(guild)
            }
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            Err(e) => ServerReply::Failed(failure(t!("No se pudo salir del servidor"), e)),
        },
    };
    emit(UiUpdate::Server(reply));
    Ok(())
}

#[test]
fn astra2_late_rest_keeps_gateway_channels_and_threads() {
    let store = Mutex::new(Store::new());
    let raw = RawValue::from_string(r#"{"id":"2","channels":[{"id":"10","type":0}],"threads":[{"id":"20","type":11,"parent_id":"10"}]}"#.into()).unwrap();
    lock(&store).apply_dispatch("GUILD_CREATE", &raw).unwrap();
    assert!(lock(&store).thread(20).is_some());
    apply(
        &store,
        &|_| {},
        "GUILD_CREATE",
        br#"{"id":"2","name":"late"}"#,
    );
    let s = lock(&store);
    assert_eq!(s.guilds()[0].channels.len(), 1);
    assert!(s.thread(20).is_some());
}
