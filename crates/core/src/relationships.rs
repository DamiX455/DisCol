//! Amigos, solicitudes y bloqueados (`relationships` de READY y los eventos
//! RELATIONSHIP_*), guardados en lo mínimo: unos 100 bytes por persona, con
//! el hash del avatar en binario en vez de en texto.

use crate::model::{IdOnly, Lenient, User, optional_name, snowflake};
use compact_str::CompactString;
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

/// Discord admite 1000 amigos; el resto son bloqueados y solicitudes.
pub const MAX_RELATIONS: usize = 3000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RelKind {
    Friend = 1,
    Blocked = 2,
    /// Solicitud que nos mandaron.
    Incoming = 3,
    /// Solicitud que mandamos.
    Outgoing = 4,
}

impl RelKind {
    pub fn from_type(t: u8) -> Option<Self> {
        Some(match t {
            1 => Self::Friend,
            2 => Self::Blocked,
            3 => Self::Incoming,
            4 => Self::Outgoing,
            // 0 es «ninguna»; 5 y 6 (implícita, sugerencia) no se muestran.
            _ => return None,
        })
    }
}

/// Hash de avatar en binario: 18 bytes en vez de un texto en el montón.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PackedHash {
    /// Cifras hexadecimales usadas; 0 es «sin avatar».
    digits: u8,
    animated: bool,
    nibbles: [u8; 16],
}

impl PackedHash {
    fn new(hash: &str) -> Self {
        let (animated, hex) = match hash.strip_prefix("a_") {
            Some(rest) => (true, rest),
            None => (false, hash),
        };
        let mut out = Self {
            digits: 0,
            animated,
            nibbles: [0; 16],
        };
        if hex.is_empty()
            || hex.len() > 32
            || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Self::default();
        }
        for (i, b) in hex.bytes().enumerate() {
            let v = if b.is_ascii_digit() {
                b - b'0'
            } else {
                b - b'a' + 10
            };
            out.nibbles[i / 2] |= v << (4 * (1 - i % 2));
        }
        out.digits = hex.len() as u8;
        out
    }

    fn text(&self) -> Option<CompactString> {
        if self.digits == 0 {
            return None;
        }
        let mut s = CompactString::with_capacity(usize::from(self.digits) + 2);
        if self.animated {
            s.push_str("a_");
        }
        for i in 0..usize::from(self.digits) {
            let v = (self.nibbles[i / 2] >> (4 * (1 - i % 2))) & 0xF;
            s.push(char::from_digit(u32::from(v), 16).unwrap_or('0'));
        }
        Some(s)
    }
}

/// Alguien con quien tenemos una relación.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub id: u64,
    pub username: CompactString,
    /// Nombre global; vacío si no tiene.
    global: CompactString,
    /// Apodo que le pusimos (solo amigos).
    nick: Option<Box<str>>,
    avatar: PackedHash,
    pub kind: RelKind,
    /// Fecha de amistad enviada por Discord. Cero si se desconoce.
    friend_seconds: u32,
}

impl Relation {
    pub fn friends_since(&self) -> Option<u64> {
        (self.kind == RelKind::Friend && self.friend_seconds != 0)
            .then_some(u64::from(self.friend_seconds) * 1000)
    }

    fn new(user: User, kind: RelKind, nick: Option<Box<str>>, since: Option<u32>) -> Self {
        let mut r = Self {
            id: user.id,
            username: CompactString::default(),
            global: CompactString::default(),
            nick,
            avatar: PackedHash::default(),
            friend_seconds: since.unwrap_or_default(),
            kind,
        };
        r.set_user(user);
        r
    }

    /// Apodo de amigo, nombre global o nombre de usuario.
    pub fn name(&self) -> &str {
        match &self.nick {
            Some(n) => n,
            None if !self.global.is_empty() => &self.global,
            None => &self.username,
        }
    }

    pub fn nick(&self) -> Option<&str> {
        self.nick.as_deref()
    }

    pub fn avatar(&self) -> Option<CompactString> {
        self.avatar.text()
    }

    fn set_user(&mut self, u: User) {
        self.username = u.username;
        let global = u.global_name.filter(|n| crate::text::visible(n));
        self.global = global.unwrap_or_default();
        self.avatar = u.avatar.as_deref().map(PackedHash::new).unwrap_or_default();
    }
}

/// Como llega: en READY y en los eventos. `user` falta en READY cuando los
/// usuarios van aparte (`users`), y en RELATIONSHIP_UPDATE.
#[derive(Deserialize)]
struct RawRelation {
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    user_id: Option<u64>,
    #[serde(default, rename = "type")]
    kind: Option<u8>,
    #[serde(default, deserialize_with = "since_seconds")]
    since: Option<u32>,
    #[serde(default, deserialize_with = "present_name")]
    nickname: Option<Option<CompactString>>,
    #[serde(default)]
    user: Option<User>,
}

/// Distingue «sin el campo» de `null` (sin apodo).
fn present_name<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<CompactString>>, D::Error> {
    optional_name(d).map(Some)
}

fn since_seconds<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    let date = Lenient::<CompactString>::deserialize(d)?;
    Ok(date
        .0
        .as_deref()
        .and_then(crate::model::parse_iso_ms)
        .and_then(|ms| u32::try_from(ms / 1000).ok()))
}

impl RawRelation {
    fn id(&self) -> Option<u64> {
        self.user
            .as_ref()
            .map(|u| u.id)
            .or(self.user_id)
            .or(self.id)
            .filter(|&id| id != 0)
    }
}

fn boxed(nick: Option<CompactString>) -> Option<Box<str>> {
    nick.filter(|n| crate::text::visible(n))
        .map(|n| n.as_str().into())
}

/// La lista, ordenada por id.
#[derive(Debug, Default)]
pub struct Relations {
    list: Vec<Relation>,
}

impl Relations {
    /// `relationships` de READY. Se lee de uno en uno: nunca hay dos copias
    /// de la lista en memoria.
    pub(crate) fn from_ready(raw: &RawValue, users: &[User]) -> Self {
        struct Reader<'a>(&'a [User]);
        impl<'de> Visitor<'de> for Reader<'_> {
            type Value = Vec<Relation>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a list of relationships")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut list = Vec::new();
                while let Some(entry) = seq.next_element::<Lenient<RawRelation>>()? {
                    let Some(r) = entry.0.filter(|_| list.len() < MAX_RELATIONS) else {
                        continue;
                    };
                    let (Some(id), Some(kind)) = (r.id(), r.kind.and_then(RelKind::from_type))
                    else {
                        continue;
                    };
                    let user = r
                        .user
                        .or_else(|| self.0.iter().find(|u| u.id == id).cloned());
                    if let Some(user) = user {
                        list.push(Relation::new(
                            user,
                            kind,
                            boxed(r.nickname.flatten()),
                            r.since,
                        ));
                    }
                }
                Ok(list)
            }
        }
        let mut parser = serde_json::Deserializer::from_str(raw.get());
        let mut list = parser.deserialize_seq(Reader(users)).unwrap_or_default();
        list.sort_unstable_by_key(|r| r.id);
        list.dedup_by_key(|r| r.id);
        list.shrink_to_fit();
        Self { list }
    }

    pub fn all(&self) -> &[Relation] {
        &self.list
    }

    pub fn get(&self, user: u64) -> Option<&Relation> {
        let i = self.list.binary_search_by_key(&user, |r| r.id).ok()?;
        Some(&self.list[i])
    }

    pub fn kind(&self, user: u64) -> Option<RelKind> {
        self.get(user).map(|r| r.kind)
    }

    pub fn is_blocked(&self, user: u64) -> bool {
        self.kind(user) == Some(RelKind::Blocked)
    }

    /// Solicitudes recibidas sin responder.
    pub fn incoming(&self) -> usize {
        self.list
            .iter()
            .filter(|r| r.kind == RelKind::Incoming)
            .count()
    }

    /// RELATIONSHIP_ADD, _UPDATE o _REMOVE. Devuelve el id si algo cambió.
    pub(crate) fn apply(&mut self, event: &str, data: &RawValue) -> Option<u64> {
        let raw: RawRelation = serde_json::from_str(data.get()).ok()?;
        let id = raw.id()?;
        let kind = raw.kind.and_then(RelKind::from_type);
        match (event, self.list.binary_search_by_key(&id, |r| r.id)) {
            ("RELATIONSHIP_REMOVE", Ok(i)) => {
                self.list.remove(i);
            }
            ("RELATIONSHIP_REMOVE", Err(_)) => return None,
            (_, Ok(i)) => {
                let rel = &mut self.list[i];
                let before = rel.clone();
                rel.kind = kind.unwrap_or(rel.kind);
                if rel.kind != before.kind || raw.since.is_some() {
                    rel.friend_seconds = raw.since.unwrap_or_default();
                }
                if let Some(nick) = raw.nickname {
                    rel.nick = boxed(nick);
                }
                if let Some(user) = raw.user {
                    rel.set_user(user);
                }
                if *rel == before {
                    return None;
                }
            }
            (_, Err(i)) => {
                if self.list.len() >= MAX_RELATIONS {
                    return None;
                }
                let nick = boxed(raw.nickname.flatten());
                self.list
                    .insert(i, Relation::new(raw.user?, kind?, nick, raw.since));
            }
        }
        Some(id)
    }
}

/// CHANNEL_RECIPIENT_ADD y CHANNEL_RECIPIENT_REMOVE.
#[derive(Deserialize)]
pub(crate) struct RecipientEvent {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub channel_id: u64,
    pub user: RecipientUser,
}

/// Al quitar a alguien puede llegar solo su id.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum RecipientUser {
    Full(User),
    Id(IdOnly),
}

impl RecipientUser {
    pub fn id(&self) -> u64 {
        match self {
            Self::Full(u) => u.id,
            Self::Id(u) => u.id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json, value::to_raw_value};

    fn raw(v: Value) -> Box<RawValue> {
        to_raw_value(&v).unwrap()
    }

    fn sample() -> Relations {
        let users: Vec<User> = serde_json::from_value(json!([
            {"id": "5", "username": "eva", "global_name": "Eva",
             "avatar": "a_0123456789abcdef0123456789abcdef"}
        ]))
        .unwrap();
        Relations::from_ready(
            &raw(json!([
                {"id": "9", "type": 3, "nickname": null, "user": {"id": "9", "username": "nico"}},
                {"id": "5", "type": 1, "nickname": "Evita"},
                {"user_id": "404", "type": 1},
                {"id": "7", "type": 0, "user": {"id": "7", "username": "nadie"}},
                {"id": "8", "type": 2, "user": {"id": "8", "username": "troll"}},
                "basura"
            ])),
            &users,
        )
    }

    #[test]
    fn friend_date_survives_nickname_but_not_new_relationship() {
        let date = "2021-03-04T05:06:07.000000+00:00";
        let mut r = Relations::from_ready(
            &raw(json!([
                {"type":1,"since":date,"user":{"id":"3","username":"a"}},
                {"type":1,"since":42,"user":{"id":"4","username":"b"}}
            ])),
            &[],
        );
        assert!(r.get(4).unwrap().friends_since().is_none());
        r.apply(
            "RELATIONSHIP_UPDATE",
            &raw(json!({"id":"3","nickname":"x"})),
        );
        assert_eq!(
            r.get(3).unwrap().friends_since(),
            Some(crate::model::parse_iso_ms(date).unwrap())
        );
        for kind in [2, 1] {
            r.apply("RELATIONSHIP_UPDATE", &raw(json!({"id":"3","type":kind})));
            assert!(r.get(3).unwrap().friends_since().is_none());
        }
    }

    #[test]
    fn ready_resolves_users_and_skips_the_rest() {
        let r = sample();
        let ids: Vec<(u64, RelKind)> = r.all().iter().map(|r| (r.id, r.kind)).collect();
        assert_eq!(
            ids,
            [
                (5, RelKind::Friend),
                (8, RelKind::Blocked),
                (9, RelKind::Incoming)
            ]
        );
        let eva = r.get(5).unwrap();
        assert_eq!((eva.name(), eva.nick()), ("Evita", Some("Evita")));
        assert_eq!(eva.avatar().unwrap(), "a_0123456789abcdef0123456789abcdef");
        assert_eq!(r.incoming(), 1);
        assert!(r.is_blocked(8) && !r.is_blocked(5) && !r.is_blocked(1));
    }

    #[test]
    fn events_add_change_and_remove() {
        let mut r = sample();
        // Aceptamos: llega otra vez con tipo 1.
        let add = raw(json!({"id": "9", "type": 1,
            "user": {"id": "9", "username": "nico", "global_name": "Nico"}}));
        assert_eq!(r.apply("RELATIONSHIP_ADD", &add), Some(9));
        assert_eq!(r.apply("RELATIONSHIP_ADD", &add), None);
        assert_eq!((r.incoming(), r.get(9).unwrap().name()), (0, "Nico"));
        // Apodo puesto y quitado; sin `user` conserva el nombre.
        let nick = raw(json!({"id": "9", "type": 1, "nickname": "N."}));
        assert_eq!(r.apply("RELATIONSHIP_UPDATE", &nick), Some(9));
        assert_eq!(r.get(9).unwrap().name(), "N.");
        let none = raw(json!({"id": "9", "type": 1, "nickname": null}));
        assert_eq!(r.apply("RELATIONSHIP_UPDATE", &none), Some(9));
        assert_eq!(r.get(9).unwrap().name(), "Nico");
        let gone = raw(json!({"id": "9", "type": 1}));
        assert_eq!(r.apply("RELATIONSHIP_REMOVE", &gone), Some(9));
        assert_eq!(r.apply("RELATIONSHIP_REMOVE", &gone), None);
        // Sin datos de la persona no se puede mostrar: se ignora.
        let blind = raw(json!({"id": "77", "type": 1}));
        assert_eq!(r.apply("RELATIONSHIP_ADD", &blind), None);
    }

    #[test]
    fn hashes_round_trip_and_rows_stay_small() {
        for h in ["c0ffee", "a_5e4409a", "0123456789abcdef0123456789abcdef"] {
            assert_eq!(PackedHash::new(h).text().unwrap(), h);
        }
        for h in ["", "a_", "zz", "ABCD", "0123456789abcdef0123456789abcdef0"] {
            assert_eq!(PackedHash::new(h).text(), None);
        }
        assert!(
            size_of::<Relation>() <= 104,
            "{} bytes",
            size_of::<Relation>()
        );
    }

    #[test]
    fn the_list_is_bounded() {
        let many: Vec<Value> = (1..=MAX_RELATIONS as u64 + 10)
            .map(|i| json!({"id": i, "type": 1, "user": {"id": i, "username": "x"}}))
            .collect();
        let mut r = Relations::from_ready(&raw(json!(many)), &[]);
        assert_eq!(r.all().len(), MAX_RELATIONS);
        let one = raw(json!({"id": 999_999, "type": 1, "user": {"id": 999_999, "username": "y"}}));
        assert_eq!(r.apply("RELATIONSHIP_ADD", &one), None);
    }
}
