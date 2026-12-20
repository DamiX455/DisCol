//! Prueba real de voz con la cuenta guardada:
//! entra unos segundos al primer canal de voz de un servidor
//! y sale. Imprime fases, opcodes y códigos de cierre; nunca el token, el
//! token de voz ni el id de sesión.
//!
//! `cargo test -p app voice_session::live -- --ignored --nocapture`

use std::time::{Duration, Instant};

use dl_core::gateway::protocol as gw;
use dl_voice::{E2ee, VoiceAction, VoiceSession};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use zeroize::Zeroizing;

/// Tiempo máximo dentro del canal antes de salir.
const STAY: Duration = Duration::from_secs(8);

fn big_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(256 * 1024 * 1024))
        .max_frame_size(Some(256 * 1024 * 1024))
}

fn id(v: &Value) -> Option<u64> {
    v.as_str()?.parse().ok()
}

#[test]
#[ignore = "entra de verdad en un canal de voz con la cuenta guardada"]
fn live() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(run());
}

async fn run() {
    crate::webid::init().await;
    let token = crate::token::load_checked()
        .ok()
        .flatten()
        .expect("no hay token guardado");
    let url = "wss://gateway.discord.gg/?v=9&encoding=json";
    let (mut gw_ws, _) = tokio_tungstenite::connect_async_with_config(
        crate::net::browser_request(url).unwrap(),
        Some(big_config()),
        true,
    )
    .await
    .expect("gateway");
    println!("gateway: conectado");
    let mut seq: Option<u64> = None;
    let mut me = 0u64;
    let mut candidates: Vec<(u64, u64)> = Vec::new();
    let mut owned = 0;
    let mut beat = tokio::time::interval(Duration::from_secs(40));
    // Hello, Identify, Ready.
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(30), gw_ws.next())
            .await
            .expect("gateway sin respuesta")
            .expect("gateway cerrado")
            .expect("gateway error");
        let WsMessage::Text(text) = msg else {
            if let WsMessage::Close(f) = msg {
                panic!(
                    "gateway cerró: {:?}",
                    f.map(|f| (u16::from(f.code), f.reason))
                );
            }
            continue;
        };
        let v: Value = serde_json::from_str(&text).unwrap();
        seq = v["s"].as_u64().or(seq);
        match v["op"].as_u64() {
            Some(10) => {
                let ms = v["d"]["heartbeat_interval"].as_u64().unwrap_or(40_000);
                beat = tokio::time::interval(Duration::from_millis(ms));
                beat.tick().await;
                let ident = gw::identify(token.expose(), dl_core::identity::current());
                gw_ws.send(WsMessage::text(ident)).await.unwrap();
                println!("gateway: HELLO, IDENTIFY enviado");
            }
            Some(0) if v["t"] == "READY" => {
                let d = &v["d"];
                me = id(&d["user"]["id"]).unwrap();
                for g in d["guilds"].as_array().into_iter().flatten() {
                    let Some(gid) = id(&g["id"]) else { continue };
                    let mut voice: Vec<(i64, u64)> = g["channels"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|c| c["type"] == 2)
                        .filter_map(|c| Some((c["position"].as_i64().unwrap_or(0), id(&c["id"])?)))
                        .collect();
                    voice.sort();
                    let owner = id(&g["owner_id"]).or_else(|| id(&g["properties"]["owner_id"]));
                    // El dueño siempre puede conectar: esos servidores primero.
                    if let Some(&(_, ch)) = voice.first() {
                        if owner == Some(me) {
                            candidates.insert(0, (gid, ch));
                            owned += 1;
                        } else {
                            candidates.push((gid, ch));
                        }
                    }
                }
                println!(
                    "gateway: READY, {} servidores con canal de voz",
                    candidates.len()
                );
            }
            Some(0) if v["t"] == "READY_SUPPLEMENTAL" => {
                println!("gateway: READY_SUPPLEMENTAL");
                break;
            }
            Some(9) => panic!("gateway: sesión inválida (op 9)"),
            _ => {}
        }
    }
    let (guild, channel) = *candidates.first().expect("ningún canal de voz");
    println!("voz: servidores propios: {owned}");
    println!(
        "voz: entrando a un canal de voz (guild …{})",
        guild % 10_000
    );
    let join = gw::voice_state_update_video(Some(guild), Some(channel), true, false, false);
    gw_ws.send(WsMessage::text(join)).await.unwrap();
    let mut session_id: Option<Zeroizing<String>> = None;
    let mut server: Option<(Zeroizing<String>, String)> = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while session_id.is_none() || server.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(Some(Ok(msg))) = tokio::time::timeout(left, gw_ws.next()).await else {
            println!("voz: sin VOICE_STATE/SERVER_UPDATE a tiempo");
            leave(&mut gw_ws, guild).await;
            return;
        };
        let WsMessage::Text(text) = msg else {
            println!("gateway: mensaje no textual {msg:?}");
            continue;
        };
        let v: Value = serde_json::from_str(&text).unwrap();
        seq = v["s"].as_u64().or(seq);
        println!("gateway <- op {} t={}", v["op"], v["t"]);
        match v["t"].as_str() {
            Some("VOICE_STATE_UPDATE") if id(&v["d"]["user_id"]) == Some(me) => {
                println!("gateway: VOICE_STATE_UPDATE propio");
                session_id = v["d"]["session_id"]
                    .as_str()
                    .map(|s| Zeroizing::new(s.to_owned()));
            }
            Some("VOICE_SERVER_UPDATE") => {
                let endpoint = v["d"]["endpoint"].as_str().unwrap_or_default().to_owned();
                // El host es público y no es secreto; el token sí.
                println!("gateway: VOICE_SERVER_UPDATE endpoint={endpoint:?}");
                let t = v["d"]["token"].as_str().unwrap_or_default().to_owned();
                server = Some((Zeroizing::new(t), endpoint));
            }
            _ => {}
        }
    }
    let (vtoken, endpoint) = server.unwrap();
    let session = VoiceSession::new(guild, me, session_id.unwrap(), vtoken, &endpoint);
    let Ok(mut session) = session else {
        println!("voz: endpoint rechazado por valid_endpoint: {endpoint:?}");
        leave(&mut gw_ws, guild).await;
        return;
    };
    let mut e2ee = E2ee::new(me, channel).unwrap();
    let voice_url = session.url().to_owned();
    let (mut vws, _) =
        tokio_tungstenite::connect_async_with_config(voice_url.as_str(), Some(big_config()), true)
            .await
            .expect("voz: no conecta");
    println!("voz: WebSocket abierto");
    let started = Instant::now();
    let mut udp: Option<tokio::net::UdpSocket> = None;
    let mut vbeat_armed = false;
    let vbeat = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(vbeat);
    let mut nonce = 1u64;
    loop {
        let left = STAY.saturating_sub(started.elapsed());
        if left.is_zero() {
            println!("voz: tiempo cumplido, salgo");
            break;
        }
        let mut actions = Vec::new();
        tokio::select! {
            m = vws.next() => match m {
                Some(Ok(WsMessage::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap_or_default();
                    let op = v["op"].as_u64().unwrap_or(999);
                    let extra = match op {
                        2 => format!(" modes={} ip_v4={}", v["d"]["modes"], v["d"]["ip"].as_str().is_some_and(|s| s.contains('.'))),
                        4 => format!(" mode={} dave={} codec={}", v["d"]["mode"], v["d"]["dave_protocol_version"], v["d"]["video_codec"]),
                        8 => format!(" interval={}", v["d"]["heartbeat_interval"]),
                        21 | 24 => format!(" d={}", v["d"]),
                        _ => String::new(),
                    };
                    println!("voz <- op {op}{extra}");
                    actions = session.on_text(&t);
                }
                Some(Ok(WsMessage::Binary(b))) => {
                    println!("voz <- binario op {} ({} bytes)", b.get(2).copied().unwrap_or(0), b.len());
                    actions = session.on_binary(&b);
                }
                Some(Ok(WsMessage::Close(f))) => {
                    let code = f.as_ref().map(|f| u16::from(f.code));
                    println!("voz: CIERRE código={code:?} motivo={:?}", f.map(|f| f.reason.to_string()));
                    actions = session.on_close(code);
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    println!("voz: error de transporte: {e}");
                    actions = session.on_close(None);
                }
                None => {
                    println!("voz: socket terminado sin cierre");
                    actions = session.on_close(None);
                }
            },
            () = &mut vbeat, if vbeat_armed => {
                vbeat_armed = false;
                nonce += 1;
                actions = session.on_heartbeat_due(nonce);
            }
            _ = beat.tick() => {
                gw_ws.send(WsMessage::text(gw::heartbeat(seq))).await.ok();
            }
            _ = gw_ws.next() => {}
            () = tokio::time::sleep(left) => {}
        }
        let mut queue: std::collections::VecDeque<_> = actions.into();
        let mut stop = false;
        while let Some(a) = queue.pop_front() {
            match a {
                VoiceAction::SendText(t) => {
                    let op = serde_json::from_str::<Value>(&t)
                        .ok()
                        .and_then(|v| v["op"].as_u64());
                    println!("voz -> op {op:?}");
                    vws.send(WsMessage::text(t)).await.ok();
                }
                VoiceAction::SendBinary(b) => {
                    println!("voz -> binario op {} ({} bytes)", b[0], b.len());
                    vws.send(WsMessage::binary(b)).await.ok();
                }
                VoiceAction::Ready { ssrc, ip, port, .. } => {
                    println!("voz: READY ssrc ok, descubriendo IP por UDP");
                    match super::discover(ip, port, ssrc, &session).await {
                        Some((sock, addr, p)) => {
                            udp = Some(sock);
                            println!("voz: IP externa descubierta");
                            queue.extend(session.select_protocol(addr, p));
                        }
                        None => {
                            println!("voz: FALLÓ el descubrimiento de IP");
                            stop = true;
                        }
                    }
                }
                VoiceAction::SessionDescription {
                    mode, dave_version, ..
                } => {
                    println!("voz: SESSION_DESCRIPTION modo={mode} dave={dave_version}");
                    queue.extend(e2ee.on_session_description(dave_version));
                }
                VoiceAction::Dave(ev) => {
                    println!("voz: DAVE {ev:?}");
                    queue.extend(e2ee.handle(ev));
                    println!("voz: DAVE activo={}", e2ee.is_e2ee_active());
                }
                VoiceAction::Fatal(r) => {
                    println!("voz: FATAL {r:?}");
                    stop = true;
                }
                other @ (VoiceAction::Resume | VoiceAction::Reconnect) => {
                    println!("voz: {other:?}");
                    stop = true;
                }
                other => println!("voz: {other:?}"),
            }
        }
        if !vbeat_armed && let Some(i) = session.heartbeat_interval() {
            vbeat.as_mut().reset(tokio::time::Instant::now() + i);
            vbeat_armed = true;
        }
        if stop {
            break;
        }
    }
    drop(udp);
    vws.close(None).await.ok();
    leave(&mut gw_ws, guild).await;
    println!("DAVE activo al salir: {}", e2ee.is_e2ee_active());
}

async fn leave<S>(gw_ws: &mut S, guild: u64)
where
    S: SinkExt<WsMessage> + Unpin,
{
    let out = gw::voice_state_update_video(Some(guild), None, false, false, false);
    let _ = gw_ws.send(WsMessage::text(out)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = gw_ws.close().await;
    println!("gateway: op 4 de salida enviado");
}
