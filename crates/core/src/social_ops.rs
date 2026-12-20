//! Amigos, grupos de MD y bandeja de menciones: peticiones y lectura de
//! respuestas, sin red.

use crate::guild_ops::IconChange;
use crate::model::User;
use crate::rest::{Method, Request, route_of};
use crate::text::cut;
use compact_str::CompactString;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Un grupo son 10 personas con nosotros dentro.
pub const MAX_GROUP_OTHERS: usize = 9;
/// Nombre de un grupo y apodo de un amigo.
pub const MAX_GROUP_NAME: usize = 100;
pub const MAX_NICK: usize = 32;
/// Menciones por página.
pub const MENTIONS_PAGE: usize = 25;
/// Mensajes de la vista previa de un canal sin leer.
pub const PREVIEW_MESSAGES: usize = 3;
/// Texto de un mensaje de la bandeja (caracteres).
const TEXT_CHARS: usize = 400;

fn request(method: Method, path: String, tail: &str, body: Option<Value>) -> Request {
    Request {
        method,
        route: route_of(method, tail),
        path,
        body: body.map(|b| b.to_string()),
    }
}

const RELATION: &str = "/users/@me/relationships/{id}";

/// Nombre de usuario escrito en «Añadir amigo», limpio: sin «@» ni espacios
/// y en minúsculas. También vale el formato antiguo `Nombre#1234`.
pub fn parse_username(text: &str) -> Result<(String, Option<u16>), &'static str> {
    let text = text.trim().trim_start_matches('@').trim();
    if text.is_empty() {
        return Err(t!("Escribe un nombre de usuario."));
    }
    if let Some((name, tag)) = text.rsplit_once('#') {
        let tag = tag
            .parse::<u16>()
            .ok()
            .filter(|t| (1..10_000).contains(t) && tag.len() == 4)
            .ok_or(t!("Tras «#» van cuatro cifras."))?;
        if !(2..=32).contains(&name.trim().chars().count()) {
            return Err(t!("Ese nombre de usuario no es válido."));
        }
        return Ok((name.trim().to_owned(), Some(tag)));
    }
    let name = text.to_lowercase();
    let ok = (2..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_'));
    if !ok {
        return Err(t!(
            "Es el nombre de usuario, no el que se muestra: letras sin acento, números, «.» y «_»."
        ));
    }
    Ok((name, None))
}

/// Enviar una solicitud de amistad por nombre de usuario.
pub fn add_friend(name: &str, tag: Option<u16>) -> Request {
    let path = "/users/@me/relationships";
    let body = json!({ "username": name, "discriminator": tag });
    request(Method::Post, path.into(), path, Some(body))
}

/// Aceptar la solicitud de alguien, o mandársela.
pub fn befriend(user: u64) -> Request {
    let path = format!("/users/@me/relationships/{user}");
    request(Method::Put, path, RELATION, Some(json!({})))
}

pub fn block(user: u64) -> Request {
    let path = format!("/users/@me/relationships/{user}");
    request(Method::Put, path, RELATION, Some(json!({ "type": 2 })))
}

/// Eliminar a un amigo, rechazar o cancelar una solicitud, o desbloquear:
/// para Discord es lo mismo.
pub fn remove_relation(user: u64) -> Request {
    let path = format!("/users/@me/relationships/{user}");
    request(Method::Delete, path, RELATION, None)
}

/// Apodo de un amigo; vacío lo quita.
pub fn friend_nick(user: u64, nick: &str) -> Request {
    let nick: String = nick.trim().chars().take(MAX_NICK).collect();
    let nick = (!nick.is_empty()).then_some(nick);
    let path = format!("/users/@me/relationships/{user}");
    request(
        Method::Patch,
        path,
        RELATION,
        Some(json!({ "nickname": nick })),
    )
}

/// Por qué Discord no aceptó la solicitud, en español.
pub fn friend_reason(text: &str) -> Option<&'static str> {
    let t = text.to_ascii_lowercase();
    Some(
        if t.contains("no users with") || t.contains("unknown user") {
            t!("no existe nadie con ese nombre de usuario.")
        } else if t.contains("to self") {
            t!("no puedes mandarte una solicitud a ti.")
        } else if t.contains("already friends") {
            t!("ya sois amigos.")
        } else if t.contains("max number of friends") || t.contains("maximum number of friends") {
            t!("alguno de los dos ya no puede tener más amigos.")
        } else if t.contains("disabled") || t.contains("not accepting") || t.contains("blocked") {
            t!("esa persona no acepta solicitudes tuyas.")
        } else {
            return None;
        },
    )
}

// ------------------------------------------------------------------ grupos

/// Crear un grupo con estas personas (sin nosotros).
pub fn create_group(people: &[u64]) -> Request {
    let path = "/users/@me/channels";
    let ids: Vec<String> = people
        .iter()
        .take(MAX_GROUP_OTHERS)
        .map(u64::to_string)
        .collect();
    let body = json!({ "recipients": ids });
    request(Method::Post, path.into(), path, Some(body))
}

fn recipient(method: Method, channel: u64, user: u64) -> Request {
    let path = format!("/channels/{channel}/recipients/{user}");
    let tail = format!("/channels/{channel}/recipients/{{id}}");
    request(method, path, &tail, None)
}

pub fn add_recipient(channel: u64, user: u64) -> Request {
    recipient(Method::Put, channel, user)
}

pub fn remove_recipient(channel: u64, user: u64) -> Request {
    recipient(Method::Delete, channel, user)
}

/// Nombre (vacío lo quita) e icono de un grupo. `None`: nada que cambiar.
pub fn edit_group(channel: u64, name: Option<&str>, icon: &IconChange) -> Option<Request> {
    let mut body = Map::new();
    if let Some(name) = name {
        let name: String = name.trim().chars().take(MAX_GROUP_NAME).collect();
        body.insert("name".into(), json!((!name.is_empty()).then_some(name)));
    }
    match icon {
        IconChange::Keep => {}
        IconChange::Set(uri) => {
            body.insert("icon".into(), json!(uri));
        }
        IconChange::Remove => {
            body.insert("icon".into(), Value::Null);
        }
    }
    (!body.is_empty()).then(|| patch_channel(channel, Value::Object(body)))
}

/// Dar la propiedad del grupo a otra persona.
pub fn transfer_group(channel: u64, owner: u64) -> Request {
    patch_channel(channel, json!({ "owner": owner.to_string() }))
}

fn patch_channel(channel: u64, body: Value) -> Request {
    let path = format!("/channels/{channel}");
    request(Method::Patch, path.clone(), &path, Some(body))
}

/// Salir de un grupo; `silent`: sin el mensaje «X ha salido».
pub fn leave_group(channel: u64, silent: bool) -> Request {
    let tail = format!("/channels/{channel}");
    let path = format!("{tail}?silent={silent}");
    request(Method::Delete, path, &tail, None)
}

// ----------------------------------------------------------------- bandeja

/// Qué menciones se piden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MentionFilter {
    pub everyone: bool,
    pub roles: bool,
}

impl Default for MentionFilter {
    fn default() -> Self {
        Self {
            everyone: true,
            roles: true,
        }
    }
}

pub fn mentions(filter: MentionFilter, before: Option<u64>) -> Request {
    let tail = "/users/@me/mentions";
    let mut path = format!(
        "{tail}?limit={MENTIONS_PAGE}&roles={}&everyone={}",
        filter.roles, filter.everyone
    );
    if let Some(id) = before {
        path.push_str(&format!("&before={id}"));
    }
    request(Method::Get, path, tail, None)
}

/// Quitar una mención de la bandeja (el mensaje sigue en su canal).
pub fn remove_mention(message: u64) -> Request {
    let path = format!("/users/@me/mentions/{message}");
    request(Method::Delete, path, "/users/@me/mentions/{id}", None)
}

/// Los últimos mensajes de un canal sin leer.
pub fn preview(channel: u64) -> Request {
    let tail = format!("/channels/{channel}/messages");
    let path = format!("{tail}?limit={PREVIEW_MESSAGES}");
    request(Method::Get, path, &tail, None)
}

/// Un mensaje de la bandeja, con el contenido aún en formato de Discord
/// (quien lo pinta conoce los nombres) y ya recortado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxMessage {
    pub id: u64,
    pub channel: u64,
    pub author_id: u64,
    pub author: CompactString,
    pub avatar: Option<CompactString>,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxPage {
    /// Del más reciente al más antiguo.
    pub messages: Vec<InboxMessage>,
    /// Desde dónde pedir la siguiente; `None`: no hay más.
    pub next: Option<u64>,
}

#[derive(Deserialize)]
struct RawInbox {
    #[serde(deserialize_with = "crate::model::snowflake::deserialize")]
    id: u64,
    #[serde(deserialize_with = "crate::model::snowflake::deserialize")]
    channel_id: u64,
    #[serde(default)]
    content: String,
    author: User,
    #[serde(default)]
    attachments: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    embeds: Vec<serde::de::IgnoredAny>,
}

/// Lee una página de menciones o una vista previa. `None` si no se entiende.
pub fn parse_inbox(body: &[u8], page: usize) -> Option<InboxPage> {
    let list: Vec<Value> = serde_json::from_slice(body).ok()?;
    let full = list.len() >= page;
    let messages: Vec<InboxMessage> = list
        .into_iter()
        .take(page)
        .filter_map(|m| serde_json::from_value::<RawInbox>(m).ok())
        .map(|m| InboxMessage {
            id: m.id,
            channel: m.channel_id,
            author_id: m.author.id,
            author: m.author.display_name().into(),
            avatar: m.author.avatar,
            text: if !m.content.trim().is_empty() {
                cut(&m.content, TEXT_CHARS)
            } else if !m.attachments.is_empty() {
                t!("(archivo adjunto)").into()
            } else if !m.embeds.is_empty() {
                t!("(contenido incrustado)").into()
            } else {
                t!("(sin texto)").into()
            },
        })
        .collect();
    let next = messages
        .iter()
        .map(|m| m.id)
        .min()
        .filter(|_| full && page > 1);
    Some(InboxPage { messages, next })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(r: &Request) -> Value {
        serde_json::from_str(r.body.as_deref().unwrap()).unwrap()
    }

    #[test]
    fn usernames_are_cleaned_and_checked() {
        assert_eq!(parse_username(" @Ana.B_1 "), Ok(("ana.b_1".into(), None)));
        assert_eq!(parse_username("Ana B#0042"), Ok(("Ana B".into(), Some(42))));
        for bad in [
            "",
            "  @ ",
            "a",
            "ana b",
            "añil",
            "ana#12",
            "ana#0000",
            &"x".repeat(33),
        ] {
            assert!(parse_username(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn relation_requests() {
        let r = add_friend("ana", None);
        assert_eq!(
            (r.method, r.path.as_str()),
            (Method::Post, "/users/@me/relationships")
        );
        assert_eq!(body(&r), json!({"username": "ana", "discriminator": null}));
        assert_eq!(body(&add_friend("Ana", Some(42)))["discriminator"], 42);
        assert_eq!(body(&befriend(5)), json!({}));
        assert_eq!(body(&block(5)), json!({"type": 2}));
        let r = remove_relation(5);
        assert_eq!(
            (r.method, r.path.as_str()),
            (Method::Delete, "/users/@me/relationships/5")
        );
        // Todas las personas comparten el cubo del limitador.
        assert_eq!(block(5).route, befriend(6).route);
        assert_eq!(body(&friend_nick(5, " Ani ")), json!({"nickname": "Ani"}));
        assert_eq!(body(&friend_nick(5, "  ")), json!({"nickname": null}));
        let long = body(&friend_nick(5, &"x".repeat(80)));
        assert_eq!(long["nickname"].as_str().unwrap().len(), MAX_NICK);
    }

    #[test]
    fn friend_refusals_are_explained() {
        let found = friend_reason("No users with DiscordTag exist");
        assert_eq!(found, Some("no existe nadie con ese nombre de usuario."));
        assert!(friend_reason("Cannot send friend request to self").is_some());
        assert!(friend_reason("Incoming friend requests disabled.").is_some());
        assert_eq!(friend_reason("otra cosa"), None);
    }

    #[test]
    fn group_requests() {
        let many: Vec<u64> = (1..=20).collect();
        let r = body(&create_group(&many));
        assert_eq!(r["recipients"].as_array().unwrap().len(), MAX_GROUP_OTHERS);
        assert_eq!(r["recipients"][0], "1");
        assert_eq!(add_recipient(8, 2).path, "/channels/8/recipients/2");
        assert_eq!(remove_recipient(8, 2).method, Method::Delete);
        assert_eq!(remove_recipient(8, 2).route.channel(), "8");
        assert_eq!(edit_group(8, None, &IconChange::Keep), None);
        let r = edit_group(8, Some("  "), &IconChange::Remove).unwrap();
        assert_eq!(body(&r), json!({"name": null, "icon": null}));
        let r = edit_group(8, Some("Equipo"), &IconChange::Set("data:x".into())).unwrap();
        assert_eq!(body(&r), json!({"name": "Equipo", "icon": "data:x"}));
        assert_eq!(body(&transfer_group(8, 3)), json!({"owner": "3"}));
        assert_eq!(leave_group(8, true).path, "/channels/8?silent=true");
        assert_eq!(leave_group(8, false).route, leave_group(8, true).route);
    }

    #[test]
    fn inbox_requests() {
        let only_me = MentionFilter {
            everyone: false,
            roles: false,
        };
        assert_eq!(
            mentions(only_me, Some(9)).path,
            "/users/@me/mentions?limit=25&roles=false&everyone=false&before=9"
        );
        assert!(
            mentions(MentionFilter::default(), None)
                .path
                .ends_with("&roles=true&everyone=true")
        );
        assert_eq!(remove_mention(7).path, "/users/@me/mentions/7");
        assert_eq!(preview(5).path, "/channels/5/messages?limit=3");
    }

    #[test]
    fn inbox_pages_are_lenient_and_know_when_they_end() {
        let m = |id: u64, content: &str, files: usize| {
            json!({"id": id.to_string(), "channel_id": "5", "content": content,
                "author": {"id": "2", "username": "ana", "global_name": "Ana", "avatar": "c0"},
                "attachments": vec![json!({"id": "1"}); files], "embeds": []})
        };
        let list = json!([m(30, "hola <@1>", 0), {"id": "roto"}, m(10, " ", 1)]);
        let body = list.to_string();
        let p = parse_inbox(body.as_bytes(), 3).unwrap();
        assert_eq!(p.messages.len(), 2);
        assert_eq!(p.messages[0].author, "Ana");
        assert_eq!(p.messages[0].text, "hola <@1>");
        assert_eq!(p.messages[1].text, "(archivo adjunto)");
        // Página llena: puede haber más antes del último.
        assert_eq!(p.next, Some(10));
        assert_eq!(parse_inbox(body.as_bytes(), 25).unwrap().next, None);
        assert!(parse_inbox(b"{}", 25).is_none());
    }
}
