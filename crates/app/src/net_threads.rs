//! Hilos, foros, búsqueda de mensajes y salto a un mensaje lejano en el
//! hilo de red. Los listados y resultados van a la interfaz en su
//! respuesta: al Store solo llega lo que el gateway habría traído (el hilo
//! creado, unirse, salir, archivar) y la página del mensaje al que se salta.

use std::sync::Mutex;

use dl_core::search;
use dl_core::store::{self, Store};
use dl_core::threads;
use serde_json::{Value, json};

use super::servers::{apply, failure};
use super::{Emit, NetError, QUEUE_DROPPED, Rest, lock, next_nonce, open_channel, rest};
use crate::bridge::{NewThread, SearchOp, SearchReply, ThreadOp, ThreadReply, UiUpdate};

/// Respuesta a una orden que no cupo en la cola.
pub(super) fn dropped(op: &ThreadOp) -> ThreadReply {
    let text = t!(QUEUE_DROPPED).to_owned();
    match op {
        ThreadOp::List { seq, .. } => ThreadReply::List {
            seq: *seq,
            result: Err(text),
        },
        ThreadOp::Forum(forum) => ThreadReply::Forum {
            forum: *forum,
            info: None,
        },
        ThreadOp::Create(_) => ThreadReply::CreateFailed(text),
        _ => ThreadReply::Failed(text),
    }
}

pub(super) fn search_dropped(op: &SearchOp) -> SearchReply {
    match op {
        SearchOp::Run { seq, .. } => SearchReply::Results {
            seq: *seq,
            result: Err(t!(QUEUE_DROPPED).into()),
        },
        SearchOp::Context { message, .. } => SearchReply::Context {
            message: *message,
            lines: None,
        },
    }
}

/// El hilo que devolvió Discord, como si llegara por el gateway.
fn thread_event(
    store: &Mutex<Store>,
    emit: Emit<'_>,
    kind: &str,
    guild: u64,
    body: &[u8],
    joined: bool,
) {
    let Ok(Value::Object(mut thread)) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    thread.insert("guild_id".into(), json!(guild.to_string()));
    if joined {
        thread.entry("member").or_insert_with(|| json!({}));
    }
    apply(
        store,
        emit,
        kind,
        Value::Object(thread).to_string().as_bytes(),
    );
}

fn guild_of(store: &Mutex<Store>, channel: u64) -> u64 {
    lock(store).channel_owner(channel).unwrap_or(0)
}

async fn forum_list(
    rest: &mut Rest,
    guild: u64,
    q: &threads::Query,
) -> Result<threads::Answer<threads::Page>, NetError> {
    let active = if q.archived != Some(true) {
        Some(rest.call_detailed(&threads::active_threads(guild)).await?)
    } else {
        None
    };
    let archived = if q.archived != Some(false) {
        Some(
            rest.call_detailed(&threads::archived_posts(q.channel))
                .await?,
        )
    } else {
        None
    };
    threads::forum_page(q, active.as_deref(), archived.as_deref()).ok_or(NetError::BadResponse)
}

pub(super) async fn run(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    op: ThreadOp,
) -> Result<(), NetError> {
    let reply = match op {
        ThreadOp::List { seq, query } => {
            let forum = lock(store)
                .channel_ref(query.channel)
                .filter(|c| c.kind == dl_core::model::ChannelKind::Forum)
                .and_then(|c| c.guild);
            let result = if let Some(guild) = forum {
                forum_list(rest, guild, &query).await
            } else {
                rest.call_detailed(&threads::search(&query))
                    .await
                    .and_then(|body| threads::parse_page(&body).ok_or(NetError::BadResponse))
            };
            if matches!(result, Err(NetError::Unauthorized)) {
                return Err(NetError::Unauthorized);
            }
            ThreadReply::List {
                seq,
                result: result.map_err(|e| failure(t!("No se pudo cargar la lista"), e)),
            }
        }
        ThreadOp::Forum(forum) => match rest.call(&threads::get_channel(forum)).await {
            Ok(body) => ThreadReply::Forum {
                forum,
                info: threads::parse_forum(&body).map(Box::new),
            },
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            Err(_) => ThreadReply::Forum { forum, info: None },
        },
        ThreadOp::Find(thread) => match rest.call(&threads::get_channel(thread)).await {
            Ok(body) => match threads::parse_card(&body) {
                Some(card) => ThreadReply::Found(Box::new(card)),
                None => ThreadReply::Failed(failure(
                    t!("No se pudo abrir el hilo"),
                    NetError::BadResponse,
                )),
            },
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            Err(e) => ThreadReply::Failed(failure(t!("No se pudo abrir el hilo"), e)),
        },
        ThreadOp::Create(new) => return create(rest, store, emit, *new).await,
        ThreadOp::Join(thread) => {
            let me = lock(store).me().id;
            let event = json!({"added_members": [{"user_id": me.to_string()}]});
            member(rest, store, emit, thread, &threads::join(thread), event).await?
        }
        ThreadOp::Leave(thread) => {
            let me = lock(store).me().id;
            let event = json!({"removed_member_ids": [me.to_string()]});
            member(rest, store, emit, thread, &threads::leave(thread), event).await?
        }
        ThreadOp::State {
            thread,
            archived,
            locked,
        } => {
            let guild = guild_of(store, thread);
            let req = threads::set_state(thread, archived, locked);
            match rest.call_detailed(&req).await {
                Ok(body) => {
                    thread_event(store, emit, "THREAD_UPDATE", guild, &body, false);
                    ThreadReply::Done
                }
                Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
                Err(e) => ThreadReply::Failed(failure(t!("No se pudo cambiar el hilo"), e)),
            }
        }
    };
    emit(UiUpdate::Threads(reply));
    Ok(())
}

/// Unirse o salir: el 204 no trae nada, así que el cambio se arma aquí.
async fn member(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    thread: u64,
    req: &rest::Request,
    mut event: Value,
) -> Result<ThreadReply, NetError> {
    let guild = guild_of(store, thread);
    Ok(match rest.call_detailed(req).await {
        Ok(_) => {
            event["id"] = json!(thread.to_string());
            event["guild_id"] = json!(guild.to_string());
            apply(
                store,
                emit,
                "THREAD_MEMBERS_UPDATE",
                event.to_string().as_bytes(),
            );
            ThreadReply::Done
        }
        Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
        Err(e) => ThreadReply::Failed(failure(t!("No se pudo cambiar el hilo"), e)),
    })
}

async fn create(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    new: NewThread,
) -> Result<(), NetError> {
    let guild = guild_of(store, new.channel);
    let what = if new.post {
        t!("No se pudo publicar")
    } else {
        t!("No se pudo crear el hilo")
    };
    let req = if new.post {
        threads::create_post(new.channel, &new.name, &new.content, &new.tags, new.after)
    } else if let Some(message) = new.message {
        threads::create_from_message(new.channel, message, &new.name, new.after)
    } else {
        threads::create(new.channel, &new.name, new.kind, new.after)
    };
    let failed = |e: NetError| {
        emit(UiUpdate::Threads(ThreadReply::CreateFailed(failure(
            what, e,
        ))));
    };
    let body = match rest.call_detailed(&req).await {
        Ok(body) => body,
        Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
        Err(e) => {
            failed(e);
            return Ok(());
        }
    };
    let Some(card) = threads::parse_card(&body) else {
        failed(NetError::BadResponse);
        return Ok(());
    };
    thread_event(store, emit, "THREAD_CREATE", guild, &body, true);
    // Un hilo suelto nace vacío: su primer mensaje va aparte.
    let mut first_failed = false;
    if !new.post
        && !new.content.trim().is_empty()
        && let Ok(req) = rest::send_message(card.id, &new.content, None, next_nonce(&mut 0))
    {
        match rest.call(&req).await {
            Ok(_) => {}
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            Err(_) => first_failed = true,
        }
    }
    emit(UiUpdate::Threads(ThreadReply::Created {
        thread: card.id,
        first_failed,
    }));
    Ok(())
}

pub(super) async fn search(rest: &mut Rest, emit: Emit<'_>, op: SearchOp) -> Result<(), NetError> {
    let reply = match op {
        SearchOp::Run { seq, query } => {
            let Some(req) = search::request(&query) else {
                return Ok(());
            };
            let result = match rest.call_detailed(&req).await {
                Ok(body) => search::parse(&body).ok_or(NetError::BadResponse),
                Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
                Err(e) => Err(e),
            };
            SearchReply::Results {
                seq,
                result: result.map_err(|e| failure(t!("No se pudo buscar"), e)),
            }
        }
        SearchOp::Context { channel, message } => {
            let lines = match rest.call(&search::around(channel, message, 5)).await {
                Ok(body) => search::parse_context(&body),
                Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
                Err(_) => None,
            };
            SearchReply::Context { message, lines }
        }
    };
    emit(UiUpdate::Search(reply));
    Ok(())
}

/// Una página desde la marca original, aunque al abrir ya se haya enviado el acuse.
pub(super) async fn jump_unread(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    channel: u64,
    after: u64,
) -> Result<(), NetError> {
    let (epoch, me) = {
        let s = lock(store);
        (s.epoch(), s.me().id)
    };
    let body = rest.call(&rest::get_messages_after(channel, after)).await?;
    let page = store::parse_messages(&body, me).map_err(|_| NetError::BadResponse)?;
    let target = {
        let mut s = lock(store);
        if s.epoch() != epoch || !s.channel_visible(channel) {
            return Ok(());
        }
        if !page.is_empty() {
            s.insert_around(channel, page);
        }
        s.messages(channel)
            .iter()
            .find(|m| m.id > after && m.author.id != me)
            .map(|m| m.id)
    };
    emit(UiUpdate::Messages(channel));
    if let Some(message) = target {
        emit(UiUpdate::Jumped {
            channel,
            message,
            found: true,
        });
    } else {
        emit(UiUpdate::Error(
            t!("No se encontró un mensaje sin leer en esa página.").into(),
        ));
    }
    Ok(())
}

/// Abre `channel` en la página que rodea a `message`, esté o no cargado.
/// Si no se puede, queda el canal abierto como siempre.
pub(super) async fn jump(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    channel: u64,
    message: u64,
) -> Result<(), NetError> {
    let here = |s: &Store| s.messages(channel).iter().any(|m| m.id == message);
    let (mut found, epoch) = {
        let mut s = lock(store);
        s.open_channel(channel);
        (here(&s), s.epoch())
    };
    if !found {
        let page = match rest.call(&search::around(channel, message, 50)).await {
            Ok(body) => {
                let me = lock(store).me().id;
                store::parse_messages(&body, me).ok()
            }
            Err(e @ (NetError::Unauthorized | NetError::Forbidden)) => return Err(e),
            Err(_) => None,
        };
        if let Some(page) = page.filter(|p| !p.is_empty()) {
            let mut s = lock(store);
            if s.epoch() == epoch && s.channel_visible(channel) {
                s.insert_around(channel, page);
            }
            found = here(&s);
        } else {
            open_channel(rest, store, emit, channel).await?;
        }
    }
    emit(UiUpdate::Messages(channel));
    emit(UiUpdate::Jumped {
        channel,
        message,
        found,
    });
    Ok(())
}
