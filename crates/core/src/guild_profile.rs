//! Perfil propio en un servidor: apodo, avatar, banner, biografía y
//! pronombres distintos de los globales. Sin red.
//!
//! - `PATCH /guilds/{id}/members/@me`: `nick` y `avatar`.
//! - `PATCH /guilds/{id}/profile/@me`: `bio`, `pronouns` y `banner`.
//!
//! El avatar, el banner y la biografía por servidor son de Nitro: sin él
//! no se mandan nunca.

use crate::guild_ops::request;
use crate::profile::{
    ImageChange, MAX_BIO, MAX_PRONOUNS, ProfileError, get_profile, image_value, parse_profile,
    valid_hash,
};
use crate::rest::{Method, Request};
use serde_json::{Map, Value, json};

pub const MAX_NICK: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuildProfile {
    pub nick: String,
    pub bio: String,
    pub pronouns: String,
    /// Hashes propios del servidor; `None`: se ve el global.
    pub avatar: Option<String>,
    pub banner: Option<String>,
    /// Lo global, para enseñar lo que se verá si se deja vacío.
    pub global: GlobalLook,
    /// Nitro completo (`premium_type` 2); `None` si Discord no lo dice.
    pub nitro: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlobalLook {
    pub name: String,
    pub username: String,
    pub avatar: Option<String>,
    pub banner: Option<String>,
    pub bio: String,
    pub pronouns: String,
}

/// `GET /users/{yo}/profile?guild_id=…`.
pub fn get(guild: u64, me: u64) -> Request {
    let mut r = get_profile(me);
    r.path.push_str(&format!("&guild_id={guild}"));
    r
}

pub fn parse(body: &[u8]) -> Option<GuildProfile> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let global = parse_profile(body)?;
    let text =
        |v: &Value, max: usize| -> String { v.as_str().unwrap_or("").chars().take(max).collect() };
    let hash = |v: &Value| v.as_str().filter(|h| valid_hash(h)).map(str::to_owned);
    let (member, profile) = (&v["guild_member"], &v["guild_member_profile"]);
    let bio = text(&profile["bio"], MAX_BIO);
    Some(GuildProfile {
        nick: text(&member["nick"], MAX_NICK),
        bio: if bio.is_empty() {
            text(&member["bio"], MAX_BIO)
        } else {
            bio
        },
        pronouns: text(&profile["pronouns"], MAX_PRONOUNS),
        avatar: hash(&member["avatar"]),
        banner: hash(&profile["banner"]).or_else(|| hash(&member["banner"])),
        nitro: v["premium_type"].as_u64().map(|t| t == 2),
        global: GlobalLook {
            name: if global.fields.global_name.is_empty() {
                global.username.clone()
            } else {
                global.fields.global_name
            },
            username: global.username,
            avatar: global.avatar,
            banner: global.banner,
            bio: global.fields.bio,
            pronouns: global.fields.pronouns,
        },
    })
}

/// Los textos editados y las imágenes nuevas.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuildProfileSave {
    pub nick: String,
    pub bio: String,
    pub pronouns: String,
    pub avatar: ImageChange,
    pub banner: ImageChange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    NickTooLong,
    Nitro,
    Profile(ProfileError),
}

impl SaveError {
    pub fn text(&self) -> &'static str {
        match self {
            SaveError::NickTooLong => t!("El apodo tiene más de 32 caracteres."),
            SaveError::Nitro => {
                t!("El avatar, el banner y la biografía por servidor necesitan Discord Nitro.")
            }
            SaveError::Profile(e) => e.text(),
        }
    }
}

/// La petición del miembro y la del perfil; `None` si ahí no cambió nada.
pub type SaveRequests = (Option<Request>, Option<Request>);

/// Las peticiones que guardan los cambios.
pub fn save(
    guild: u64,
    old: &GuildProfile,
    new: &GuildProfileSave,
    nitro: bool,
) -> Result<SaveRequests, SaveError> {
    let (nick, pronouns) = (new.nick.trim(), new.pronouns.trim());
    if nick.chars().count() > MAX_NICK {
        return Err(SaveError::NickTooLong);
    }
    if new.bio.chars().count() > MAX_BIO {
        return Err(SaveError::Profile(ProfileError::BioTooLong));
    }
    if pronouns.chars().count() > MAX_PRONOUNS {
        return Err(SaveError::Profile(ProfileError::PronounsTooLong));
    }
    let avatar = image_value(&new.avatar).map_err(SaveError::Profile)?;
    let banner = image_value(&new.banner).map_err(SaveError::Profile)?;
    if !nitro && (avatar.is_some() || banner.is_some() || new.bio != old.bio) {
        return Err(SaveError::Nitro);
    }
    let mut member = Map::new();
    if nick != old.nick.trim() {
        // Vacío: se vuelve al nombre global.
        member.insert("nick".into(), json!(nick));
    }
    if let Some(v) = avatar {
        member.insert("avatar".into(), v);
    }
    let mut profile = Map::new();
    if new.bio != old.bio {
        profile.insert("bio".into(), json!(new.bio));
    }
    if pronouns != old.pronouns.trim() {
        profile.insert("pronouns".into(), json!(pronouns));
    }
    if let Some(v) = banner {
        profile.insert("banner".into(), v);
    }
    let patch = |tail: &str, m: Map<String, Value>| {
        (!m.is_empty()).then(|| {
            request(
                Method::Patch,
                format!("/guilds/{guild}/{tail}"),
                Some(m.into()),
            )
        })
    };
    Ok((patch("members/@me", member), patch("profile/@me", profile)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &[u8] = br#"{"user":{"id":"1","username":"yo","global_name":"Yo","avatar":"aa"},
        "user_profile":{"bio":"global","pronouns":"el"},"premium_type":2,
        "guild_member":{"nick":"Jefe","avatar":"a_0b","banner":null},
        "guild_member_profile":{"guild_id":"5","bio":"aqui","pronouns":"","banner":"cc"}}"#;

    #[test]
    fn reads_the_server_profile_and_the_global_one() {
        assert!(get(5, 1).path.ends_with("&guild_id=5"));
        let p = parse(BODY).unwrap();
        assert_eq!((p.nick.as_str(), p.bio.as_str()), ("Jefe", "aqui"));
        assert_eq!(p.avatar.as_deref(), Some("a_0b"));
        assert_eq!(p.banner.as_deref(), Some("cc"));
        assert_eq!(p.global.name, "Yo");
        assert_eq!(p.nitro, Some(true));
        // Sin miembro ni perfil de servidor: todo vacío.
        let p = parse(br#"{"user":{"username":"yo"}}"#).unwrap();
        assert_eq!(p.nick, "");
        assert_eq!((p.nitro, p.global.name.as_str()), (None, "yo"));
    }

    #[test]
    fn saves_only_changes_in_their_endpoints() {
        let old = parse(BODY).unwrap();
        let same = GuildProfileSave {
            nick: old.nick.clone(),
            bio: old.bio.clone(),
            pronouns: old.pronouns.clone(),
            ..Default::default()
        };
        assert_eq!(save(5, &old, &same, true), Ok((None, None)));
        let new = GuildProfileSave {
            nick: " ".into(),
            pronouns: "ella".into(),
            avatar: ImageChange::Remove,
            ..same.clone()
        };
        let (m, p) = save(5, &old, &new, true).unwrap();
        let (m, p) = (m.unwrap(), p.unwrap());
        assert_eq!(m.path, "/guilds/5/members/@me");
        assert_eq!(m.body.unwrap(), r#"{"avatar":null,"nick":""}"#);
        assert_eq!(p.path, "/guilds/5/profile/@me");
        assert_eq!(p.body.unwrap(), r#"{"pronouns":"ella"}"#);
        // Sin Nitro: el apodo y los pronombres sí; lo demás, no.
        assert_eq!(save(5, &old, &new, false), Err(SaveError::Nitro));
        let free = GuildProfileSave {
            avatar: ImageChange::Keep,
            ..new
        };
        assert!(save(5, &old, &free, false).is_ok());
        let long = GuildProfileSave {
            nick: "x".repeat(33),
            ..same
        };
        assert_eq!(save(5, &old, &long, true), Err(SaveError::NickTooLong));
    }
}
