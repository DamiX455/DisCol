//! Ajustes de un servidor: resumen, moderación, baneos e invitaciones.
//! Solo construye peticiones y lee respuestas: sin red. Lo de otros
//! servidores es texto ajeno: se limpia y se recorta antes de enseñarlo.

use crate::guild_ops::{IconChange, edit_guild, guild_name, invite_code, request};
use crate::rest::{Method, Request, route_of};
use crate::text::{cut, display_line};
use serde_json::{Map, Value, json};

/// Filas por página en baneos y en el registro de auditoría: la lista
/// entera de un servidor grande no cabe en el objetivo de memoria.
pub const PAGE: usize = 50;
/// Invitaciones que se enseñan (la API las manda todas de golpe).
pub const MAX_INVITES: usize = 200;
const MAX_TEXT: usize = 300;

/// Esperas antes de mover a alguien al canal de inactivos (segundos).
pub const AFK_TIMEOUTS: [u32; 5] = [60, 300, 900, 1800, 3600];
pub const VERIFICATION_LEVELS: [&str; 5] = [
    "Ninguna",
    "Baja: correo verificado",
    "Media: cuenta con más de 5 minutos",
    "Alta: miembro desde hace más de 10 minutos",
    "Máxima: teléfono verificado",
];
pub const CONTENT_FILTERS: [&str; 3] = [
    "No analizar nada",
    "Analizar a los miembros sin rol",
    "Analizar a todos los miembros",
];
pub const NOTIFICATION_LEVELS: [&str; 2] = ["Todos los mensajes", "Solo @menciones"];

/// `system_channel_flags` que se editan (un bit puesto = aviso apagado).
pub const SUPPRESS_JOINS: u32 = 1;
pub const SUPPRESS_BOOSTS: u32 = 1 << 1;
pub const SUPPRESS_TIPS: u32 = 1 << 2;

// ---------------------------------------------------------------- lectura

pub(crate) fn id_of(v: &Value) -> Option<u64> {
    v.as_str()?.parse().ok().filter(|&id| id != 0)
}

pub(crate) fn ids_of(v: &Value) -> Vec<u64> {
    v.as_array()
        .map(|a| a.iter().filter_map(id_of).collect())
        .unwrap_or_default()
}

/// Una línea limpia y acotada para enseñar.
pub(crate) fn shown(v: &Value) -> String {
    cut(&display_line(v.as_str().unwrap_or("")), MAX_TEXT)
}

fn number(v: &Value) -> u32 {
    v.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0)
}

/// Nombre visible de un usuario: el global o el de usuario.
pub(crate) fn user_name(user: &Value) -> String {
    let global = shown(&user["global_name"]);
    if global.is_empty() {
        shown(&user["username"])
    } else {
        global
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Welcome {
    pub description: String,
    pub channels: Vec<(u64, String, String)>,
}

pub fn get_welcome(guild: u64) -> Request {
    request(Method::Get, format!("/guilds/{guild}/welcome-screen"), None)
}

pub fn parse_welcome(body: &[u8]) -> Option<Welcome> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let mut channels = Vec::new();
    for item in v["welcome_channels"].as_array()? {
        if let Some(id) = id_of(&item["channel_id"])
            && !channels.iter().any(|(c, _, _)| *c == id)
        {
            channels.push((
                id,
                shown(&item["description"]),
                cut(&shown(&item["emoji_name"]), 32),
            ));
            if channels.len() == 5 {
                break;
            }
        }
    }
    Some(Welcome {
        description: shown(&v["description"]),
        channels,
    })
}

pub fn get_counts(guild: u64) -> Request {
    request(
        Method::Get,
        format!("/guilds/{guild}?with_counts=true"),
        None,
    )
}

pub fn parse_counts(body: &[u8], guild: u64) -> Option<(Option<u64>, Option<u64>)> {
    let v: Value = serde_json::from_slice(body).ok()?;
    (id_of(&v["id"])? == guild).then(|| {
        (
            v["approximate_member_count"].as_u64(),
            v["approximate_presence_count"].as_u64(),
        )
    })
}

fn emoji_name(name: &str) -> bool {
    (2..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn create_emoji(guild: u64, name: &str, png: &str) -> Option<Request> {
    let name = name.trim();
    if !emoji_name(name) || !png.starts_with("data:image/png;base64,") || png.len() > 350_000 {
        return None;
    }
    Some(request(
        Method::Post,
        format!("/guilds/{guild}/emojis"),
        Some(json!({"name":name,"image":png})),
    ))
}

pub fn parse_created_emoji(body: &[u8]) -> Option<(u64, String)> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let name = v["name"].as_str()?;
    emoji_name(name).then_some((id_of(&v["id"])?, name.to_owned()))
}

pub fn delete_emoji(guild: u64, id: u64) -> Request {
    request(Method::Delete, format!("/guilds/{guild}/emojis/{id}"), None)
}

pub fn rename_emoji(guild: u64, id: u64, name: &str) -> Option<Request> {
    let name = name.trim();
    if id == 0 || !emoji_name(name) {
        return None;
    }
    Some(request(
        Method::Patch,
        format!("/guilds/{guild}/emojis/{id}"),
        Some(json!({"name":name})),
    ))
}

#[cfg(test)]
mod community_tests {
    use super::*;
    #[test]
    fn welcome_bounds_and_deduplicates() {
        let entries: Vec<_> = [0, 1, 1, 2, 3, 4, 5, 6]
            .iter()
            .map(|id| json!({"channel_id":id.to_string(),"description":"Reglas","emoji_name":"⭐"}))
            .collect();
        let body = json!({"description":null,"welcome_channels":entries}).to_string();
        let w = parse_welcome(body.as_bytes()).unwrap();
        assert_eq!(w.channels.len(), 5);
        assert_eq!(w.channels[0], (1, "Reglas".into(), "⭐".into()));
        assert_eq!(w.channels[4].0, 5);
        assert!(parse_welcome(b"{}").is_none());
        assert_eq!(get_welcome(10).path, "/guilds/10/welcome-screen");
    }

    #[test]
    fn counts_distinguish_unknown_from_zero() {
        let body = br#"{"id":"7","approximate_presence_count":0}"#;
        assert_eq!(parse_counts(body, 7), Some((None, Some(0))));
        assert_eq!(parse_counts(body, 8), None);
        assert_eq!(get_counts(7).path, "/guilds/7?with_counts=true");
    }

    #[test]
    fn emoji_only_changes_name() {
        assert_eq!(
            rename_emoji(7, 8, "casa_2").unwrap().body.as_deref(),
            Some(r#"{"name":"casa_2"}"#)
        );
        assert!(rename_emoji(7, 8, "a/b").is_none());
        assert!(rename_emoji(7, 8, "a").is_none());
        assert!(create_emoji(7, "casa", "https://example.invalid").is_none());
        assert_eq!(
            create_emoji(7, "casa", "data:image/png;base64,AA==")
                .unwrap()
                .path,
            "/guilds/7/emojis"
        );
        assert_eq!(
            parse_created_emoji(br#"{"name":"casa","id":"8"}"#),
            Some((8, "casa".into()))
        );
        let delete = delete_emoji(7, 8);
        assert_eq!(delete.path, "/guilds/7/emojis/8");
        assert_eq!(delete.method, Method::Delete);
        assert!(delete.body.is_none());
    }
}

/// Lo que se edita de un servidor (`GET /guilds/{id}`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuildInfo {
    pub id: u64,
    pub name: String,
    pub icon: Option<String>,
    pub system_channel: Option<u64>,
    pub system_flags: u32,
    pub afk_channel: Option<u64>,
    pub afk_timeout: u32,
    pub verification: u32,
    pub filter: u32,
    pub notifications: u32,
    /// Servidor de la comunidad: Discord exige verificación y filtro.
    pub community: bool,
}

pub fn get_guild(guild: u64) -> Request {
    request(Method::Get, format!("/guilds/{guild}"), None)
}

pub fn parse_guild(body: &[u8]) -> Option<GuildInfo> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let id = id_of(&v["id"])?;
    Some(GuildInfo {
        id,
        name: v["name"].as_str()?.to_owned(),
        icon: v["icon"].as_str().map(str::to_owned),
        system_channel: id_of(&v["system_channel_id"]),
        system_flags: number(&v["system_channel_flags"]),
        afk_channel: id_of(&v["afk_channel_id"]),
        afk_timeout: number(&v["afk_timeout"]),
        verification: number(&v["verification_level"]),
        filter: number(&v["explicit_content_filter"]),
        notifications: number(&v["default_message_notifications"]),
        community: v["features"]
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x == "COMMUNITY")),
    })
}

// --------------------------------------------------------------- guardado

/// `PATCH /guilds/{id}` solo con lo que cambió entre `old` y `new`.
/// `Ok(None)`: no hay cambios.
pub fn save_guild(
    old: &GuildInfo,
    new: &GuildInfo,
    icon: &IconChange,
) -> Result<Option<Request>, &'static str> {
    let name = if new.name == old.name {
        None
    } else {
        Some(guild_name(&new.name).ok_or(t!("El nombre debe tener entre 2 y 100 caracteres."))?)
    };
    let mut body = Map::new();
    let channel = |id: Option<u64>| id.map_or(Value::Null, |id| json!(id.to_string()));
    if new.system_channel != old.system_channel {
        body.insert("system_channel_id".into(), channel(new.system_channel));
    }
    if new.system_flags != old.system_flags {
        body.insert("system_channel_flags".into(), json!(new.system_flags));
    }
    if new.afk_channel != old.afk_channel {
        body.insert("afk_channel_id".into(), channel(new.afk_channel));
    }
    for (key, a, b) in [
        ("afk_timeout", old.afk_timeout, new.afk_timeout),
        ("verification_level", old.verification, new.verification),
        ("explicit_content_filter", old.filter, new.filter),
        (
            "default_message_notifications",
            old.notifications,
            new.notifications,
        ),
    ] {
        if a != b {
            body.insert(key.into(), json!(b));
        }
    }
    // El nombre y el icono los arma quien ya los sabe editar.
    let base = edit_guild(old.id, name.as_deref(), icon);
    if body.is_empty() {
        return Ok(base);
    }
    if let Some(Value::Object(m)) = base
        .and_then(|r| r.body)
        .and_then(|b| serde_json::from_str(&b).ok())
    {
        body.extend(m);
    }
    Ok(Some(request(
        Method::Patch,
        format!("/guilds/{}", old.id),
        Some(body.into()),
    )))
}

// ----------------------------------------------------------------- baneos

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ban {
    pub user: u64,
    pub name: String,
    pub username: String,
    pub reason: String,
}

/// Una página de baneos, por id de usuario ascendente, tras `after`.
pub fn get_bans(guild: u64, after: Option<u64>) -> Request {
    let mut r = request(Method::Get, format!("/guilds/{guild}/bans"), None);
    r.path.push_str(&format!("?limit={PAGE}"));
    if let Some(id) = after {
        r.path.push_str(&format!("&after={id}"));
    }
    r
}

pub fn parse_bans(body: &[u8]) -> Option<Vec<Ban>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let mut bans: Vec<Ban> = v
        .as_array()?
        .iter()
        .take(PAGE)
        .filter_map(|b| {
            Some(Ban {
                user: id_of(&b["user"]["id"])?,
                name: user_name(&b["user"]),
                username: shown(&b["user"]["username"]),
                reason: shown(&b["reason"]),
            })
        })
        .collect();
    bans.sort_by_key(|b| b.user);
    Some(bans)
}

/// `DELETE /guilds/{id}/bans/{usuario}`: desbanear.
pub fn unban(guild: u64, user: u64) -> Request {
    Request {
        // Un bucket por servidor, no uno por usuario.
        route: route_of(Method::Delete, &format!("/guilds/{guild}/bans/0")),
        ..request(Method::Delete, format!("/guilds/{guild}/bans/{user}"), None)
    }
}

// ----------------------------------------------------------- invitaciones

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub code: String,
    pub channel: String,
    pub inviter: String,
    pub uses: u32,
    /// 0: sin límite.
    pub max_uses: u32,
    /// `None`: no caduca.
    pub expires_ms: Option<u64>,
    pub temporary: bool,
}

pub fn get_invites(guild: u64) -> Request {
    request(Method::Get, format!("/guilds/{guild}/invites"), None)
}

pub fn parse_invites(body: &[u8]) -> Option<Vec<Invite>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    Some(
        v.as_array()?
            .iter()
            .filter_map(|i| {
                let code = i["code"].as_str()?;
                let max_age = i["max_age"].as_u64().unwrap_or(0);
                let created = i["created_at"]
                    .as_str()
                    .and_then(crate::model::parse_iso_ms);
                Some(Invite {
                    code: (invite_code(code).as_deref() == Some(code)).then(|| code.to_owned())?,
                    channel: shown(&i["channel"]["name"]),
                    inviter: user_name(&i["inviter"]),
                    uses: number(&i["uses"]),
                    max_uses: number(&i["max_uses"]),
                    expires_ms: i["expires_at"]
                        .as_str()
                        .and_then(crate::model::parse_iso_ms)
                        .or_else(|| {
                            (max_age > 0).then_some(created? + max_age.saturating_mul(1000))
                        }),
                    temporary: i["temporary"].as_bool().unwrap_or(false),
                })
            })
            .take(MAX_INVITES)
            .collect(),
    )
}

/// `DELETE /invites/{código}`. `None` si el código no lo parece.
pub fn revoke_invite(code: &str) -> Option<Request> {
    let code = invite_code(code)?;
    Some(Request {
        route: route_of(Method::Delete, "/invites/0"),
        ..request(Method::Delete, format!("/invites/{code}"), None)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> GuildInfo {
        parse_guild(
            br#"{"id":"10","name":"Casa","icon":"abc","system_channel_id":"11",
            "system_channel_flags":4,"afk_channel_id":null,"afk_timeout":300,
            "verification_level":1,"explicit_content_filter":2,
            "default_message_notifications":1,"features":["COMMUNITY"]}"#,
        )
        .unwrap()
    }

    #[test]
    fn guild_is_read() {
        let g = info();
        assert_eq!((g.system_channel, g.afk_channel), (Some(11), None));
        assert!(g.community);
        assert!(parse_guild(b"[]").is_none());
    }

    #[test]
    fn only_changes_are_sent() {
        let old = info();
        assert_eq!(save_guild(&old, &old, &IconChange::Keep), Ok(None));
        let mut new = old.clone();
        new.system_channel = None;
        new.verification = 3;
        new.system_flags |= 1 << 3;
        let r = save_guild(&old, &new, &IconChange::Remove)
            .unwrap()
            .unwrap();
        assert_eq!((r.method, r.path.as_str()), (Method::Patch, "/guilds/10"));
        assert_eq!(
            serde_json::from_str::<Value>(&r.body.unwrap()).unwrap(),
            json!({"system_channel_id": null, "system_channel_flags": 12,
                "verification_level": 3, "icon": null})
        );
        new.name = "x".into();
        assert!(save_guild(&old, &new, &IconChange::Keep).is_err());
    }

    #[test]
    fn bans_page_and_unban() {
        assert_eq!(get_bans(1, None).path, "/guilds/1/bans?limit=50");
        assert_eq!(get_bans(1, Some(9)).path, "/guilds/1/bans?limit=50&after=9");
        assert_eq!(get_bans(1, None).route, get_bans(1, Some(9)).route);
        let b = parse_bans(
            br#"[{"user":{"id":"7","username":"b"},"reason":null},
            {"user":{"id":"5","username":"a","global_name":"Ana"},"reason":"spam\nmucho"},{"user":{}}]"#,
        )
        .unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!((b[0].user, b[0].name.as_str()), (5, "Ana"));
        assert_eq!(b[0].reason, "spam mucho");
        let r = unban(1, 7);
        assert_eq!(
            (r.method, r.path.as_str()),
            (Method::Delete, "/guilds/1/bans/7")
        );
        assert_eq!(r.route, unban(1, 8).route);
    }

    #[test]
    fn invites_read_expiry_and_reject_odd_codes() {
        let l = parse_invites(
            br#"[{"code":"abc","channel":{"name":"general"},"inviter":{"username":"ana"},
            "uses":3,"max_uses":0,"max_age":60,"created_at":"1970-01-01T00:00:01+00:00"},
            {"code":"../x"},{"code":"def","max_age":0,"temporary":true}]"#,
        )
        .unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].expires_ms, Some(61_000));
        assert_eq!(l[1].expires_ms, None);
        assert!(l[1].temporary);
        assert_eq!(revoke_invite("abc").unwrap().path, "/invites/abc");
        assert!(revoke_invite("../guilds/1").is_none());
    }
}
