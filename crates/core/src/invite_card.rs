//! Tarjeta de una invitación dentro de un mensaje: qué enlaces son una
//! invitación, cómo se pide su vista previa y qué se enseña de ella. Solo
//! lo que Discord manda: un dato que falta no se inventa. Sin red.

use crate::guild_ops::{self as ops, invite_code};
use crate::rest::Request;
use crate::text::{cut, display_line};
use serde_json::Value;

/// Dominios de invitación con su ruta (minúsculas, sin esquema ni «www.»).
const HOSTS: [&str; 3] = [
    "discord.gg/",
    "discord.com/invite/",
    "discordapp.com/invite/",
];
const MAX_DESCRIPTION: usize = 300;
const MAX_TRAITS: usize = 5;

/// Una invitación escrita en un mensaje.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InviteLink {
    pub code: String,
    /// `?event=…`: la invitación lleva a un evento del servidor.
    pub event: Option<u64>,
}

fn strip<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// `word` entera es una invitación (con o sin `https://`).
fn link(word: &str) -> Option<InviteLink> {
    let word = strip(word, "https://")
        .or_else(|| strip(word, "http://"))
        .unwrap_or(word);
    let word = strip(word, "www.").unwrap_or(word);
    let rest = HOSTS.iter().find_map(|h| strip(word, h))?;
    // Una ruta más larga no es una invitación.
    let code = invite_code(rest)?;
    let event = rest
        .split_once('?')
        .and_then(|(_, q)| q.split(['&', '#']).find_map(|p| p.strip_prefix("event=")))
        .and_then(|id| id.parse().ok());
    Some(InviteLink { code, event })
}

/// Añade a `out` las invitaciones de `text` que falten, hasta `max`.
pub fn find_links(text: &str, max: usize, out: &mut Vec<InviteLink>) {
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')')) {
        if out.len() >= max {
            return;
        }
        let word =
            word.trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!' | '"' | '\''));
        if let Some(l) = link(word).filter(|l| !out.contains(l)) {
            out.push(l);
        }
    }
}

/// La vista previa de [`ops::get_invite`], con el evento si lo hay.
pub fn request(link: &InviteLink) -> Request {
    let mut r = ops::get_invite(&link.code);
    if let Some(id) = link.event {
        r.path.push_str(&format!("&guild_scheduled_event_id={id}"));
    }
    r
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardKind {
    Guild,
    Group,
    Friend,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardEvent {
    pub name: String,
    pub start_ms: Option<u64>,
    pub place: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteCard {
    pub kind: CardKind,
    /// Servidor, o canal si es un grupo de MD.
    pub id: Option<u64>,
    /// Vacío: un grupo sin nombre.
    pub name: String,
    pub icon: Option<String>,
    pub banner: Option<String>,
    /// Color de marca del servidor (para la cabecera sin banner).
    pub color: Option<u32>,
    /// Etiqueta del servidor y el dibujo que lleva.
    pub tag: Option<String>,
    pub badge: Option<String>,
    pub verified: bool,
    pub partnered: bool,
    pub description: Option<String>,
    pub members: Option<u64>,
    pub online: Option<u64>,
    /// Temas que el servidor eligió para su perfil.
    pub traits: Vec<String>,
    pub event: Option<CardEvent>,
}

fn text(v: &Value, max: usize) -> Option<String> {
    let line = cut(&display_line(v.as_str()?), max);
    (!line.is_empty()).then_some(line)
}

fn id(v: &Value) -> Option<u64> {
    v.as_str()?.parse().ok()
}

fn hash(v: &Value) -> Option<String> {
    v.as_str().filter(|h| !h.is_empty()).map(str::to_owned)
}

fn color(v: &Value) -> Option<u32> {
    let hex = v.as_str()?.strip_prefix('#')?;
    (hex.len() == 6)
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

/// Lee la respuesta de [`request`]. `None` si no es una invitación.
pub fn parse(body: &[u8]) -> Option<InviteCard> {
    let v: Value = serde_json::from_slice(body).ok()?;
    v["code"].as_str()?;
    let (guild, profile, channel) = (&v["guild"], &v["profile"], &v["channel"]);
    let kind = match v["type"].as_u64() {
        Some(2) => CardKind::Friend,
        Some(1) => CardKind::Group,
        _ if guild.is_object() => CardKind::Guild,
        _ => CardKind::Group,
    };
    let count = |field: &str, other: &str| v[field].as_u64().or_else(|| profile[other].as_u64());
    let mut card = InviteCard {
        kind,
        id: None,
        name: String::new(),
        icon: None,
        banner: None,
        color: None,
        tag: None,
        badge: None,
        verified: false,
        partnered: false,
        description: None,
        members: count("approximate_member_count", "member_count"),
        online: count("approximate_presence_count", "online_count"),
        traits: Vec::new(),
        event: None,
    };
    match kind {
        CardKind::Friend => {
            let who = &v["inviter"];
            card.name = text(&who["global_name"], 100).or_else(|| text(&who["username"], 100))?;
            card.members = None;
            card.online = None;
        }
        CardKind::Group => {
            card.id = id(&channel["id"]);
            card.name = text(&channel["name"], 100).unwrap_or_default();
            card.icon = hash(&channel["icon"]);
            card.online = None;
        }
        CardKind::Guild => {
            card.id = Some(id(&guild["id"])?);
            card.name = text(&guild["name"], 100)?;
            card.icon = hash(&guild["icon"]);
            card.banner = hash(&guild["banner"]);
            card.color = color(&profile["brand_color_primary"]);
            card.tag = text(&profile["tag"], 8);
            card.badge = hash(&profile["badge_hash"]).filter(|_| card.tag.is_some());
            let has = |name: &str| {
                guild["features"]
                    .as_array()
                    .is_some_and(|f| f.iter().any(|x| x == name))
            };
            card.verified = has("VERIFIED");
            card.partnered = has("PARTNERED");
            card.description = text(&guild["description"], MAX_DESCRIPTION)
                .or_else(|| text(&profile["description"], MAX_DESCRIPTION));
            card.traits = profile["traits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| text(&t["label"], 40))
                .take(MAX_TRAITS)
                .collect();
            let event = &v["guild_scheduled_event"];
            card.event = text(&event["name"], 100).map(|name| CardEvent {
                name,
                start_ms: event["scheduled_start_time"]
                    .as_str()
                    .and_then(crate::model::parse_iso_ms),
                place: text(&event["entity_metadata"]["location"], 100),
            });
        }
    }
    Some(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn links(text: &str) -> Vec<(String, Option<u64>)> {
        let mut out = Vec::new();
        find_links(text, 3, &mut out);
        out.into_iter().map(|l| (l.code, l.event)).collect()
    }

    #[test]
    fn finds_invites_in_text() {
        let one = |c: &str| vec![(c.to_owned(), None)];
        assert_eq!(links("entra en https://discord.gg/abC-1, ya"), one("abC-1"));
        assert_eq!(links("discord.gg/abc"), one("abc"));
        assert_eq!(links("<https://www.discord.com/invite/abc/>"), one("abc"));
        assert_eq!(links("HTTP://DiscordApp.com/Invite/abc?x=1"), one("abc"));
        assert_eq!(
            links("https://discord.gg/abc?event=77"),
            vec![("abc".to_owned(), Some(77))]
        );
        // Repetida: una sola tarjeta; como mucho tres.
        assert_eq!(links("discord.gg/abc discord.gg/abc"), one("abc"));
        assert_eq!(
            links("discord.gg/a1 discord.gg/a2 discord.gg/a3 discord.gg/a4").len(),
            3
        );
        for no in [
            "abc",
            "https://discord.com/channels/1/2",
            "https://evil.com/discord.gg/abc",
            "https://discord.gg.evil.com/abc",
            "https://discord.gg/",
            "https://discord.gg/a/b",
            "ñdiscord.gg/abc",
        ] {
            assert!(links(no).is_empty(), "{no}");
        }
    }

    #[test]
    fn the_request_carries_the_event() {
        let l = InviteLink {
            code: "abc".into(),
            event: Some(7),
        };
        let r = request(&l);
        assert!(r.path.starts_with("/invites/abc?with_counts=true"));
        assert!(r.path.ends_with("&guild_scheduled_event_id=7"));
    }

    #[test]
    fn reads_a_full_server() {
        let c = parse(
            json!({"code": "abc", "type": 0, "approximate_member_count": 10, "approximate_presence_count": 3,
                "guild": {"id": "5", "name": "Faro\nAzul", "icon": "aa", "banner": "bb",
                    "description": "Un sitio", "features": ["VERIFIED"]},
                "profile": {"tag": "FARO", "badge_hash": "cc", "brand_color_primary": "#102030",
                    "traits": [{"label": "Rust"}, {"label": ""}]},
                "guild_scheduled_event": {"name": "Charla", "scheduled_start_time": "2027-01-02T03:04:05+00:00",
                    "entity_metadata": {"location": "Sala"}}})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(
            (c.kind, c.id, c.name.as_str()),
            (CardKind::Guild, Some(5), "Faro Azul")
        );
        assert_eq!((c.members, c.online), (Some(10), Some(3)));
        assert_eq!(c.color, Some(0x10_20_30));
        assert_eq!(c.tag.as_deref(), Some("FARO"));
        assert!(c.verified && !c.partnered);
        assert_eq!(c.traits, ["Rust"]);
        let e = c.event.unwrap();
        assert_eq!(
            (e.name.as_str(), e.place.as_deref()),
            ("Charla", Some("Sala"))
        );
        assert!(e.start_ms.is_some());
    }

    #[test]
    fn missing_data_is_not_made_up() {
        let c = parse(br#"{"code":"abc","guild":{"id":"5","name":"X"}}"#).unwrap();
        assert!(c.members.is_none() && c.description.is_none() && c.tag.is_none());
        assert!(c.banner.is_none() && c.color.is_none() && c.traits.is_empty());
        assert!(parse(br#"{"message":"Unknown Invite"}"#).is_none());
        assert!(parse(br#"{"code":"abc","guild":{"name":"X"}}"#).is_none());
    }

    #[test]
    fn group_and_friend_invites() {
        let g = parse(
            br#"{"code":"a1","type":1,"guild":null,"approximate_member_count":4,
            "channel":{"id":"9","type":3,"name":null,"icon":"dd"}}"#,
        )
        .unwrap();
        assert_eq!(
            (g.kind, g.id, g.members),
            (CardKind::Group, Some(9), Some(4))
        );
        assert!(g.name.is_empty());
        let f = parse(
            br#"{"code":"a1","type":2,"guild":null,"channel":null,
            "inviter":{"id":"3","username":"ana","global_name":"Ana"}}"#,
        )
        .unwrap();
        assert_eq!((f.kind, f.name.as_str()), (CardKind::Friend, "Ana"));
    }
}
