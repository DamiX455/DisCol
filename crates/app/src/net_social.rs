//! Amigos, grupos de MD y bandeja en el hilo de red: cada `SocialOp` es una
//! petición REST con el limitador de siempre y una `SocialReply`. Lo hecho
//! se aplica al Store como si llegara por el gateway, para no esperar al
//! evento (que lo repite sin duplicar nada).

use std::sync::Mutex;

use dl_core::rest::Request;
use dl_core::social_ops as ops;
use dl_core::store::Store;
use serde_json::json;

use super::servers::apply;
use super::{Emit, NetError, Rest};
use crate::bridge::{SocialOp, SocialReply, UiUpdate};

fn failure(what: &str, e: NetError) -> String {
    let reason = match e {
        NetError::Forbidden => t!("Discord no te deja hacerlo.").to_owned(),
        NetError::Discord(text) => ops::friend_reason(&text).map_or(text, str::to_owned),
        e => e.reason(),
    };
    format!("{what}: {reason}")
}

/// Evento del gateway equivalente a lo que acaba de aceptar Discord.
type Echo = Option<(&'static str, serde_json::Value)>;

pub(super) async fn run(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    op: SocialOp,
) -> Result<(), NetError> {
    let relation = |user: u64, kind: u8| {
        Some((
            "RELATIONSHIP_UPDATE",
            json!({ "id": user.to_string(), "type": kind }),
        ))
    };
    let (req, what, echo, done): (Request, &str, Echo, SocialReply) = match op {
        SocialOp::AddFriend { name, tag } => (
            ops::add_friend(&name, tag),
            t!("No se pudo enviar la solicitud"),
            None,
            SocialReply::Asked(name),
        ),
        // Aceptar: si no había solicitud suya, Discord manda la nuestra y
        // el evento dirá cuál de las dos cosas fue.
        SocialOp::Befriend { user, accept } => (
            ops::befriend(user),
            if accept {
                t!("No se pudo aceptar la solicitud")
            } else {
                t!("No se pudo enviar la solicitud")
            },
            relation(user, 1).filter(|_| accept),
            SocialReply::Done,
        ),
        SocialOp::Block(user) => (
            ops::block(user),
            t!("No se pudo bloquear"),
            relation(user, 2),
            SocialReply::Done,
        ),
        SocialOp::Remove(user) => (
            ops::remove_relation(user),
            t!("No se pudo completar"),
            Some((
                "RELATIONSHIP_REMOVE",
                json!({ "id": user.to_string(), "type": 0 }),
            )),
            SocialReply::Done,
        ),
        SocialOp::Nick { user, nick } => {
            let nick = nick.trim().to_owned();
            (
                ops::friend_nick(user, &nick),
                t!("No se pudo cambiar el apodo"),
                Some((
                    "RELATIONSHIP_UPDATE",
                    json!({ "id": user.to_string(), "nickname": nick }),
                )),
                SocialReply::Done,
            )
        }
        SocialOp::CreateGroup(people) => {
            let r = match rest.call_detailed(&ops::create_group(&people)).await {
                Ok(body) => {
                    apply(store, emit, "CHANNEL_CREATE", &body);
                    match dl_core::guild_ops::created_id(&body) {
                        Some(id) => SocialReply::GroupCreated(id),
                        None => SocialReply::Failed(failure(
                            t!("No se pudo crear el grupo"),
                            NetError::BadResponse,
                        )),
                    }
                }
                Err(e) => refused(t!("No se pudo crear el grupo"), e)?,
            };
            emit(UiUpdate::Social(r));
            return Ok(());
        }
        SocialOp::AddPeople { channel, people } => {
            for (i, user) in people.iter().enumerate() {
                if let Err(e) = rest
                    .call_detailed(&ops::add_recipient(channel, *user))
                    .await
                {
                    let what = if i == 0 {
                        t!("No se pudo añadir").to_owned()
                    } else {
                        tf!("Se añadieron {} de {}", i, people.len())
                    };
                    let r = refused(&what, e)?;
                    emit(UiUpdate::Social(r));
                    return Ok(());
                }
            }
            emit(UiUpdate::Social(SocialReply::Done));
            return Ok(());
        }
        SocialOp::RemovePerson { channel, user } => (
            ops::remove_recipient(channel, user),
            t!("No se pudo quitar del grupo"),
            Some((
                "CHANNEL_RECIPIENT_REMOVE",
                json!({
                    "channel_id": channel.to_string(),
                    "user": { "id": user.to_string() },
                }),
            )),
            SocialReply::Done,
        ),
        SocialOp::EditGroup {
            channel,
            name,
            icon,
        } => {
            let Some(req) = ops::edit_group(channel, name.as_deref(), &icon) else {
                emit(UiUpdate::Social(SocialReply::Done));
                return Ok(());
            };
            return edited(rest, store, emit, &req, t!("No se pudo guardar el grupo")).await;
        }
        SocialOp::Transfer { channel, owner } => {
            let req = ops::transfer_group(channel, owner);
            return edited(
                rest,
                store,
                emit,
                &req,
                t!("No se pudo transferir el grupo"),
            )
            .await;
        }
        SocialOp::Leave { channel, silent } => (
            ops::leave_group(channel, silent),
            t!("No se pudo salir del grupo"),
            Some(("CHANNEL_DELETE", json!({ "id": channel.to_string() }))),
            SocialReply::Left(channel),
        ),
        SocialOp::Mentions {
            seq,
            filter,
            before,
        } => {
            let r = inbox(rest, &ops::mentions(filter, before), ops::MENTIONS_PAGE).await?;
            emit(UiUpdate::Social(SocialReply::Mentions {
                seq,
                page: r.map_err(|e| failure(t!("No se pudieron cargar las menciones"), e)),
            }));
            return Ok(());
        }
        SocialOp::Preview { seq, channel } => {
            let r = inbox(rest, &ops::preview(channel), ops::PREVIEW_MESSAGES).await?;
            emit(UiUpdate::Social(SocialReply::Preview {
                seq,
                channel,
                messages: r.map(|p| p.messages).unwrap_or_default(),
            }));
            return Ok(());
        }
        SocialOp::DropMention(message) => (
            ops::remove_mention(message),
            t!("No se pudo quitar la mención"),
            None,
            SocialReply::MentionDropped(message),
        ),
    };
    let reply = match rest.call_detailed(&req).await {
        Ok(_) => {
            if let Some((kind, data)) = echo {
                apply(store, emit, kind, data.to_string().as_bytes());
            }
            done
        }
        Err(e) => refused(what, e)?,
    };
    emit(UiUpdate::Social(reply));
    Ok(())
}

/// La respuesta a un fallo. Solo una sesión caducada sube (cierra sesión).
fn refused(what: &str, e: NetError) -> Result<SocialReply, NetError> {
    match e {
        NetError::Unauthorized => Err(NetError::Unauthorized),
        NetError::Captcha => Ok(SocialReply::Captcha),
        e => Ok(SocialReply::Failed(failure(what, e))),
    }
}

/// PATCH de un grupo: la respuesta es el canal entero.
async fn edited(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    req: &Request,
    what: &str,
) -> Result<(), NetError> {
    let reply = match rest.call_detailed(req).await {
        Ok(body) => {
            apply(store, emit, "CHANNEL_UPDATE", &body);
            SocialReply::Done
        }
        Err(e) => refused(what, e)?,
    };
    emit(UiUpdate::Social(reply));
    Ok(())
}

async fn inbox(
    rest: &mut Rest,
    req: &Request,
    page: usize,
) -> Result<Result<ops::InboxPage, NetError>, NetError> {
    match rest.call(req).await {
        Ok(body) => Ok(ops::parse_inbox(&body, page).ok_or(NetError::BadResponse)),
        Err(NetError::Unauthorized) => Err(NetError::Unauthorized),
        Err(e) => Ok(Err(e)),
    }
}
