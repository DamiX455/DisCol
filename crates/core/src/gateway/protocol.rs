//! Tramas JSON del gateway de Discord.

use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_json::value::RawValue;
use zeroize::Zeroizing;

use crate::identity::{CAPABILITIES, Identity};

/// Fuera de este rango se rechaza HELLO antes de programar un temporizador.
pub(super) const HEARTBEAT_MS: std::ops::RangeInclusive<u64> = 1_000..=600_000;
pub(crate) const MAX_MEMBER_IDS: usize = 100;
pub(crate) const MAX_SEARCH_MEMBERS: usize = 25;

/// Evento recibido del gateway. `data` de un dispatch sigue sin deserializar
/// y apunta a los bytes de entrada.
pub enum GatewayEvent<'a> {
    Hello {
        heartbeat_interval: u64,
    },
    Dispatch {
        seq: u64,
        kind: &'a str,
        data: &'a RawValue,
    },
    HeartbeatAck,
    Heartbeat,
    Reconnect,
    InvalidSession {
        resumable: bool,
    },
}

impl std::fmt::Debug for GatewayEvent<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dispatch { kind, data, .. } => f
                .debug_struct("Dispatch")
                .field("kind", kind)
                .field("bytes", &data.get().len())
                .finish(),
            Self::Hello { .. } => f.write_str("Hello"),
            Self::HeartbeatAck => f.write_str("HeartbeatAck"),
            Self::Heartbeat => f.write_str("Heartbeat"),
            Self::Reconnect => f.write_str("Reconnect"),
            Self::InvalidSession { .. } => f.write_str("InvalidSession"),
        }
    }
}

#[derive(Debug)]
pub enum ProtoError {
    Json { line: usize, column: usize },
    UnknownOp(u64),
    Missing(&'static str),
    InvalidHeartbeatInterval,
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json { line, column } => {
                write!(
                    f,
                    "json del gateway inválido en línea {line}, columna {column}"
                )
            }
            Self::UnknownOp(n) => write!(f, "opcode desconocido: {n}"),
            Self::Missing(campo) => write!(f, "falta el campo `{campo}`"),
            Self::InvalidHeartbeatInterval => f.write_str("intervalo de latido fuera de rango"),
        }
    }
}

impl std::error::Error for ProtoError {}

impl From<serde_json::Error> for ProtoError {
    fn from(e: serde_json::Error) -> Self {
        // A serde error can quote the offending value, including credentials.
        Self::Json {
            line: e.line(),
            column: e.column(),
        }
    }
}

#[derive(Deserialize)]
struct Frame<'a> {
    op: u64,
    #[serde(borrow, default)]
    d: Option<&'a RawValue>,
    #[serde(default)]
    s: Option<u64>,
    #[serde(borrow, default)]
    t: Option<&'a str>,
}

#[derive(Deserialize)]
struct HelloData {
    heartbeat_interval: u64,
}

pub fn parse(bytes: &[u8]) -> Result<GatewayEvent<'_>, ProtoError> {
    let f: Frame<'_> = serde_json::from_slice(bytes)?;
    Ok(match f.op {
        0 => GatewayEvent::Dispatch {
            seq: f.s.ok_or(ProtoError::Missing("s"))?,
            kind: f.t.ok_or(ProtoError::Missing("t"))?,
            data: f.d.ok_or(ProtoError::Missing("d"))?,
        },
        1 => GatewayEvent::Heartbeat,
        7 => GatewayEvent::Reconnect,
        9 => GatewayEvent::InvalidSession {
            resumable: match f.d {
                Some(d) => serde_json::from_str(d.get())?,
                None => false,
            },
        },
        10 => {
            let d = f.d.ok_or(ProtoError::Missing("d"))?;
            let h: HelloData = serde_json::from_str(d.get())?;
            if !HEARTBEAT_MS.contains(&h.heartbeat_interval) {
                return Err(ProtoError::InvalidHeartbeatInterval);
            }
            GatewayEvent::Hello {
                heartbeat_interval: h.heartbeat_interval,
            }
        }
        11 => GatewayEvent::HeartbeatAck,
        n => return Err(ProtoError::UnknownOp(n)),
    })
}

#[derive(Serialize)]
struct AuthFrame<'a, T> {
    op: u8,
    d: AuthData<'a, T>,
}

#[derive(Serialize)]
struct AuthData<'a, T> {
    token: &'a str,
    #[serde(flatten)]
    fields: T,
}

/// Count the exact JSON bytes, including escaping and long session IDs,
/// without retaining any of them. Both frames contain only deterministic data.
#[derive(Default)]
struct ByteCount(usize);

impl Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn auth_frame(op: u8, token: &str, fields: impl Serialize) -> Zeroizing<Vec<u8>> {
    let frame = AuthFrame {
        op,
        d: AuthData { token, fields },
    };
    let mut size = ByteCount::default();
    serde_json::to_writer(&mut size, &frame).expect("count JSON frame");
    let mut bytes = Zeroizing::new(Vec::with_capacity(size.0));
    let reserved = bytes.capacity();
    serde_json::to_writer(&mut *bytes, &frame).expect("serialize JSON frame");
    debug_assert_eq!(bytes.capacity(), reserved);
    debug_assert_eq!(bytes.len(), size.0);
    bytes
}

/// Move the allocation into Action::Send without copying. Once transferred,
/// tungstenite frees the sent frame without wiping it. We accept that risk.
fn send_text(mut bytes: Zeroizing<Vec<u8>>) -> String {
    String::from_utf8(std::mem::take(&mut *bytes)).unwrap_or_else(|err| {
        *bytes = err.into_bytes();
        panic!("gateway JSON was not UTF-8")
    })
}

/// IDENTIFY (op 2) de cuenta de usuario: sin `intents`.
pub fn identify(token: &str, id: &Identity) -> String {
    send_text(auth_frame(
        2,
        token,
        json!({
            "capabilities": CAPABILITIES,
            "properties": id.super_properties_json(),
            "presence": {"status": "unknown", "since": 0, "activities": [], "afk": false},
            "compress": false,
            "client_state": {"guild_versions": {}},
        }),
    ))
}

/// RESUME (op 6).
pub fn resume(token: &str, session_id: &str, seq: u64) -> String {
    #[derive(Serialize)]
    struct Resume<'a> {
        session_id: &'a str,
        seq: u64,
    }
    send_text(auth_frame(6, token, Resume { session_id, seq }))
}

/// GUILD_SUBSCRIPTIONS_BULK (op 37): sin ella, Discord no manda mensajes de
/// los servidores grandes a una cuenta de usuario. Una entrada por servidor.
pub fn guild_subscriptions(guilds: &[u64]) -> String {
    let subs: serde_json::Map<String, serde_json::Value> = guilds
        .iter()
        .map(|g| {
            (
                g.to_string(),
                json!({"typing": true, "activities": true, "threads": true}),
            )
        })
        .collect();
    json!({"op": 37, "d": {"subscriptions": subs}}).to_string()
}

/// Op 37 para seguir la lista de miembros de `channel` (tramos de
/// [`member_list::ranges_for`](crate::member_list::ranges_for)), como el
/// cliente web. `previous`: el servidor de la lista anterior, al que se le
/// quitan los canales. Mantiene `typing`, `activities` y `threads` como
/// [`guild_subscriptions`].
pub fn member_list_subscription(
    guild: u64,
    channel: u64,
    ranges: &[[u32; 2]],
    previous: Option<u64>,
) -> String {
    let mut subs = serde_json::Map::new();
    if let Some(old) = previous.filter(|&g| g != guild) {
        subs.insert(
            old.to_string(),
            json!({"typing": true, "activities": true, "threads": true, "channels": {}}),
        );
    }
    subs.insert(
        guild.to_string(),
        json!({"typing": true, "activities": true, "threads": true,
               "channels": {channel.to_string(): ranges}}),
    );
    json!({"op": 37, "d": {"subscriptions": subs}}).to_string()
}

/// Op 37 que deja de seguir las listas de miembros de `guild` (canales
/// vacíos) y mantiene lo demás.
pub fn member_list_unsubscribe(guild: u64) -> String {
    json!({"op": 37, "d": {"subscriptions": {guild.to_string():
        {"typing": true, "activities": true, "threads": true, "channels": {}}}}})
    .to_string()
}

/// REQUEST_GUILD_MEMBERS (op 8). Send one batch from
/// [`Store::take_member_requests`](crate::store::Store::take_member_requests).
pub fn request_guild_members(guild: u64, user_ids: &[u64]) -> String {
    let ids: Vec<_> = user_ids
        .iter()
        .take(MAX_MEMBER_IDS)
        .map(u64::to_string)
        .collect();
    let nonce = RandomState::new().hash_one(guild);
    json!({"op": 8, "d": {
        "guild_id": guild.to_string(),
        "user_ids": ids,
        "presences": false,
        "nonce": format!("{nonce:016x}"),
    }})
    .to_string()
}

/// Name prefix search (op 8). Empty queries could request the entire guild.
/// Use a different nonce for every query, even when switching back to a guild.
pub fn search_guild_members(guild: u64, query: &str, nonce: u64) -> Option<String> {
    let query = query.trim();
    if guild == 0
        || query.is_empty()
        || query.chars().nth(100).is_some()
        || query.contains(char::is_control)
    {
        return None;
    }
    Some(
        json!({"op":8,"d":{
            "guild_id":guild.to_string(),"query":query,"limit":MAX_SEARCH_MEMBERS,
            "presences":false,"nonce":format!("search-{nonce}")
        }})
        .to_string(),
    )
}

/// VOICE_STATE_UPDATE (op 4). `channel: None` leaves voice; `guild: None`
/// is a private call.
pub fn voice_state_update(
    guild: Option<u64>,
    channel: Option<u64>,
    self_mute: bool,
    self_deaf: bool,
) -> String {
    voice_state_update_video(guild, channel, self_mute, self_deaf, false)
}

/// Like [`voice_state_update`], also telling other clients whether our
/// camera is on. Go Live is announced with op 18, not here.
pub fn voice_state_update_video(
    guild: Option<u64>,
    channel: Option<u64>,
    self_mute: bool,
    self_deaf: bool,
    self_video: bool,
) -> String {
    json!({"op": 4, "d": {
        "guild_id": guild.map(|g| g.to_string()),
        "channel_id": channel.map(|c| c.to_string()),
        "self_mute": self_mute,
        "self_deaf": self_deaf,
        "self_video": self_video,
    }})
    .to_string()
}

/// HEARTBEAT (op 1).
pub fn heartbeat(seq: Option<u64>) -> String {
    match seq {
        Some(n) => format!(r#"{{"op":1,"d":{n}}}"#),
        None => r#"{"op":1,"d":null}"#.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DESKTOP;

    #[test]
    fn auth_frames_reserve_escaped_payload_and_move_the_buffer_only_once() {
        let token = "x\0\n\"\\🦀".repeat(1400);
        let session = "s\t\r".repeat(1200);
        for frame in [
            identify(&token, &DESKTOP),
            resume(&token, &session, u64::MAX),
        ] {
            assert_eq!(frame.matches(r#""token":"#).count(), 1);
            let value: serde_json::Value = serde_json::from_str(&frame).unwrap();
            assert!(value["d"]["token"] == token);
            if value["op"] == 6 {
                assert!(value["d"]["session_id"] == session);
            }
        }
        let bytes = auth_frame(2, &token, json!({}));
        let allocation = bytes.as_ptr();
        let text = send_text(bytes);
        assert_eq!(text.as_ptr(), allocation);
    }

    #[test]
    fn unsent_auth_frame_has_a_drop_guard_and_invalid_utf8_is_redacted() {
        fn wipes_on_drop(_: &impl zeroize::ZeroizeOnDrop) {}
        wipes_on_drop(&auth_frame(2, "credential", json!({})));
        let failure =
            std::panic::catch_unwind(|| send_text(Zeroizing::new(vec![0xff]))).unwrap_err();
        assert_eq!(
            failure.downcast_ref::<&str>(),
            Some(&"gateway JSON was not UTF-8")
        );
    }

    #[test]
    fn guild_subscriptions_op37() {
        let v: serde_json::Value = serde_json::from_str(&guild_subscriptions(&[1, 22])).unwrap();
        assert_eq!(v["op"], 37);
        assert_eq!(v["d"]["subscriptions"]["1"]["typing"], true);
        assert_eq!(v["d"]["subscriptions"]["22"]["threads"], true);
        assert_eq!(v["d"]["subscriptions"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn capabilities_skip_unhandled_events() {
        // Bit 13: MESSAGE_REACTION_ADD_MANY; bit 14: PASSIVE_UPDATE_V2.
        assert_eq!(crate::identity::CAPABILITIES & (1 << 13), 0);
        assert_eq!(crate::identity::CAPABILITIES & (1 << 14), 0);
    }

    #[test]
    fn request_guild_members_op8() {
        let ids: Vec<_> = (1..=101).collect();
        let frame = || {
            serde_json::from_str::<serde_json::Value>(&request_guild_members(u64::MAX, &ids))
                .unwrap()
        };
        let value = frame();
        assert_eq!(value["op"], 8);
        let d = &value["d"];
        assert_eq!(d["guild_id"], u64::MAX.to_string());
        assert_eq!(d["presences"], false);
        assert_eq!(d["user_ids"].as_array().unwrap().len(), 100);
        assert_eq!(d["user_ids"][0], "1");
        assert_eq!(d["user_ids"][99], "100");
        assert!((1..=32).contains(&d["nonce"].as_str().unwrap().len()));
        assert_ne!(d["nonce"], frame()["d"]["nonce"]);
    }

    #[test]
    fn voice_state_update_op4() {
        let v: serde_json::Value =
            serde_json::from_str(&voice_state_update(Some(9), Some(5), true, false)).unwrap();
        assert_eq!(
            v,
            json!({"op": 4, "d": {"guild_id": "9", "channel_id": "5",
                "self_mute": true, "self_deaf": false, "self_video": false}})
        );
        let v: serde_json::Value =
            serde_json::from_str(&voice_state_update(None, None, false, false)).unwrap();
        assert_eq!(v["d"]["guild_id"], serde_json::Value::Null);
        assert_eq!(v["d"]["channel_id"], serde_json::Value::Null);
    }

    #[test]
    fn voice_state_update_op4_video() {
        let v: serde_json::Value = serde_json::from_str(&voice_state_update_video(
            Some(9),
            Some(5),
            false,
            false,
            true,
        ))
        .unwrap();
        assert_eq!(v["d"]["self_video"], true);
        assert_eq!(v["d"]["channel_id"], "5");
    }

    #[test]
    fn parse_hello() {
        let ev = parse(br#"{"op":10,"d":{"heartbeat_interval":41250},"s":null,"t":null}"#).unwrap();
        assert!(matches!(
            ev,
            GatewayEvent::Hello {
                heartbeat_interval: 41250
            }
        ));
    }

    #[test]
    fn hello_interval_bounds() {
        for (interval, valid) in [
            (0, false),
            (999, false),
            (1000, true),
            (600_000, true),
            (600_001, false),
            (u64::MAX, false),
        ] {
            let frame = json!({"op":10, "d":{"heartbeat_interval":interval}}).to_string();
            assert_eq!(parse(frame.as_bytes()).is_ok(), valid, "{interval}");
        }
    }

    #[test]
    fn gateway_error_does_not_echo_received_credentials() {
        let error = parse(br#"{"op":"credential-for-test"}"#).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("credential-for-test"));
    }

    #[test]
    fn dispatch_debug_hides_data() {
        let bytes = br#"{"t":"READY","s":7,"op":0,"d":{"token":"fake"}}"#;
        let event = parse(bytes).unwrap();
        for out in [format!("{event:?}"), format!("{event:#?}")] {
            assert!(out.contains("READY"));
            assert!(!out.contains("fake") && !out.contains("token"));
            assert!(out.contains("bytes") && out.contains("16"));
        }
    }

    #[test]
    fn parse_dispatch_borrows_data() {
        let bytes = br#"{"t":"MESSAGE_CREATE","s":7,"op":0,"d":{"content":"hola"}}"#;
        match parse(bytes).unwrap() {
            GatewayEvent::Dispatch { seq, kind, data } => {
                assert_eq!(seq, 7);
                assert_eq!(kind, "MESSAGE_CREATE");
                assert_eq!(data.get(), r#"{"content":"hola"}"#);
            }
            _ => panic!("no es dispatch"),
        }
    }

    #[test]
    fn parse_small_ops() {
        assert!(matches!(
            parse(br#"{"op":11}"#).unwrap(),
            GatewayEvent::HeartbeatAck
        ));
        assert!(matches!(
            parse(br#"{"op":1,"d":null}"#).unwrap(),
            GatewayEvent::Heartbeat
        ));
        assert!(matches!(
            parse(br#"{"op":7,"d":null}"#).unwrap(),
            GatewayEvent::Reconnect
        ));
        assert!(matches!(
            parse(br#"{"op":9,"d":true}"#).unwrap(),
            GatewayEvent::InvalidSession { resumable: true }
        ));
    }

    #[test]
    fn unknown_op_is_error() {
        assert!(matches!(
            parse(br#"{"op":42,"d":null}"#),
            Err(ProtoError::UnknownOp(42))
        ));
        assert!(parse(b"no json").is_err());
    }

    #[test]
    fn identify_shape() {
        let v: serde_json::Value = serde_json::from_str(&identify("tok", &DESKTOP)).unwrap();
        assert_eq!(v["op"], 2);
        assert_eq!(v["d"]["token"], "tok");
        assert_eq!(v["d"]["capabilities"], crate::identity::CAPABILITIES);
        assert_eq!(v["d"]["properties"]["browser"], "Discord Client");
        assert_eq!(v["d"]["presence"]["status"], "unknown");
        assert_eq!(v["d"]["compress"], false);
        assert!(v["d"]["client_state"]["guild_versions"].is_object());
        assert!(v["d"].get("intents").is_none());
    }

    #[test]
    fn resume_and_heartbeat_shape() {
        let v: serde_json::Value = serde_json::from_str(&resume("tok", "abc", 9)).unwrap();
        assert_eq!(v["op"], 6);
        assert_eq!(v["d"]["session_id"], "abc");
        assert_eq!(v["d"]["seq"], 9);
        assert_eq!(heartbeat(None), r#"{"op":1,"d":null}"#);
        assert_eq!(heartbeat(Some(3)), r#"{"op":1,"d":3}"#);
    }

    #[test]
    fn member_list_subscription_shape() {
        let v: serde_json::Value = serde_json::from_str(&member_list_subscription(
            9,
            5,
            &[[0, 99], [100, 199]],
            Some(8),
        ))
        .unwrap();
        assert_eq!(v["op"], 37);
        let s = &v["d"]["subscriptions"];
        assert_eq!(s["9"]["channels"]["5"], json!([[0, 99], [100, 199]]));
        assert_eq!(s["9"]["typing"], true);
        assert_eq!(s["8"]["channels"], json!({}));
        let v: serde_json::Value =
            serde_json::from_str(&member_list_subscription(9, 5, &[[0, 99]], Some(9))).unwrap();
        assert_eq!(v["d"]["subscriptions"].as_object().unwrap().len(), 1);
    }
}
