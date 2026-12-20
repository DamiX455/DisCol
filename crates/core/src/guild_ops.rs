//! Crear y gestionar servidores: crear uno, unirse con una invitación,
//! crear canales y categorías, editar el nombre y el icono, crear una
//! invitación y salir. Solo construye peticiones y lee respuestas: sin red.

use crate::rest::{Method, Request, route_of};
use crate::text::display_line;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Nombre de servidor: de 2 a 100 caracteres (límite de Discord).
pub const GUILD_NAME_MIN: usize = 2;
pub const GUILD_NAME_MAX: usize = 100;
/// Nombre de canal: de 1 a 100 caracteres.
pub const CHANNEL_NAME_MAX: usize = 100;
/// Lado del icono que se sube (Discord lo muestra como mucho a 128 px en
/// el carril; el original se recorta y se reescala antes).
pub const ICON_SIDE: u32 = 128;
/// Una invitación creada aquí dura 7 días y no tiene límite de usos, como
/// la opción por defecto del cliente oficial.
pub const INVITE_MAX_AGE: u32 = 7 * 24 * 60 * 60;

/// Tipo de canal que se puede crear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewChannel {
    Text,
    Voice,
    Category,
}

impl NewChannel {
    /// Número de tipo de Discord.
    pub fn type_number(self) -> u8 {
        match self {
            NewChannel::Text => 0,
            NewChannel::Voice => 2,
            NewChannel::Category => 4,
        }
    }

    /// Desde el número de la interfaz (0 texto, 2 voz, 4 categoría).
    pub fn from_number(n: i32) -> Option<Self> {
        Some(match n {
            0 => NewChannel::Text,
            2 => NewChannel::Voice,
            4 => NewChannel::Category,
            _ => return None,
        })
    }
}

/// El nombre limpio de un servidor (espacios de los lados fuera, sin
/// caracteres de control) o `None` si no cumple la longitud.
pub fn guild_name(input: &str) -> Option<String> {
    let name: String = input.trim().chars().filter(|c| !c.is_control()).collect();
    let n = name.chars().count();
    (GUILD_NAME_MIN..=GUILD_NAME_MAX)
        .contains(&n)
        .then_some(name)
}

/// El nombre de un canal nuevo como lo guardará Discord. Los de texto van
/// en minúsculas y con guiones en vez de espacios (el servidor hace lo
/// mismo; así la vista previa coincide). `None` si queda vacío.
pub fn channel_name(input: &str, kind: NewChannel) -> Option<String> {
    let clean: String = input.trim().chars().filter(|c| !c.is_control()).collect();
    let name: String = match kind {
        NewChannel::Text => clean
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase(),
        NewChannel::Voice | NewChannel::Category => {
            clean.split_whitespace().collect::<Vec<_>>().join(" ")
        }
    };
    let name: String = name.chars().take(CHANNEL_NAME_MAX).collect();
    (!name.is_empty()).then_some(name)
}

/// El código de una invitación a partir de lo que pegó el usuario:
/// `discord.gg/abc`, `https://discord.com/invite/abc?x=1`, el código solo…
/// `None` si no lo parece (solo letras, cifras y guiones; de 2 a 32).
pub fn invite_code(input: &str) -> Option<String> {
    let mut s = input.trim();
    // Esquema y «www.» sin distinguir mayúsculas (todo ASCII: los cortes
    // por bytes caen en límites de carácter).
    let strip = |s: &mut &str, prefix: &str| {
        if s.len() >= prefix.len()
            && s.is_char_boundary(prefix.len())
            && s[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            *s = &s[prefix.len()..];
        }
    };
    strip(&mut s, "https://");
    strip(&mut s, "http://");
    strip(&mut s, "www.");
    let lower = s.to_ascii_lowercase();
    for host in [
        "discord.gg/",
        "discord.com/invite/",
        "discordapp.com/invite/",
        "discord.com/invites/",
    ] {
        if lower.starts_with(host) {
            s = &s[host.len()..];
            break;
        }
    }
    // Lo que va detrás del código (consulta, ancla, barra final).
    let code = s.split(['?', '#']).next().unwrap_or("");
    let code = code.strip_suffix('/').unwrap_or(code);
    let ok = (2..=32).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    ok.then(|| code.to_owned())
}

/// Enlace público de una invitación (para el navegador o el portapapeles).
pub fn invite_url(code: &str) -> String {
    format!("https://discord.gg/{code}")
}

/// Petición con cuerpo JSON cuyo bucket es la ruta con los ids menores
/// normalizados ([`bucket_path`]).
/// Base de todas las de servidores: roles, baneos, AutoMod, auditoría…
pub fn request(method: Method, path: String, body: Option<Value>) -> Request {
    Request {
        route: route_of(method, &bucket_path(&path)),
        method,
        path,
        body: body.map(|b| b.to_string()),
    }
}

/// La ruta como clave de bucket: solo el primer id (servidor o canal, el
/// parámetro mayor de Discord) separa buckets; los de usuario, rol o regla
/// quedan en `{id}`. Así dos baneos seguidos comparten su límite y el
/// limitador no guarda una entrada por persona.
pub fn bucket_path(path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path);
    path.split('/')
        .enumerate()
        .map(|(i, part)| {
            let id = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            if id && i > 2 { "{id}" } else { part }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// `POST /guilds`: servidor nuevo con su nombre y, si se eligió, el icono
/// (data URI de un PNG de [`ICON_SIDE`] px). Discord le pone los canales
/// por defecto.
pub fn create_guild(name: &str, icon: Option<&str>) -> Request {
    request(
        Method::Post,
        "/guilds".into(),
        Some(json!({ "name": name, "icon": icon })),
    )
}

/// `GET /invites/{code}` con el número de miembros (vista previa).
pub fn get_invite(code: &str) -> Request {
    let mut r = request(Method::Get, format!("/invites/{code}"), None);
    r.path.push_str("?with_counts=true&with_expiration=true");
    r
}

/// `POST /invites/{code}`: unirse. Puede pedir captcha
/// ([`needs_captcha`]); nunca se intenta resolver.
pub fn accept_invite(code: &str) -> Request {
    request(Method::Post, format!("/invites/{code}"), Some(json!({})))
}

/// `POST /guilds/{id}/channels`: canal de texto o de voz (dentro de una
/// categoría si `parent` lo dice) o una categoría.
pub fn create_channel(guild: u64, name: &str, kind: NewChannel, parent: Option<u64>) -> Request {
    let mut body = Map::new();
    body.insert("name".into(), json!(name));
    body.insert("type".into(), json!(kind.type_number()));
    if let Some(p) = parent.filter(|_| kind != NewChannel::Category) {
        body.insert("parent_id".into(), json!(p.to_string()));
    }
    request(
        Method::Post,
        format!("/guilds/{guild}/channels"),
        Some(Value::Object(body)),
    )
}

/// Qué hacer con el icono al editar un servidor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconChange {
    Keep,
    Remove,
    /// Data URI del PNG nuevo.
    Set(String),
}

/// `PATCH /guilds/{id}` con lo que cambió. `None` si no cambia nada.
pub fn edit_guild(guild: u64, name: Option<&str>, icon: &IconChange) -> Option<Request> {
    let mut body = Map::new();
    if let Some(name) = name {
        body.insert("name".into(), json!(name));
    }
    match icon {
        IconChange::Keep => {}
        IconChange::Remove => {
            body.insert("icon".into(), Value::Null);
        }
        IconChange::Set(uri) => {
            body.insert("icon".into(), json!(uri));
        }
    }
    (!body.is_empty())
        .then(|| request(Method::Patch, format!("/guilds/{guild}"), Some(body.into())))
}

/// `POST /channels/{id}/invites`: invitación de 7 días sin límite de usos.
pub fn create_invite(channel: u64) -> Request {
    request(
        Method::Post,
        format!("/channels/{channel}/invites"),
        Some(json!({ "max_age": INVITE_MAX_AGE, "max_uses": 0, "temporary": false })),
    )
}

/// `DELETE /users/@me/guilds/{id}`: salir del servidor.
pub fn leave_guild(guild: u64) -> Request {
    request(
        Method::Delete,
        format!("/users/@me/guilds/{guild}"),
        Some(json!({ "lurking": false })),
    )
}

// ------------------------------------------------------------- respuestas

/// Discord pide un captcha (respuesta con `captcha_key` o
/// `captcha_sitekey`).
pub fn needs_captcha(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| {
            let o = v.as_object()?;
            Some(o.contains_key("captcha_key") || o.contains_key("captcha_sitekey"))
        })
        .unwrap_or(false)
}

/// El servidor exige la verificación en dos pasos para moderar: el 401 de
/// Discord con el código 60003. No es una sesión caducada.
pub fn needs_two_factor(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body).is_ok_and(|v| v["code"] == 60003)
}

/// Vista previa de una invitación.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitePreview {
    pub code: String,
    /// `None` en la invitación a un grupo (no es un servidor).
    pub guild_id: Option<u64>,
    pub name: String,
    pub icon: Option<String>,
    pub members: Option<u64>,
    pub online: Option<u64>,
}

#[derive(Deserialize)]
struct RawInvite {
    code: Option<String>,
    guild: Option<RawInviteGuild>,
    channel: Option<RawInviteChannel>,
    approximate_member_count: Option<u64>,
    approximate_presence_count: Option<u64>,
}

#[derive(Deserialize)]
struct RawInviteGuild {
    id: String,
    name: Option<String>,
    icon: Option<String>,
}

#[derive(Deserialize)]
struct RawInviteChannel {
    name: Option<String>,
}

/// Un nombre que se puede enseñar: una línea, sin controles, recortado.
fn shown_name(name: &str) -> String {
    display_line(name).chars().take(GUILD_NAME_MAX).collect()
}

/// Lee la respuesta de [`get_invite`].
pub fn parse_invite(body: &[u8]) -> Option<InvitePreview> {
    let raw: RawInvite = serde_json::from_slice(body).ok()?;
    let code = raw.code.filter(|c| invite_code(c).as_deref() == Some(c))?;
    let (guild_id, name, icon) = match raw.guild {
        Some(g) => (
            Some(g.id.parse().ok()?),
            g.name.as_deref().map(shown_name).unwrap_or_default(),
            g.icon.filter(|h| valid_hash(h)),
        ),
        None => (
            None,
            raw.channel
                .and_then(|c| c.name)
                .as_deref()
                .map(shown_name)
                .unwrap_or_default(),
            None,
        ),
    };
    let name = if name.is_empty() {
        t!("Grupo sin nombre").to_owned()
    } else {
        name
    };
    Some(InvitePreview {
        code,
        guild_id,
        name,
        icon,
        members: raw.approximate_member_count,
        online: raw.approximate_presence_count,
    })
}

fn valid_hash(h: &str) -> bool {
    (1..=40).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// «1.234 miembros · 56 en línea» (separador de miles del idioma).
pub fn member_counts(members: Option<u64>, online: Option<u64>) -> String {
    let mut parts = Vec::new();
    if let Some(o) = online {
        parts.push(tf!("{} en línea", thousands(o)));
    }
    if let Some(m) = members {
        parts.push(format!(
            "{} {}",
            thousands(m),
            if m == 1 {
                t!("miembro")
            } else {
                t!("miembros")
            }
        ));
    }
    parts.join(" · ")
}

pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(crate::idioma::separadores().0);
        }
        out.push(ch);
    }
    out
}

#[derive(Deserialize)]
struct WithId {
    id: String,
}

/// Id del servidor creado (respuesta de [`create_guild`]) o del canal
/// creado (de [`create_channel`]).
pub fn created_id(body: &[u8]) -> Option<u64> {
    serde_json::from_slice::<WithId>(body).ok()?.id.parse().ok()
}

/// Id del servidor al que se entró (respuesta de [`accept_invite`]).
pub fn joined_guild(body: &[u8]) -> Option<u64> {
    #[derive(Deserialize)]
    struct Joined {
        guild_id: Option<String>,
        guild: Option<WithId>,
    }
    let j: Joined = serde_json::from_slice(body).ok()?;
    j.guild_id.or(j.guild.map(|g| g.id))?.parse().ok()
}

/// Código de la invitación creada (respuesta de [`create_invite`]).
pub fn created_invite(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Created {
        code: String,
    }
    let c: Created = serde_json::from_slice(body).ok()?;
    invite_code(&c.code).filter(|code| *code == c.code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(r: &Request) -> Value {
        serde_json::from_str(r.body.as_deref().unwrap()).unwrap()
    }

    #[test]
    fn invite_codes_from_links_and_bare_codes() {
        for (input, code) in [
            ("abc123", "abc123"),
            ("  discord.gg/Rust  ", "Rust"),
            ("https://discord.gg/rust-lang", "rust-lang"),
            ("http://www.discord.gg/xyz?event=1", "xyz"),
            ("https://discord.com/invite/AbC9/", "AbC9"),
            ("https://discordapp.com/invite/old#x", "old"),
            ("HTTPS://DISCORD.GG/Mixed", "Mixed"),
        ] {
            assert_eq!(invite_code(input).as_deref(), Some(code), "{input}");
        }
        for bad in [
            "",
            "a",
            "https://evil.example/abc",
            "discord.gg/",
            "abc def",
            "abc/../x",
            "../../users/@me",
            "ñandú",
            &"x".repeat(33),
        ] {
            assert_eq!(invite_code(bad), None, "{bad}");
        }
        assert_eq!(invite_url("abc"), "https://discord.gg/abc");
    }

    #[test]
    fn names_are_trimmed_and_checked() {
        assert_eq!(guild_name("  Mi casa  ").as_deref(), Some("Mi casa"));
        assert_eq!(guild_name("a"), None);
        assert_eq!(guild_name(" \t "), None);
        assert_eq!(guild_name(&"x".repeat(101)), None);
        assert_eq!(guild_name("a\u{7}b").as_deref(), Some("ab"));
        assert_eq!(
            channel_name("  Hola   Mundo ", NewChannel::Text).as_deref(),
            Some("hola-mundo")
        );
        assert_eq!(
            channel_name(" Sala  de  estar ", NewChannel::Voice).as_deref(),
            Some("Sala de estar")
        );
        assert_eq!(channel_name("   ", NewChannel::Category), None);
        assert_eq!(
            channel_name(&"y".repeat(150), NewChannel::Text)
                .unwrap()
                .chars()
                .count(),
            CHANNEL_NAME_MAX
        );
    }

    #[test]
    fn requests_have_the_right_shape() {
        let r = create_guild("Casa", Some("data:image/png;base64,AA=="));
        assert_eq!((r.method, r.path.as_str()), (Method::Post, "/guilds"));
        assert_eq!(body(&r)["name"], "Casa");
        assert_eq!(body(&r)["icon"], "data:image/png;base64,AA==");
        assert!(body(&create_guild("Casa", None))["icon"].is_null());

        let r = get_invite("abc");
        assert_eq!(r.method, Method::Get);
        assert_eq!(r.path, "/invites/abc?with_counts=true&with_expiration=true");
        assert_eq!(r.body, None);
        assert_eq!(r.route.as_str(), "GET /invites/abc");

        let r = accept_invite("abc");
        assert_eq!((r.method, r.path.as_str()), (Method::Post, "/invites/abc"));
        assert_eq!(body(&r), json!({}));

        let r = create_channel(5, "general", NewChannel::Text, Some(7));
        assert_eq!(r.path, "/guilds/5/channels");
        assert_eq!(body(&r), json!({"name":"general","type":0,"parent_id":"7"}));
        let r = create_channel(5, "Juegos", NewChannel::Category, Some(7));
        assert_eq!(body(&r), json!({"name":"Juegos","type":4}));
        let r = create_channel(5, "Sala", NewChannel::Voice, None);
        assert_eq!(body(&r), json!({"name":"Sala","type":2}));

        assert_eq!(edit_guild(5, None, &IconChange::Keep), None);
        let r = edit_guild(5, Some("Nuevo"), &IconChange::Remove).unwrap();
        assert_eq!((r.method, r.path.as_str()), (Method::Patch, "/guilds/5"));
        assert_eq!(body(&r), json!({"name":"Nuevo","icon":null}));
        let r = edit_guild(5, None, &IconChange::Set("data:x".into())).unwrap();
        assert_eq!(body(&r), json!({"icon":"data:x"}));

        let r = create_invite(9);
        assert_eq!(r.path, "/channels/9/invites");
        assert_eq!(body(&r)["max_age"], INVITE_MAX_AGE);
        assert_eq!(body(&r)["max_uses"], 0);
        assert_eq!(r.route.channel(), "9");

        let r = leave_guild(5);
        assert_eq!(
            (r.method, r.path.as_str()),
            (Method::Delete, "/users/@me/guilds/5")
        );
    }

    #[test]
    fn captcha_answers_are_detected() {
        assert!(needs_captcha(
            br#"{"captcha_key":["captcha-required"],"captcha_sitekey":"x","captcha_service":"hcaptcha"}"#
        ));
        assert!(needs_captcha(br#"{"captcha_sitekey":"x"}"#));
        assert!(!needs_captcha(
            br#"{"message":"Unknown Invite","code":10006}"#
        ));
        assert!(!needs_captcha(b"not json"));
    }

    #[test]
    fn invite_preview_is_read() {
        let p = parse_invite(
            br#"{"code":"rust","guild":{"id":"42","name":"Rust\nES","icon":"a_abc"},
                "approximate_member_count":12345,"approximate_presence_count":678}"#,
        )
        .unwrap();
        assert_eq!(p.code, "rust");
        assert_eq!(p.guild_id, Some(42));
        assert_eq!(p.name, "Rust ES");
        assert_eq!(p.icon.as_deref(), Some("a_abc"));
        assert_eq!(
            member_counts(p.members, p.online),
            "678 en línea · 12.345 miembros"
        );
        // Un grupo: sin servidor, con el nombre del canal.
        let g = parse_invite(br#"{"code":"grp","channel":{"name":"Amigos","type":3}}"#).unwrap();
        assert_eq!((g.guild_id, g.name.as_str()), (None, "Amigos"));
        // Código ajeno o roto: no se acepta.
        assert_eq!(parse_invite(br#"{"code":"../x","guild":{"id":"1"}}"#), None);
        assert_eq!(parse_invite(br#"{"code":"ok","guild":{"id":"x"}}"#), None);
        let bad_icon = parse_invite(br#"{"code":"ok","guild":{"id":"1","icon":"../../a"}}"#);
        assert_eq!(bad_icon.unwrap().icon, None);
        assert_eq!(member_counts(Some(1), None), "1 miembro");
        assert_eq!(member_counts(None, None), "");
        assert_eq!(thousands(1_000_000), "1.000.000");
        assert_eq!(thousands(999), "999");
    }

    #[test]
    fn created_ids_and_codes_are_read() {
        assert_eq!(created_id(br#"{"id":"77","name":"x"}"#), Some(77));
        assert_eq!(created_id(b"{}"), None);
        assert_eq!(
            joined_guild(br#"{"guild_id":"5","new_member":true}"#),
            Some(5)
        );
        assert_eq!(joined_guild(br#"{"guild":{"id":"6"}}"#), Some(6));
        assert_eq!(joined_guild(br#"{"code":"x"}"#), None);
        assert_eq!(
            created_invite(br#"{"code":"AbC12"}"#).as_deref(),
            Some("AbC12")
        );
        assert_eq!(created_invite(br#"{"code":"a/b"}"#), None);
        assert_eq!(NewChannel::from_number(2), Some(NewChannel::Voice));
        assert_eq!(NewChannel::from_number(3), None);
    }

    #[test]
    fn two_factor_is_told_from_a_dead_session() {
        assert!(needs_two_factor(br#"{"message":"x","code":60003}"#));
        assert!(!needs_two_factor(
            br#"{"message":"401: Unauthorized","code":0}"#
        ));
        assert!(!needs_two_factor(b"no"));
    }
}
