//! Acciones del menú contextual de canales y servidores (marcar como leído,
//! silenciar) y los mensajes fijados de un canal. Solo construye peticiones
//! y lee respuestas: sin red.

use crate::rest::{Method, Request, route_of};
use crate::text::{cut, display_line};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Discord acepta como mucho 100 canales por `ack-bulk`.
pub const MAX_ACK_BULK: usize = 100;
/// Un canal tiene como mucho 50 mensajes fijados.
pub const MAX_PINS: usize = 50;
/// Texto de un fijado en el panel (caracteres).
const PIN_TEXT_CHARS: usize = 300;

/// Cuánto dura un silencio elegido en el menú.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteFor {
    /// Minutos desde ahora (15 min, 1 h, 8 h, 24 h).
    Minutes(u32),
    /// Hasta que el usuario lo vuelva a activar.
    Forever,
    /// Quitar el silencio.
    Off,
}

impl MuteFor {
    /// Opción del menú: 0 = 15 min, 1 = 1 h, 2 = 8 h, 3 = 24 h, 4 = hasta
    /// reactivarlo, 5 = quitar el silencio.
    pub fn from_choice(i: i32) -> Option<MuteFor> {
        Some(match i {
            0 => MuteFor::Minutes(15),
            1 => MuteFor::Minutes(60),
            2 => MuteFor::Minutes(8 * 60),
            3 => MuteFor::Minutes(24 * 60),
            4 => MuteFor::Forever,
            5 => MuteFor::Off,
            _ => return None,
        })
    }
}

/// `POST /read-states/ack-bulk` con (canal, último mensaje leído).
/// Se recorta a [`MAX_ACK_BULK`]; quien llama trocea la lista.
pub fn ack_bulk(entries: &[(u64, u64)]) -> Request {
    let states: Vec<Value> = entries
        .iter()
        .take(MAX_ACK_BULK)
        .map(|(channel, message)| {
            json!({
                "channel_id": channel.to_string(),
                "message_id": message.to_string(),
                "read_state_type": 0,
            })
        })
        .collect();
    let path = "/read-states/ack-bulk";
    Request {
        method: Method::Post,
        path: path.into(),
        body: Some(json!({ "read_states": states }).to_string()),
        route: route_of(Method::Post, path),
    }
}

/// De qué avisa un servidor: 0 todo, 1 solo menciones, 2 nada. Es el mismo
/// ajuste de la cuenta que cambia el cliente oficial.
pub fn level_settings(guild: u64, level: u8) -> Request {
    let path = format!("/users/@me/guilds/{guild}/settings");
    Request {
        method: Method::Patch,
        route: route_of(Method::Patch, "/users/@me/guilds/{id}/settings"),
        path,
        body: Some(json!({ "message_notifications": level.min(2) }).to_string()),
    }
}

/// `mute_config` de Discord: ventana elegida en segundos (-1 = siempre) y
/// fin en ISO 8601 (null = siempre).
fn mute_fields(mute: MuteFor, now_ms: u64) -> Map<String, Value> {
    let mut m = Map::new();
    match mute {
        MuteFor::Off => {
            m.insert("muted".into(), json!(false));
        }
        MuteFor::Forever => {
            m.insert("muted".into(), json!(true));
            m.insert(
                "mute_config".into(),
                json!({ "selected_time_window": -1, "end_time": null }),
            );
        }
        MuteFor::Minutes(min) => {
            let end = now_ms.saturating_add(u64::from(min) * 60_000);
            m.insert("muted".into(), json!(true));
            m.insert(
                "mute_config".into(),
                json!({
                    "selected_time_window": u64::from(min) * 60,
                    "end_time": iso_utc(end),
                }),
            );
        }
    }
    m
}

/// `PATCH /users/@me/guilds/{guild|@me}/settings`: silencia el servidor
/// (`channel: None`) o un canal o categoría. `guild: None` son los MD.
pub fn mute_settings(
    guild: Option<u64>,
    channel: Option<u64>,
    mute: MuteFor,
    now_ms: u64,
) -> Request {
    let fields = mute_fields(mute, now_ms);
    let body = match channel {
        None => Value::Object(fields),
        Some(ch) => {
            let mut overrides = Map::new();
            overrides.insert(ch.to_string(), Value::Object(fields));
            json!({ "channel_overrides": overrides })
        }
    };
    let target = guild.map_or_else(|| "@me".to_owned(), |g| g.to_string());
    let path = format!("/users/@me/guilds/{target}/settings");
    Request {
        method: Method::Patch,
        route: route_of(Method::Patch, "/users/@me/guilds/{id}/settings"),
        path,
        body: Some(body.to_string()),
    }
}

/// `GET /channels/{id}/pins`: los fijados, del más reciente al más antiguo.
pub fn get_pins(channel: u64) -> Request {
    let path = format!("/channels/{channel}/pins");
    Request {
        method: Method::Get,
        route: route_of(Method::Get, &path),
        path,
        body: None,
    }
}

/// Un mensaje fijado, ya en una línea y recortado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub id: u64,
    pub author: String,
    pub text: String,
    /// Momento del mensaje (Unix ms, sacado del id).
    pub ms: u64,
}

#[derive(Deserialize)]
struct RawAuthor {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    global_name: Option<String>,
}

#[derive(Deserialize)]
struct RawPin {
    id: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    author: Option<RawAuthor>,
    #[serde(default)]
    attachments: Vec<Value>,
    #[serde(default)]
    embeds: Vec<Value>,
}

/// Lee la respuesta de [`get_pins`] (lista de mensajes) o del formato
/// nuevo (`{"items":[{"message":…}]}`). `None` si no se entiende.
pub fn parse_pins(body: &[u8]) -> Option<Vec<Pin>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let list = match v {
        Value::Array(a) => a,
        Value::Object(mut o) => match o.remove("items") {
            Some(Value::Array(items)) => items
                .into_iter()
                .filter_map(|mut i| i.get_mut("message").map(Value::take))
                .collect(),
            _ => return None,
        },
        _ => return None,
    };
    Some(
        list.into_iter()
            .take(MAX_PINS)
            .filter_map(|m| serde_json::from_value::<RawPin>(m).ok())
            .filter_map(|m| {
                let id: u64 = m.id.parse().ok()?;
                let author = m
                    .author
                    .and_then(|a| {
                        a.global_name
                            .filter(|n| !n.trim().is_empty())
                            .or(a.username)
                    })
                    .map(|n| display_line(&n))
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| t!("desconocido").into());
                let line = display_line(&m.content);
                let text = if !line.is_empty() {
                    cut(&line, PIN_TEXT_CHARS)
                } else if !m.attachments.is_empty() {
                    t!("(archivo adjunto)").into()
                } else if !m.embeds.is_empty() {
                    t!("(contenido incrustado)").into()
                } else {
                    t!("(sin texto)").into()
                };
                Some(Pin {
                    id,
                    author: cut(&author, 64),
                    text,
                    ms: (id >> 22) + 1_420_070_400_000,
                })
            })
            .collect(),
    )
}

/// Unix ms → «2026-12-18T21:05:00.000Z».
pub fn iso_utc(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant: días desde 1970 → fecha civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::parse_iso_ms;

    #[test]
    fn iso_round_trips_through_the_store_parser() {
        for ms in [0, 1_766_091_900_123, 951_782_400_000, 4_102_444_799_999] {
            assert_eq!(parse_iso_ms(&iso_utc(ms)), Some(ms), "{}", iso_utc(ms));
        }
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn ack_bulk_caps_at_100_and_uses_strings() {
        let many: Vec<(u64, u64)> = (1..=150).map(|i| (i, i * 10)).collect();
        let r = ack_bulk(&many);
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.path, "/read-states/ack-bulk");
        let v: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        let states = v["read_states"].as_array().unwrap();
        assert_eq!(states.len(), MAX_ACK_BULK);
        assert_eq!(states[0]["channel_id"], "1");
        assert_eq!(states[0]["message_id"], "10");
        assert_eq!(states[0]["read_state_type"], 0);
    }

    #[test]
    fn mute_bodies_for_guild_channel_and_dms() {
        let now = 1_000_000_000_000;
        let g = mute_settings(Some(9), None, MuteFor::Minutes(15), now);
        assert_eq!(g.method, Method::Patch);
        assert_eq!(g.path, "/users/@me/guilds/9/settings");
        let v: Value = serde_json::from_str(g.body.as_deref().unwrap()).unwrap();
        assert_eq!(v["muted"], true);
        assert_eq!(v["mute_config"]["selected_time_window"], 900);
        assert_eq!(
            parse_iso_ms(v["mute_config"]["end_time"].as_str().unwrap()),
            Some(now + 900_000)
        );

        let c = mute_settings(Some(9), Some(5), MuteFor::Forever, now);
        let v: Value = serde_json::from_str(c.body.as_deref().unwrap()).unwrap();
        assert_eq!(v["channel_overrides"]["5"]["muted"], true);
        assert_eq!(
            v["channel_overrides"]["5"]["mute_config"]["end_time"],
            Value::Null
        );
        assert_eq!(
            v["channel_overrides"]["5"]["mute_config"]["selected_time_window"],
            -1
        );

        let d = mute_settings(None, Some(7), MuteFor::Off, now);
        assert_eq!(d.path, "/users/@me/guilds/@me/settings");
        let v: Value = serde_json::from_str(d.body.as_deref().unwrap()).unwrap();
        assert_eq!(v["channel_overrides"]["7"]["muted"], false);
        // Todas las rutas de ajustes comparten bucket.
        assert_eq!(g.route, d.route);
    }

    #[test]
    fn level_changes_only_the_level() {
        let r = level_settings(9, 1);
        assert_eq!(r.method, Method::Patch);
        assert_eq!(r.path, "/users/@me/guilds/9/settings");
        assert_eq!(r.body.as_deref(), Some("{\"message_notifications\":1}"));
        let mute = mute_settings(Some(9), None, MuteFor::Off, 0);
        assert_eq!(r.route, mute.route);
    }

    #[test]
    fn menu_choices_map_to_durations() {
        assert_eq!(MuteFor::from_choice(0), Some(MuteFor::Minutes(15)));
        assert_eq!(MuteFor::from_choice(1), Some(MuteFor::Minutes(60)));
        assert_eq!(MuteFor::from_choice(2), Some(MuteFor::Minutes(480)));
        assert_eq!(MuteFor::from_choice(3), Some(MuteFor::Minutes(1440)));
        assert_eq!(MuteFor::from_choice(4), Some(MuteFor::Forever));
        assert_eq!(MuteFor::from_choice(5), Some(MuteFor::Off));
        assert_eq!(MuteFor::from_choice(6), None);
        assert_eq!(MuteFor::from_choice(-1), None);
    }

    #[test]
    fn pins_parse_old_and_new_shapes_and_clean_text() {
        let old = br#"[
            {"id":"1100000000000000000","content":"hola\nmundo \u202e","author":{"username":"ana","global_name":"Ana"}},
            {"id":"1100000000000000001","content":"","author":{"username":"rocky","global_name":null},"attachments":[{}]},
            {"id":"nope","content":"x"},
            {"id":"1100000000000000002","content":""}
        ]"#;
        let pins = parse_pins(old).unwrap();
        assert_eq!(pins.len(), 3);
        assert_eq!(pins[0].author, "Ana");
        assert_eq!(pins[0].text, "hola mundo \u{FFFD}");
        assert_eq!(pins[1].author, "rocky");
        assert_eq!(pins[1].text, "(archivo adjunto)");
        assert_eq!(pins[2].author, "desconocido");
        assert_eq!(pins[2].text, "(sin texto)");
        assert!(pins[0].ms > 1_420_070_400_000);

        let new = br#"{"items":[{"pinned_at":"x","message":{"id":"5","content":"fijado"}}],"has_more":false}"#;
        let pins = parse_pins(new).unwrap();
        assert_eq!(pins[0].text, "fijado");
        assert!(parse_pins(b"{}").is_none());
        assert!(parse_pins(b"oops").is_none());
    }

    #[test]
    fn pins_are_capped_and_long_text_cut() {
        let long = "a".repeat(1000);
        let list: Vec<Value> = (1..=80)
            .map(|i| json!({"id": i.to_string(), "content": long}))
            .collect();
        let pins = parse_pins(serde_json::to_string(&list).unwrap().as_bytes()).unwrap();
        assert_eq!(pins.len(), MAX_PINS);
        assert_eq!(pins[0].text.chars().count(), PIN_TEXT_CHARS);
    }
}
