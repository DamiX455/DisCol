//! Go Live. Cuerpos de DISPATCH y construcción de mensajes sin E/S.

use serde_json::{Value, json};
use std::{fmt, str::FromStr};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKey {
    Guild {
        guild_id: u64,
        channel_id: u64,
        user_id: u64,
    },
    Call {
        channel_id: u64,
        user_id: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidStreamKey;

fn decimal(s: &str) -> Option<u64> {
    if s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn id(v: &Value) -> Option<u64> {
    match v {
        Value::String(s) => decimal(s),
        _ => v.as_u64().filter(|n| *n != 0),
    }
}

impl FromStr for StreamKey {
    type Err = InvalidStreamKey;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut parts = s.split(':');
        let kind = parts.next();
        let mut next = || parts.next().and_then(decimal).ok_or(InvalidStreamKey);
        let key = match kind {
            Some("guild") => Self::Guild {
                guild_id: next()?,
                channel_id: next()?,
                user_id: next()?,
            },
            Some("call") => Self::Call {
                channel_id: next()?,
                user_id: next()?,
            },
            _ => return Err(InvalidStreamKey),
        };
        if parts.next().is_some() {
            return Err(InvalidStreamKey);
        }
        Ok(key)
    }
}

impl fmt::Display for StreamKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Guild {
                guild_id,
                channel_id,
                user_id,
            } => write!(f, "guild:{guild_id}:{channel_id}:{user_id}"),
            Self::Call {
                channel_id,
                user_id,
            } => write!(f, "call:{channel_id}:{user_id}"),
        }
    }
}

impl StreamKey {
    /// Comprobar el canal de voz local antes de enviar Watch.
    pub fn in_channel(self, guild: Option<u64>, channel: u64) -> bool {
        match self {
            Self::Guild {
                guild_id,
                channel_id,
                ..
            } => guild == Some(guild_id) && channel == channel_id,
            Self::Call { channel_id, .. } => guild.is_none() && channel == channel_id,
        }
    }
}

/// El grupo MLS del segundo gateway usa el identificador de la sesión multimedia.
pub fn stream_dave_channel_id(rtc_server_id: u64) -> Option<u64> {
    rtc_server_id.checked_sub(1)
}

pub fn create(guild: Option<u64>, channel: u64, preferred_region: Option<&str>) -> Value {
    json!({"op": 18, "d": {
        "type": if guild.is_some() {"guild"} else {"call"},
        "guild_id": guild.map(|g| g.to_string()),
        "channel_id": channel.to_string(),
        "preferred_region": preferred_region
    }})
}

pub fn delete(key: StreamKey) -> Value {
    json!({"op":19,"d":{"stream_key":key.to_string()}})
}

pub fn watch(key: StreamKey) -> Value {
    json!({"op":20,"d":{"stream_key":key.to_string()}})
}

pub fn ping(key: StreamKey) -> Value {
    json!({"op":21,"d":{"stream_key":key.to_string()}})
}

pub fn set_paused(key: StreamKey, paused: bool) -> Value {
    json!({"op":22,"d":{"stream_key":key.to_string(),"paused":paused}})
}

#[derive(Debug)]
pub struct StreamCreate {
    pub stream_key: StreamKey,
    pub rtc_server_id: u64,
    pub rtc_channel_id: u64,
    pub region: Option<String>,
    pub viewer_ids: Vec<u64>,
    pub paused: bool,
}

pub struct StreamServerUpdate {
    pub stream_key: StreamKey,
    pub endpoint: Option<String>,
    pub token: Zeroizing<String>,
    pub guild_id: Option<u64>,
}

/// Recibe el campo `d` de STREAM_CREATE.
pub fn parse_stream_create(d: &Value) -> Option<StreamCreate> {
    Some(StreamCreate {
        stream_key: d.get("stream_key")?.as_str()?.parse().ok()?,
        rtc_server_id: id(d.get("rtc_server_id")?)?,
        rtc_channel_id: id(d.get("rtc_channel_id")?)?,
        region: match d.get("region") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_str()?.to_owned()),
        },
        viewer_ids: match d.get("viewer_ids") {
            None => Vec::new(),
            Some(v) => v.as_array()?.iter().map(id).collect::<Option<_>>()?,
        },
        paused: match d.get("paused") {
            None => false,
            Some(v) => v.as_bool()?,
        },
    })
}

/// Recibe `d` de STREAM_SERVER_UPDATE. Un endpoint nulo indica reasignación.
/// VoiceSession valida el host antes de construir la URL.
pub fn parse_stream_server_update(d: &Value) -> Option<StreamServerUpdate> {
    let token = d.get("token")?.as_str()?;
    if token.is_empty() {
        return None;
    }
    Some(StreamServerUpdate {
        stream_key: d.get("stream_key")?.as_str()?.parse().ok()?,
        endpoint: match d.get("endpoint")? {
            Value::Null => None,
            v => Some(v.as_str()?.to_owned()),
        },
        guild_id: match d.get("guild_id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(id(v)?),
        },
        token: Zeroizing::new(token.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stream_key_parse() {
        for (raw, key) in [
            (
                "guild:17:31:42",
                StreamKey::Guild {
                    guild_id: 17,
                    channel_id: 31,
                    user_id: 42,
                },
            ),
            (
                "call:31:42",
                StreamKey::Call {
                    channel_id: 31,
                    user_id: 42,
                },
            ),
        ] {
            assert_eq!(raw.parse(), Ok(key));
            assert_eq!(key.to_string(), raw);
            assert!(key.in_channel(raw.starts_with("guild").then_some(17), 31));
            assert!(!key.in_channel(None, 32));
        }
        for bad in [
            "",
            "guild:1:2",
            "call:12:23:4",
            "test:9",
            "guild:1::2",
            "call:+1:2",
            "call:0:2",
            "call:1: 2",
            "guild:1:2:3:",
            "call:123:18446744073709551616",
            "call:1:٢",
        ] {
            assert!(bad.parse::<StreamKey>().is_err(), "{bad}");
        }
    }

    #[test]
    fn stream_dave_channel_underflow() {
        assert_eq!(stream_dave_channel_id(0), None);
        assert_eq!(stream_dave_channel_id(1), Some(0));
        assert_eq!(stream_dave_channel_id(u64::MAX), Some(u64::MAX - 1));
    }

    #[test]
    fn go_live_payloads() {
        assert_eq!(
            create(None, 31, None),
            json!({"op":18,"d":{
            "type":"call","guild_id":null,"channel_id":"31","preferred_region":null}})
        );
        assert_eq!(
            create(Some(17), 31, Some("us-east")),
            json!({"op":18,"d":{
            "type":"guild","guild_id":"17","channel_id":"31","preferred_region":"us-east"}})
        );
        let key = StreamKey::Call {
            channel_id: 31,
            user_id: 42,
        };
        assert_eq!(
            delete(key),
            json!({"op":19,"d":{"stream_key":"call:31:42"}})
        );
        assert_eq!(watch(key), json!({"op":20,"d":{"stream_key":"call:31:42"}}));
        assert_eq!(ping(key), json!({"op":21,"d":{"stream_key":"call:31:42"}}));
        assert_eq!(
            set_paused(key, false),
            json!({"op":22,"d":{"stream_key":"call:31:42","paused":false}})
        );
    }

    #[test]
    fn go_live_dispatches_and_reassignment() {
        let d = json!({"stream_key":"guild:17:31:42","rtc_server_id":"100",
            "rtc_channel_id":20,"viewer_ids":["7",8],"paused":true,"region":"eu"});
        let stream = parse_stream_create(&d).unwrap();
        assert_eq!((stream.rtc_server_id, stream.rtc_channel_id), (100, 20));
        assert_eq!(stream.viewer_ids, [7, 8]);
        assert!(stream.paused);
        assert_eq!(stream.region.as_deref(), Some("eu"));
        let mut d =
            json!({"stream_key":"guild:17:31:42","guild_id":"17","token":"secret","endpoint":null});
        let update = parse_stream_server_update(&d).unwrap();
        assert_eq!(update.stream_key, stream.stream_key);
        assert!(update.endpoint.is_none());
        assert_eq!(update.token.as_str(), "secret");
        d["endpoint"] = json!("stream.discord.media");
        assert_eq!(
            parse_stream_server_update(&d).unwrap().endpoint.as_deref(),
            Some("stream.discord.media")
        );
        d.as_object_mut().unwrap().remove("endpoint");
        assert!(parse_stream_server_update(&d).is_none());
        d["endpoint"] = json!(false);
        assert!(parse_stream_server_update(&d).is_none());
        assert!(
            parse_stream_create(&json!({"stream_key":"call:1:2","rtc_server_id":"9"})).is_none()
        );
    }
}
