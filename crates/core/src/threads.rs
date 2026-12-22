//! Hilos y foros: crear, unirse, salir, archivar, reabrir y listar (activos,
//! archivados o publicaciones de un foro). Solo construye peticiones y lee
//! respuestas: sin red. Los listados nunca entran en el Store; viven en la
//! página que los pidió.

use std::collections::HashMap;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};
use smallvec::SmallVec;

use crate::guild_ops::bucket_path;
use crate::model::{Guild, Lenient, Sf, Thread, User, snowflake};
use crate::permissions as perm;
use crate::rest::{Method, Request, encode_segment, route_of};
use crate::text::{cut, display_line};

/// Nombre de hilo o título de publicación: de 1 a 100 caracteres.
pub const NAME_MAX: usize = 100;
/// Etiquetas por publicación (límite de Discord).
pub const MAX_POST_TAGS: usize = 5;
/// Etiquetas que puede tener un foro.
pub const MAX_FORUM_TAGS: usize = 20;
/// Hilos por página: el máximo de Discord.
pub const PAGE: u32 = 25;
/// Mayor desplazamiento que acepta la búsqueda.
pub const MAX_OFFSET: u32 = 9975;
/// Texto del primer mensaje que se enseña en la lista.
const PREVIEW_CHARS: usize = 160;
/// Archivar solo tras 1 hora, 1, 3 o 7 días sin actividad (minutos).
pub const ARCHIVE_AFTER: [u32; 4] = [60, 1440, 4320, 10080];

/// Código de error de Discord: el índice de búsqueda aún no está listo.
const INDEX_NOT_READY: u64 = 110_000;
/// Espera si Discord no dice cuánto (`retry_after: 0`).
const RETRY_DEFAULT_MS: u64 = 2_000;
const RETRY_MAX_MS: u64 = 15_000;

/// Un 202 de las búsquedas: cuerpo de error en vez de resultados. Devuelve
/// cuánto esperar antes de repetir la petición.
pub fn not_ready(body: &[u8]) -> Option<u64> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(default)]
        code: u64,
        #[serde(default)]
        retry_after: Option<f64>,
    }
    let raw: Raw = serde_json::from_slice(body).ok()?;
    if raw.code != INDEX_NOT_READY {
        return None;
    }
    let ms = raw
        .retry_after
        .filter(|s| s.is_finite() && *s > 0.0)
        .map_or(RETRY_DEFAULT_MS, |s| (s * 1000.0) as u64);
    Some(ms.clamp(500, RETRY_MAX_MS))
}

/// Nombre limpio de un hilo, o `None` si queda vacío.
pub fn clean_name(input: &str) -> Option<String> {
    let name: String = display_line(input).chars().take(NAME_MAX).collect();
    let name = name.trim().to_owned();
    (!name.is_empty()).then_some(name)
}

// ---------------------------------------------------------------- permisos

/// Lo que podemos hacer con los hilos de un canal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rights {
    pub create_public: bool,
    pub create_private: bool,
    /// Gestionar hilos: archivar, bloquear y reabrir los ajenos.
    pub manage: bool,
    /// Escribir en hilos (también reabrir uno sin bloquear).
    pub write: bool,
    /// Publicar en un foro.
    pub post: bool,
}

/// Permisos sobre `channel` (el canal del que cuelgan los hilos).
pub fn rights(g: &Guild, me: u64, channel: u64) -> Rights {
    let has = |p: u64| perm::has_channel(g, channel, me, p);
    if !has(perm::VIEW_CHANNEL) {
        return Rights::default();
    }
    Rights {
        create_public: has(perm::CREATE_PUBLIC_THREADS),
        create_private: has(perm::CREATE_PRIVATE_THREADS),
        manage: has(perm::MANAGE_THREADS),
        write: has(perm::SEND_MESSAGES_IN_THREADS),
        post: has(perm::SEND_MESSAGES),
    }
}

/// Qué se ofrece para un hilo.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Offers {
    pub join: bool,
    pub leave: bool,
    pub archive: bool,
    pub reopen: bool,
    /// Bloquear o desbloquear.
    pub lock: bool,
}

pub fn offers(t: &Thread, me: u64, r: Rights) -> Offers {
    let mine = t.owner_id == Some(me);
    Offers {
        join: !t.archived && !t.joined,
        leave: !t.archived && t.joined,
        archive: !t.archived && (r.manage || (mine && !t.locked)),
        reopen: t.archived && (r.manage || (r.write && !t.locked)),
        lock: r.manage,
    }
}

// -------------------------------------------------------------- peticiones

fn request(method: Method, path: String, body: Option<Value>) -> Request {
    let route = route_of(method, &bucket_path(&path));
    Request {
        method,
        path,
        body: body.map(|b| b.to_string()),
        route,
    }
}

fn minutes(after: u32) -> u32 {
    if ARCHIVE_AFTER.contains(&after) {
        after
    } else {
        4320
    }
}

/// Tipo de un hilo nuevo. Los de un canal de anuncios son 10.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewKind {
    Announcement,
    Public,
    Private,
}

impl NewKind {
    fn number(self) -> u8 {
        match self {
            NewKind::Announcement => 10,
            NewKind::Public => 11,
            NewKind::Private => 12,
        }
    }
}

/// Hilo a partir de un mensaje: nace con su mismo id.
pub fn create_from_message(channel: u64, message: u64, name: &str, after: u32) -> Request {
    request(
        Method::Post,
        format!("/channels/{channel}/messages/{message}/threads"),
        Some(json!({"name": name, "auto_archive_duration": minutes(after)})),
    )
}

/// Hilo suelto en un canal.
pub fn create(channel: u64, name: &str, kind: NewKind, after: u32) -> Request {
    let mut body = json!({
        "name": name,
        "auto_archive_duration": minutes(after),
        "type": kind.number(),
    });
    if kind == NewKind::Private {
        body["invitable"] = json!(true);
    }
    request(
        Method::Post,
        format!("/channels/{channel}/threads"),
        Some(body),
    )
}

/// Publicación de un foro: el hilo y su primer mensaje a la vez.
pub fn create_post(forum: u64, name: &str, content: &str, tags: &[u64], after: u32) -> Request {
    let tags: Vec<String> = tags
        .iter()
        .take(MAX_POST_TAGS)
        .map(u64::to_string)
        .collect();
    request(
        Method::Post,
        format!("/channels/{forum}/threads"),
        Some(json!({
            "name": name,
            "auto_archive_duration": minutes(after),
            "applied_tags": tags,
            "message": {"content": content},
        })),
    )
}

pub fn join(thread: u64) -> Request {
    request(
        Method::Put,
        format!("/channels/{thread}/thread-members/@me"),
        None,
    )
}

pub fn leave(thread: u64) -> Request {
    request(
        Method::Delete,
        format!("/channels/{thread}/thread-members/@me"),
        None,
    )
}

/// Archivar/reabrir y bloquear/desbloquear; `None` no toca el campo.
pub fn set_state(thread: u64, archived: Option<bool>, locked: Option<bool>) -> Request {
    let mut body = Map::new();
    if let Some(a) = archived {
        body.insert("archived".into(), json!(a));
    }
    if let Some(l) = locked {
        body.insert("locked".into(), json!(l));
    }
    request(
        Method::Patch,
        format!("/channels/{thread}"),
        Some(Value::Object(body)),
    )
}

/// Un canal: etiquetas y normas de un foro, solo al abrirlo.
pub fn get_channel(channel: u64) -> Request {
    request(Method::Get, format!("/channels/{channel}"), None)
}

/// Qué hilos de un canal se listan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub channel: u64,
    /// `None`: activos y archivados.
    pub archived: Option<bool>,
    pub name: String,
    pub tags: Vec<u64>,
    /// Por fecha de creación; si no, por última actividad.
    pub by_creation: bool,
    pub page: u32,
}

/// Discord solo lista los hilos activos por servidor, no por foro.
pub fn active_threads(guild: u64) -> Request {
    request(Method::Get, format!("/guilds/{guild}/threads/active"), None)
}

pub fn archived_posts(channel: u64) -> Request {
    request(
        Method::Get,
        format!("/channels/{channel}/threads/archived/public?limit=100"),
        None,
    )
}

/// Mantiene únicamente las publicaciones del foro solicitado antes de ordenar
/// y paginar. El segundo listado puede solaparse si se archiva mientras llega.
pub fn forum_page(
    q: &Query,
    active: Option<&[u8]>,
    archived: Option<&[u8]>,
) -> Option<Answer<Page>> {
    let mut cards = Vec::new();
    let name = q.name.to_lowercase();
    let mut seen = std::collections::HashSet::new();
    for body in [active, archived].into_iter().flatten() {
        let raw: RawPage = serde_json::from_slice(body).ok()?;
        let joined: std::collections::HashSet<_> =
            raw.members.into_iter().filter_map(|m| m.0?.id).collect();
        for thread in raw
            .threads
            .into_iter()
            .filter_map(|t| t.0)
            .filter(|t| t.parent_id == Some(q.channel))
        {
            let Some(mut c) = thread.card() else { continue };
            if q.archived.is_some_and(|a| a != c.archived)
                || (!name.is_empty() && !c.name.to_lowercase().contains(&name))
                || (!q.tags.is_empty() && !q.tags.iter().any(|id| c.tags.contains(id)))
                || !seen.insert(c.id)
            {
                continue;
            }
            c.joined |= joined.contains(&c.id);
            cards.push(c);
        }
    }
    cards.sort_unstable_by_key(|c| {
        let key = if q.by_creation {
            c.id
        } else {
            c.last_message_id.unwrap_or(c.id).max(c.id)
        };
        (!c.pinned, std::cmp::Reverse((key, c.id)))
    });
    let total = u32::try_from(cards.len()).ok()?;
    let offset = q.page.saturating_mul(PAGE).min(MAX_OFFSET);
    let cards = cards
        .into_iter()
        .skip(offset as usize)
        .take(PAGE as usize)
        .collect();
    Some(Answer::Ready(Page {
        cards,
        more: offset + PAGE < total,
        total,
    }))
}

pub fn search(q: &Query) -> Request {
    let offset = (q.page.saturating_mul(PAGE)).min(MAX_OFFSET);
    let sort = if q.by_creation {
        "creation_time"
    } else {
        "last_message_time"
    };
    let mut path = format!(
        "/channels/{}/threads/search?sort_by={sort}&sort_order=desc&limit={PAGE}&offset={offset}",
        q.channel
    );
    if let Some(a) = q.archived {
        path.push_str(&format!("&archived={a}"));
    }
    let name = cut(&display_line(&q.name), NAME_MAX);
    if !name.is_empty() {
        path.push_str(&format!("&name={}", encode_segment(&name)));
    }
    for tag in q.tags.iter().take(MAX_FORUM_TAGS) {
        path.push_str(&format!("&tag={tag}"));
    }
    if q.tags.len() > 1 {
        path.push_str("&tag_setting=match_some");
    }
    request(Method::Get, path, None)
}

// -------------------------------------------------------------- respuestas

/// Un hilo en una lista (o una publicación de un foro).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: u64,
    pub parent: u64,
    pub name: String,
    pub owner: Option<u64>,
    /// Nombre de quien lo abrió, si la respuesta lo trae.
    pub author: String,
    pub archived: bool,
    pub locked: bool,
    pub private: bool,
    pub joined: bool,
    pub pinned: bool,
    pub messages: u32,
    pub last_message_id: Option<u64>,
    pub tags: SmallVec<[u64; 5]>,
    /// Primer mensaje en una línea ("" si no vino).
    pub preview: String,
    pub has_image: bool,
}

impl Card {
    /// Para guardarlo en el Store mientras está abierto.
    pub fn thread(&self) -> Thread {
        Thread {
            id: self.id,
            parent_id: self.parent,
            name: self.name.as_str().into(),
            archived: self.archived,
            locked: self.locked,
            last_message_id: self.last_message_id,
            owner_id: self.owner,
            joined: self.joined,
            private: self.private,
            visiting: true,
            messages: u16::try_from(self.messages).unwrap_or(u16::MAX),
        }
    }

    /// Última actividad (Unix ms): el último mensaje, o la creación.
    pub fn last_ms(&self) -> u64 {
        ms_of(self.last_message_id.unwrap_or(self.id).max(self.id))
    }
}

/// Momento de un id de Discord (Unix ms).
pub fn ms_of(id: u64) -> u64 {
    (id >> 22) + 1_420_070_400_000
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    pub cards: Vec<Card>,
    pub more: bool,
    pub total: u32,
}

/// Lo que respondió una búsqueda.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer<T> {
    /// 202: preparar el índice tarda; repetir tras estos ms.
    NotReady(u64),
    Ready(T),
}

#[derive(Deserialize, Default)]
struct RawMeta {
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    locked: bool,
}

#[derive(Deserialize)]
struct RawOwner {
    #[serde(default)]
    user: Option<Lenient<User>>,
    #[serde(default)]
    nick: Option<String>,
}

#[derive(Deserialize)]
struct RawCard {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    #[serde(rename = "type", default)]
    kind: u8,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    parent_id: Option<u64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    owner_id: Option<u64>,
    #[serde(default)]
    owner: Option<Lenient<RawOwner>>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    last_message_id: Option<u64>,
    #[serde(default)]
    thread_metadata: Option<Lenient<RawMeta>>,
    #[serde(default)]
    message_count: Option<u32>,
    #[serde(default)]
    applied_tags: Option<Vec<Lenient<Sf>>>,
    #[serde(default)]
    flags: Option<u64>,
    #[serde(default)]
    member: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct RawMember {
    /// El hilo del que somos parte.
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    id: Option<u64>,
}

#[derive(Deserialize)]
struct RawFirst {
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
    #[serde(default)]
    content: String,
    #[serde(default)]
    author: Option<Lenient<User>>,
    #[serde(default)]
    attachments: Vec<Value>,
}

#[derive(Deserialize)]
struct RawPage {
    threads: Vec<Lenient<RawCard>>,
    #[serde(default)]
    members: Vec<Lenient<RawMember>>,
    #[serde(default)]
    first_messages: Option<Vec<Lenient<RawFirst>>>,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    total_results: Option<u32>,
}

impl RawCard {
    fn card(self) -> Option<Card> {
        let meta = self.thread_metadata.and_then(|m| m.0).unwrap_or_default();
        let author = self
            .owner
            .and_then(|o| o.0)
            .and_then(|o| {
                o.nick
                    .filter(|n| !n.trim().is_empty())
                    .or_else(|| Some(o.user?.0?.display_name().to_owned()))
            })
            .map(|n| display_line(&n))
            .unwrap_or_default();
        Some(Card {
            id: self.id,
            parent: self.parent_id?,
            name: cut(&display_line(&self.name.unwrap_or_default()), NAME_MAX),
            owner: self.owner_id,
            author,
            archived: meta.archived,
            locked: meta.locked,
            private: self.kind == 12,
            joined: self.member.is_some(),
            pinned: self.flags.unwrap_or(0) & 2 != 0,
            messages: self.message_count.unwrap_or(0),
            last_message_id: self.last_message_id,
            tags: self
                .applied_tags
                .unwrap_or_default()
                .into_iter()
                .filter_map(|t| Some(t.0?.0))
                .take(MAX_POST_TAGS)
                .collect(),
            preview: String::new(),
            has_image: false,
        })
    }
}

/// Lee el objeto de un hilo (respuesta de crear uno, o de una búsqueda).
pub fn parse_card(body: &[u8]) -> Option<Card> {
    serde_json::from_slice::<RawCard>(body).ok()?.card()
}

/// Lee la respuesta de [`search`].
pub fn parse_page(body: &[u8]) -> Option<Answer<Page>> {
    if let Some(wait) = not_ready(body) {
        return Some(Answer::NotReady(wait));
    }
    let raw: RawPage = serde_json::from_slice(body).ok()?;
    let mut cards: Vec<Card> = raw
        .threads
        .into_iter()
        .filter_map(|t| t.0?.card())
        .take(PAGE as usize)
        .collect();
    for id in raw.members.into_iter().filter_map(|m| m.0?.id) {
        if let Some(c) = cards.iter_mut().find(|c| c.id == id) {
            c.joined = true;
        }
    }
    let mut first: HashMap<u64, RawFirst> = raw
        .first_messages
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| m.0)
        .map(|m| (m.channel_id, m))
        .collect();
    for c in &mut cards {
        let Some(m) = first.remove(&c.id) else {
            continue;
        };
        // Sin nombre de quién lo abrió, el autor del primer mensaje.
        if c.author.is_empty()
            && let Some(u) = m.author.and_then(|a| a.0)
        {
            c.author = display_line(u.display_name());
        }
        c.preview = cut(&display_line(&m.content), PREVIEW_CHARS);
        c.has_image = m.attachments.iter().any(|a| {
            a.get("content_type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.starts_with("image/") || t.starts_with("video/"))
        });
        if c.preview.is_empty() && !m.attachments.is_empty() {
            c.preview = t!("(archivo adjunto)").into();
        }
    }
    let total = raw
        .total_results
        .unwrap_or(u32::try_from(cards.len()).unwrap_or(0));
    Some(Answer::Ready(Page {
        cards,
        more: raw.has_more,
        total,
    }))
}

/// Etiqueta de un foro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub id: u64,
    pub name: String,
    /// Emoji normal ("" si no tiene o es personalizado).
    pub emoji: String,
    /// Solo la ponen quienes gestionan hilos.
    pub moderated: bool,
}

/// Lo propio de un foro que hace falta al abrirlo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forum {
    pub tags: Vec<Tag>,
    /// Normas de publicación, en una línea.
    pub topic: String,
    /// Hay que elegir al menos una etiqueta.
    pub require_tag: bool,
    /// El servidor ordena por creación de entrada.
    pub by_creation: bool,
}

pub fn parse_forum(body: &[u8]) -> Option<Forum> {
    #[derive(Deserialize)]
    struct RawTag {
        #[serde(deserialize_with = "snowflake::deserialize")]
        id: u64,
        #[serde(default)]
        name: String,
        #[serde(default)]
        emoji_name: Option<String>,
        #[serde(default)]
        moderated: bool,
    }
    #[derive(Deserialize)]
    struct Raw {
        #[serde(default)]
        available_tags: Vec<Lenient<RawTag>>,
        #[serde(default)]
        topic: Option<String>,
        #[serde(default)]
        flags: Option<u64>,
        #[serde(default)]
        default_sort_order: Option<u8>,
    }
    let raw: Raw = serde_json::from_slice(body).ok()?;
    Some(Forum {
        tags: raw
            .available_tags
            .into_iter()
            .filter_map(|t| t.0)
            .take(MAX_FORUM_TAGS)
            .map(|t| Tag {
                id: t.id,
                name: cut(&display_line(&t.name), 50),
                emoji: t.emoji_name.map(|e| display_line(&e)).unwrap_or_default(),
                moderated: t.moderated,
            })
            .collect(),
        topic: cut(&display_line(&raw.topic.unwrap_or_default()), 300),
        require_tag: raw.flags.unwrap_or(0) & (1 << 4) != 0,
        by_creation: raw.default_sort_order == Some(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread() -> Thread {
        Thread {
            id: 20,
            parent_id: 10,
            name: "t".into(),
            archived: false,
            locked: false,
            last_message_id: None,
            owner_id: Some(1),
            joined: false,
            private: false,
            visiting: false,
            messages: 0,
        }
    }

    #[test]
    fn names_are_cleaned_and_capped() {
        assert_eq!(clean_name("  hola \n mundo "), Some("hola mundo".into()));
        assert_eq!(clean_name(" \n\t "), None);
        assert_eq!(clean_name(&"ñ".repeat(150)).unwrap().chars().count(), 100);
    }

    #[test]
    fn offers_follow_owner_lock_and_permissions() {
        let none = Rights::default();
        let write = Rights {
            write: true,
            ..none
        };
        let manage = Rights {
            manage: true,
            ..write
        };
        let mut t = thread();
        let o = offers(&t, 1, write);
        assert!(o.join && !o.leave && o.archive && !o.reopen && !o.lock);
        // De otro: sin permiso no se archiva.
        assert!(!offers(&t, 2, write).archive);
        assert!(offers(&t, 2, manage).archive && offers(&t, 2, manage).lock);
        t.joined = true;
        assert!(offers(&t, 2, write).leave && !offers(&t, 2, write).join);
        // Archivado: cualquiera que escriba lo reabre; bloqueado, solo quien
        // gestiona. Ni unirse ni salir mientras está archivado.
        t.archived = true;
        let o = offers(&t, 2, write);
        assert!(o.reopen && !o.leave && !o.join && !o.archive);
        assert!(!offers(&t, 1, none).reopen);
        t.locked = true;
        assert!(!offers(&t, 1, write).reopen);
        assert!(offers(&t, 2, manage).reopen);
        // El autor no archiva el suyo si está bloqueado.
        t.archived = false;
        assert!(!offers(&t, 1, write).archive);
    }

    #[test]
    fn requests_have_paths_bodies_and_shared_routes() {
        let r = create_from_message(10, 99, "Idea", 60);
        assert_eq!(r.path, "/channels/10/messages/99/threads");
        assert_eq!(r.method, Method::Post);
        let b: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        assert_eq!(b, json!({"name":"Idea","auto_archive_duration":60}));
        assert_eq!(
            r.route.as_str(),
            create_from_message(10, 98, "x", 60).route.as_str()
        );

        let b: Value = serde_json::from_str(
            create(10, "Priv", NewKind::Private, 7)
                .body
                .as_deref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(b["type"], 12);
        assert_eq!(b["invitable"], true);
        assert_eq!(b["auto_archive_duration"], 4320);

        let p = create_post(11, "Duda", "¿Cómo?", &[1, 2, 3, 4, 5, 6], 1440);
        let b: Value = serde_json::from_str(p.body.as_deref().unwrap()).unwrap();
        assert_eq!(b["applied_tags"].as_array().unwrap().len(), 5);
        assert_eq!(b["message"]["content"], "¿Cómo?");
        assert!(b.get("type").is_none());

        assert_eq!(join(20).path, "/channels/20/thread-members/@me");
        assert_eq!(join(20).method, Method::Put);
        assert_eq!(leave(20).method, Method::Delete);
        assert_eq!(
            set_state(20, Some(false), None).body.as_deref(),
            Some(r#"{"archived":false}"#)
        );
        assert_eq!(
            set_state(20, None, Some(true)).body.as_deref(),
            Some(r#"{"locked":true}"#)
        );
    }

    #[test]
    fn search_builds_filters_and_caps_offset() {
        let q = Query {
            channel: 11,
            archived: Some(true),
            name: "día 1".into(),
            tags: vec![5, 6],
            by_creation: false,
            page: 2,
        };
        let r = search(&q);
        assert_eq!(
            r.path,
            "/channels/11/threads/search?sort_by=last_message_time&sort_order=desc&limit=25\
             &offset=50&archived=true&name=d%C3%ADa%201&tag=5&tag=6&tag_setting=match_some"
        );
        // Los filtros no crean un cubo de límites por búsqueda.
        assert!(!r.route.as_str().contains('?'));
        let far = search(&Query {
            page: 9999,
            by_creation: true,
            ..q
        });
        assert!(far.path.contains("offset=9975"));
        assert!(far.path.contains("sort_by=creation_time"));
    }

    #[test]
    fn page_joins_members_first_messages_and_tags() {
        let body = json!({
            "threads": [
                {"id":"30","type":11,"parent_id":"11","name":"Duda  uno","owner_id":"7",
                 "last_message_id":"40","message_count":3,"applied_tags":["5","x"],"flags":2,
                 "thread_metadata":{"archived":true,"locked":true}},
                {"id":"31","type":12,"parent_id":"11","name":"Otra",
                 "owner":{"nick":"Ana","user":{"id":"8","username":"ana"}}},
                {"broken": true}
            ],
            "members": [{"id":"31","user_id":"1"}],
            "first_messages": [
                {"id":"30","channel_id":"30","content":"hola\nmundo",
                 "author":{"id":"7","username":"leo","global_name":"Leo"},
                 "attachments":[{"content_type":"image/png"}]}
            ],
            "has_more": true, "total_results": 61
        });
        let Some(Answer::Ready(p)) = parse_page(body.to_string().as_bytes()) else {
            panic!("página")
        };
        assert_eq!((p.cards.len(), p.more, p.total), (2, true, 61));
        let a = &p.cards[0];
        assert_eq!(
            (a.name.as_str(), a.author.as_str(), a.preview.as_str()),
            ("Duda uno", "Leo", "hola mundo")
        );
        assert!(a.archived && a.locked && a.pinned && a.has_image && !a.joined);
        assert_eq!(a.tags.as_slice(), &[5]);
        assert_eq!(a.messages, 3);
        let b = &p.cards[1];
        assert!(b.joined && b.private && !b.archived);
        assert_eq!(b.author, "Ana");
        assert_eq!(b.last_ms(), ms_of(31));
        assert!(parse_page(b"{}").is_none());
    }

    #[test]
    fn index_not_ready_says_how_long_to_wait() {
        let wait = |s: &str| not_ready(s.as_bytes());
        assert_eq!(
            wait(r#"{"code":110000,"message":"Index not yet available","retry_after":3}"#),
            Some(3000)
        );
        assert_eq!(wait(r#"{"code":110000,"retry_after":0}"#), Some(2000));
        assert_eq!(wait(r#"{"code":110000}"#), Some(2000));
        assert_eq!(wait(r#"{"code":110000,"retry_after":900}"#), Some(15000));
        assert_eq!(wait(r#"{"threads":[]}"#), None);
        assert_eq!(
            parse_page(br#"{"code":110000,"retry_after":1.5}"#),
            Some(Answer::NotReady(1500))
        );
    }

    #[test]
    fn official_forum_lists_filter_before_pagination() {
        let active = br#"{"threads":[
            {"id":"8","parent_id":"1","name":"Duda","applied_tags":["4"],"last_message_id":"20"},
            {"id":"7","parent_id":"9","name":"Duda","applied_tags":["4"]},
            {"id":"6","parent_id":"1","name":"Otro","applied_tags":["4"]},
            {"id":"5","parent_id":"1","name":"Duda","applied_tags":["3"]}],
            "members":[{"id":"8"}]}"#;
        let archived = br#"{"threads":[{"id":"10","parent_id":"1","name":"DUDAS","applied_tags":["4"],"thread_metadata":{"archived":true}}]}"#;
        let mut q = Query {
            channel: 1,
            name: "duda".into(),
            tags: vec![4],
            ..Default::default()
        };
        let load = |q: &Query| {
            let Some(Answer::Ready(p)) = forum_page(q, Some(active), Some(archived)) else {
                panic!()
            };
            p
        };
        let page = load(&q);
        assert_eq!(page.total, 2);
        assert!(page.cards[0].joined);
        assert_eq!(page.cards[0].id, 8);
        q.by_creation = true;
        assert_eq!(load(&q).cards[0].id, 10);
        q.archived = Some(false);
        assert_eq!(load(&q).total, 1);
        assert!(forum_page(&q, Some(b"{}"), None).is_none());
    }

    #[test]
    fn forum_reads_tags_rules_and_order() {
        let f = parse_forum(
            json!({"id":"11","type":15,"topic":"Lee antes\nde publicar","flags":16,
                "default_sort_order":1,
                "available_tags":[{"id":"5","name":"Ayuda","emoji_name":"🛟"},
                                  {"id":"6","name":"Oficial","moderated":true},{"bad":1}]})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(f.tags.len(), 2);
        assert_eq!(
            (f.tags[0].name.as_str(), f.tags[0].emoji.as_str()),
            ("Ayuda", "🛟")
        );
        assert!(f.tags[1].moderated && f.require_tag && f.by_creation);
        assert_eq!(f.topic, "Lee antes de publicar");
    }
}
