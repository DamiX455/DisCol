//! Lean Discord models: only the fields the client shows. Everything else in
//! the JSON is skipped by serde without being stored.

use compact_str::CompactString;
use serde::de::{DeserializeOwned, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use smallvec::SmallVec;
use std::collections::HashSet;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::sorted_map::SortedMap;

pub use crate::message_extra::{
    CallInfo, Extra, Part, Poll, PollAnswer, Quoted, Snapshot, Sticker, ThreadRef,
};

const MAX_NAME_CHARS: usize = 100;
pub(crate) const MAX_CONTENT_CHARS: usize = 4000;
const MAX_METADATA_CHARS: usize = 64;
const MAX_USER_IDS: usize = 100;
/// Group DMs hold at most 10 people.
const MAX_RECIPIENTS: usize = 10;
pub(crate) const MAX_GUILD_CHANNELS: usize = 500;
pub(crate) const MAX_CHANNEL_OVERRIDES: usize = 500;
pub(crate) const MAX_ROLES: usize = 250;
pub(crate) const MAX_GUILD_EMOJIS: usize = 500;
const MAX_OVERWRITES: usize = 100;
const MAX_THREADS: usize = 200;
pub(crate) const MAX_REACTIONS: usize = 20;
pub(crate) const MAX_ATTACHMENTS: usize = 10;
pub(crate) const MAX_EMBEDS: usize = 5;
pub(crate) const MAX_FILENAME_CHARS: usize = 255;
const MAX_URL_CHARS: usize = 2048;
const MAX_EMBED_TITLE_CHARS: usize = 256;
const MAX_EMBED_DESCRIPTION_CHARS: usize = 2048;

/// Copy only the retained UTF-8 prefix, even for a very long incoming string.
pub(crate) fn bounded_text<'de, D: Deserializer<'de>, const LIMIT: usize>(
    d: D,
) -> Result<CompactString, D::Error> {
    struct TextLimit<const N: usize>;
    impl<const N: usize> Visitor<'_> for TextLimit<N> {
        type Value = CompactString;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a string")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
            let end = value.char_indices().nth(N).map_or(value.len(), |(i, _)| i);
            Ok(CompactString::from(&value[..end]))
        }
    }
    d.deserialize_str(TextLimit::<LIMIT>)
}

pub(crate) fn optional_name<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<CompactString>, D::Error> {
    #[derive(Deserialize)]
    struct Name(#[serde(deserialize_with = "bounded_text::<_, MAX_NAME_CHARS>")] CompactString);
    Option::<Name>::deserialize(d).map(|name| name.map(|n| n.0))
}

pub(crate) fn optional_content<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<CompactString>, D::Error> {
    #[derive(Deserialize)]
    struct Content(
        #[serde(deserialize_with = "bounded_text::<_, MAX_CONTENT_CHARS>")] CompactString,
    );
    Option::<Content>::deserialize(d).map(|content| content.map(|c| c.0))
}

/// Hashes and timestamps are unusable if truncated. Check before copying.
fn short_text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<CompactString>, D::Error> {
    struct ShortText;
    impl Visitor<'_> for ShortText {
        type Value = Option<CompactString>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a string or null")
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(Some(CompactString::default()))
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            self.visit_unit()
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
            Ok(value
                .chars()
                .nth(MAX_METADATA_CHARS)
                .is_none()
                .then(|| CompactString::from(value)))
        }
    }
    d.deserialize_any(ShortText)
}

pub(crate) fn optional_hash<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<CompactString>, D::Error> {
    #[derive(Deserialize)]
    struct Hash(#[serde(deserialize_with = "short_text")] Option<CompactString>);
    Option::<Hash>::deserialize(d).map(|hash| hash.and_then(|h| h.0))
}

fn timestamp<'de, D: Deserializer<'de>>(d: D) -> Result<CompactString, D::Error> {
    short_text(d).map(Option::unwrap_or_default)
}

/// Snowflake ids arrive as strings ("123"); accept integers too.
pub mod snowflake {
    use serde::Deserializer;
    use serde::de::{self, Visitor};
    use std::fmt;

    struct SfVisitor;

    impl<'de> Visitor<'de> for SfVisitor {
        type Value = u64;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a snowflake string or integer")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<u64, E> {
            v.parse().map_err(E::custom)
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<u64, E> {
            Ok(v)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        d.deserialize_any(SfVisitor)
    }

    pub mod option {
        use serde::Deserializer;
        use serde::de::{self, Visitor};
        use std::fmt;

        struct OptVisitor;

        impl<'de> Visitor<'de> for OptVisitor {
            type Value = Option<u64>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a snowflake or null")
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                super::deserialize(d).map(Some)
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
            d.deserialize_option(OptVisitor)
        }
    }
}

/// A bare snowflake, for arrays of ids.
#[derive(Deserialize)]
pub(crate) struct Sf(#[serde(deserialize_with = "snowflake::deserialize")] pub u64);

/// A list entry that is skipped (`None`) instead of failing the whole list
/// when it does not match `T`. Only usable with serde_json.
pub(crate) struct Lenient<T>(pub Option<T>);

impl<'de, T: DeserializeOwned> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw: &'de RawValue = Deserialize::deserialize(d)?;
        Ok(Lenient(serde_json::from_str(raw.get()).ok()))
    }
}

/// An omitted field leaves a previous value intact. An explicit null must
/// reach the lenient decoder so that it invalidates the previous value.
pub(crate) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// A partial list could lose a grant. Discard the whole field on overflow or
/// bad input, without dropping the surrounding guild, channel or member.
/// Deserialize with `serde_json::from_str` because the decoder borrows a
/// `&RawValue` from the original JSON before validating the entire list.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PermissionList<T, const LIMIT: usize>(pub Option<Arc<[T]>>);

impl<'de, T: DeserializeOwned, const LIMIT: usize> Deserialize<'de> for PermissionList<T, LIMIT> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct List<T, const N: usize>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for List<T, N> {
            type Value = Vec<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                write!(f, "a permission list of at most {N} entries")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                for _ in 0..N {
                    let Some(entry) = seq.next_element()? else {
                        return Ok(entries);
                    };
                    entries.push(entry);
                }
                if seq.next_element::<IgnoredAny>()?.is_some() {
                    return Err(serde::de::Error::invalid_length(N + 1, &self));
                }
                Ok(entries)
            }
        }
        let raw: &'de RawValue = Deserialize::deserialize(d)?;
        let mut parser = serde_json::Deserializer::from_str(raw.get());
        Ok(Self(
            parser
                .deserialize_seq(List::<T, LIMIT>(PhantomData))
                .ok()
                .map(Arc::from),
        ))
    }
}

#[derive(Deserialize)]
pub(crate) struct Role {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub permissions: u64,
    /// Nombre, color, posición y si se muestra aparte en la lista de
    /// miembros (`hoist`). Opcionales: un rol sin ellos sigue valiendo
    /// para los permisos.
    #[serde(default, deserialize_with = "optional_name")]
    pub name: Option<CompactString>,
    #[serde(default)]
    pub color: Option<Lenient<u32>>,
    #[serde(default)]
    pub position: Option<Lenient<i32>>,
    #[serde(default)]
    pub hoist: Option<Lenient<bool>>,
    /// Lo gestiona una integración (bot, mejoras del servidor).
    #[serde(default)]
    pub managed: Option<Lenient<bool>>,
    #[serde(default)]
    pub mentionable: Option<Lenient<bool>>,
}

/// Lo que la lista de miembros y el editor de roles necesitan de un rol.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleMeta {
    pub name: CompactString,
    /// 0xRRGGBB; 0 = sin color.
    pub color: u32,
    pub position: i32,
    pub hoist: bool,
    pub managed: bool,
    pub mentionable: bool,
}

impl Role {
    pub(crate) fn meta(&self) -> RoleMeta {
        let flag = |f: &Option<Lenient<bool>>| f.as_ref().and_then(|f| f.0).unwrap_or(false);
        RoleMeta {
            name: self.name.clone().unwrap_or_default(),
            color: self.color.as_ref().and_then(|c| c.0).unwrap_or(0) & 0xFF_FFFF,
            position: self.position.as_ref().and_then(|p| p.0).unwrap_or(0),
            hoist: flag(&self.hoist),
            managed: flag(&self.managed),
            mentionable: flag(&self.mentionable),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
pub(crate) struct Overwrite {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
    #[serde(rename = "type")]
    pub kind: u8,
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub allow: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub deny: u64,
}

pub(crate) type Overwrites = PermissionList<Overwrite, MAX_OVERWRITES>;

/// Nombres de mencionados que se guardan por mensaje.
const MAX_MENTION_NAMES: usize = 20;

/// An object of which only the id matters.
#[derive(Deserialize)]
pub(crate) struct IdOnly {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
}

/// Someone a message mentions, with the name that came with it.
#[derive(Deserialize)]
pub(crate) struct Mentioned {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
    #[serde(default, deserialize_with = "optional_name")]
    username: Option<CompactString>,
    #[serde(default, deserialize_with = "optional_name")]
    global_name: Option<CompactString>,
    #[serde(default)]
    member: Option<Lenient<crate::voice::MemberLook>>,
}

impl Mentioned {
    fn name(&self) -> Option<CompactString> {
        let nick = self.member.as_ref().and_then(|m| m.0.as_ref()?.name());
        let names = [nick, self.global_name.as_deref(), self.username.as_deref()];
        let shown = names
            .into_iter()
            .flatten()
            .find(|n| crate::text::visible(n));
        shown.map(Into::into)
    }
}

/// Keep valid mentions or recipient IDs from the first LIMIT positions.
pub(crate) fn bounded_ids<'de, D: Deserializer<'de>, T: DeserializeOwned, const LIMIT: usize>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    CheckedList::<T, LIMIT>::deserialize(d).map(|v| v.entries)
}

/// Settings need to distinguish an empty list from one that lost a mute.
pub(crate) struct CheckedList<T, const LIMIT: usize> {
    pub entries: Vec<T>,
    pub incomplete: bool,
}

impl<T, const LIMIT: usize> Default for CheckedList<T, LIMIT> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            incomplete: false,
        }
    }
}

impl<'de, T: DeserializeOwned, const LIMIT: usize> Deserialize<'de> for CheckedList<T, LIMIT> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Ids<T, const N: usize>(PhantomData<T>);
        impl<'de, T: DeserializeOwned, const N: usize> Visitor<'de> for Ids<T, N> {
            type Value = CheckedList<T, N>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an array of user IDs or mentions")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut ids = CheckedList::default();
                for _ in 0..N {
                    let Some(entry) = seq.next_element::<Lenient<T>>()? else {
                        return Ok(ids);
                    };
                    if let Some(id) = entry.0 {
                        ids.entries.push(id);
                    } else {
                        ids.incomplete = true;
                    }
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    ids.incomplete = true;
                }
                Ok(ids)
            }
        }
        d.deserialize_seq(Ids::<T, LIMIT>(PhantomData))
    }
}

pub(crate) fn optional_mentions<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Vec<IdOnly>>, D::Error> {
    #[derive(Deserialize)]
    struct Mentions(#[serde(deserialize_with = "bounded_ids::<_, _, MAX_USER_IDS>")] Vec<IdOnly>);
    Option::<Mentions>::deserialize(d).map(|list| list.map(|m| m.0))
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct User {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
    #[serde(deserialize_with = "bounded_text::<_, MAX_NAME_CHARS>")]
    pub username: CompactString,
    #[serde(default, deserialize_with = "optional_name")]
    pub global_name: Option<CompactString>,
    #[serde(default, deserialize_with = "optional_hash")]
    pub avatar: Option<CompactString>,
}

impl User {
    /// Name to show: global name if set and not blank, username otherwise.
    pub fn display_name(&self) -> &str {
        self.global_name
            .as_deref()
            .filter(|n| crate::text::visible(n))
            .unwrap_or(&self.username)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Text,
    Voice,
    Category,
    Dm,
    GroupDm,
    Announcement,
    Thread,
    Forum,
}

impl ChannelKind {
    /// Maps Discord's channel type number; `None` for types we skip.
    pub fn from_type(t: u8) -> Option<Self> {
        Some(match t {
            0 => Self::Text,
            1 => Self::Dm,
            2 => Self::Voice,
            3 => Self::GroupDm,
            4 => Self::Category,
            5 => Self::Announcement,
            10..=12 => Self::Thread,
            // El multimedia (16) es un foro con otra vista.
            15 | 16 => Self::Forum,
            _ => return None,
        })
    }

    pub fn is_private(self) -> bool {
        matches!(self, Self::Dm | Self::GroupDm)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    pub id: u64,
    pub kind: ChannelKind,
    pub name: CompactString,
    pub position: i32,
    pub parent_id: Option<u64>,
    pub last_message_id: Option<u64>,
    /// Aparte: los canales de servidor, que son casi todos, no lo tienen.
    pub dm: Option<Box<DmPeople>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DmPeople {
    avatar: Option<(u64, CompactString)>,
    pub(crate) recipients: Vec<User>,
}

impl Channel {
    /// One-to-one DM: the other user's id and avatar hash, when known.
    /// En un grupo, su icono con el id 0 (ver [`Channel::group_icon`]).
    pub fn dm_avatar(&self) -> Option<&(u64, CompactString)> {
        self.dm.as_ref()?.avatar.as_ref()
    }

    /// MD y grupos: los demás participantes conocidos (como mucho
    /// `MAX_RECIPIENTS`), para la lista de miembros.
    pub fn recipients(&self) -> &[User] {
        self.dm.as_ref().map_or(&[], |d| &d.recipients)
    }
}

impl Channel {
    /// Dueño de un grupo. Ocupa `parent_id`, que los MD nunca usan: un campo
    /// más pesaría en cada canal de cada servidor.
    pub fn group_owner(&self) -> Option<u64> {
        self.parent_id.filter(|_| self.kind == ChannelKind::GroupDm)
    }

    /// Hash del icono de un grupo.
    pub fn group_icon(&self) -> Option<&str> {
        let (id, hash) = self.dm_avatar()?;
        (*id == 0 && self.kind == ChannelKind::GroupDm).then_some(hash.as_str())
    }
}

/// Nombre de un grupo sin nombre: el de sus participantes.
pub fn group_name(people: &[User]) -> CompactString {
    let mut out = CompactString::default();
    for u in people {
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(u.display_name());
    }
    out
}

/// Threads are kept separately from the guild's channel list.
#[derive(Debug, Clone, PartialEq)]
pub struct Thread {
    pub id: u64,
    pub parent_id: u64,
    pub name: CompactString,
    pub archived: bool,
    pub locked: bool,
    pub last_message_id: Option<u64>,
    pub owner_id: Option<u64>,
    /// Somos parte de él.
    pub joined: bool,
    pub private: bool,
    /// Solo está aquí porque se abrió desde una lista: se suelta al salir.
    pub visiting: bool,
    /// Mensajes, aproximado.
    pub messages: u16,
}

impl Thread {
    // Evict archived threads first, then the least recently active; never
    // the one being read.
    fn priority(&self) -> (bool, bool, u64, u64) {
        (
            self.visiting,
            !self.archived,
            self.last_message_id.unwrap_or(self.id),
            self.id,
        )
    }
}

#[derive(Deserialize, Default)]
struct ThreadMetadata {
    archived: Option<bool>,
    locked: Option<bool>,
}

/// Channel as it arrives; converted with [`RawChannel::into_channel`], which
/// drops unknown types.
#[derive(Deserialize)]
pub(crate) struct RawChannel {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
    #[serde(rename = "type")]
    kind: Option<u8>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub guild_id: Option<u64>,
    #[serde(default, deserialize_with = "optional_name")]
    pub name: Option<CompactString>,
    #[serde(default)]
    pub position: i32,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub parent_id: Option<u64>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub last_message_id: Option<u64>,
    #[serde(default, deserialize_with = "bounded_ids::<_, _, MAX_RECIPIENTS>")]
    pub recipient_ids: Vec<Sf>,
    #[serde(default, deserialize_with = "bounded_ids::<_, _, MAX_RECIPIENTS>")]
    pub recipients: Vec<User>,
    #[serde(default, deserialize_with = "present")]
    pub permission_overwrites: Option<Overwrites>,
    /// Grupos: dueño e icono.
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    owner_id: Option<u64>,
    #[serde(default, deserialize_with = "optional_hash")]
    icon: Option<CompactString>,
    thread_metadata: Option<ThreadMetadata>,
    archived: Option<bool>,
    locked: Option<bool>,
    /// Solo viene en los hilos de los que somos parte.
    member: Option<serde::de::IgnoredAny>,
    message_count: Option<u32>,
}

impl RawChannel {
    pub(crate) fn is_thread(&self) -> bool {
        self.kind.and_then(ChannelKind::from_type) == Some(ChannelKind::Thread)
    }

    /// `users` resolves `recipient_ids` to a DM name.
    pub fn into_channel(self, users: &[User]) -> Option<Channel> {
        let kind = ChannelKind::from_type(self.kind?)?;
        let first = || {
            self.recipients.first().cloned().or_else(|| {
                let id = self.recipient_ids.first()?.0;
                users.iter().find(|u| u.id == id).cloned()
            })
        };
        let recipients: Vec<User> = if !kind.is_private() {
            Vec::new()
        } else if !self.recipients.is_empty() {
            self.recipients.clone()
        } else {
            self.recipient_ids
                .iter()
                .filter_map(|id| users.iter().find(|u| u.id == id.0).cloned())
                .collect()
        };
        let dm_avatar = (kind == ChannelKind::Dm)
            .then(first)
            .flatten()
            .and_then(|u| Some((u.id, u.avatar?)));
        let name = match self.name {
            Some(n) if !n.is_empty() && (!kind.is_private() || crate::text::visible(&n)) => n,
            _ if kind == ChannelKind::GroupDm && !recipients.is_empty() => group_name(&recipients),
            _ if kind.is_private() => first()
                .map(|u| CompactString::from(u.display_name()))
                .unwrap_or_default(),
            _ => CompactString::default(),
        };
        let group = kind == ChannelKind::GroupDm;
        let dm_avatar = match self.icon {
            Some(icon) if group && !icon.is_empty() => Some((0, icon)),
            _ => dm_avatar,
        };
        Some(Channel {
            id: self.id,
            kind,
            name,
            position: self.position,
            parent_id: if group { self.owner_id } else { self.parent_id },
            last_message_id: self.last_message_id,
            dm: kind.is_private().then(|| {
                Box::new(DmPeople {
                    avatar: dm_avatar,
                    recipients,
                })
            }),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Guild {
    pub id: u64,
    pub name: CompactString,
    pub icon: Option<CompactString>,
    /// Hash del banner que va sobre la lista de canales.
    pub banner: Option<CompactString>,
    /// Sorted by (position, id).
    pub channels: Vec<Channel>,
    pub(crate) emojis: Vec<GuildEmoji>,
    /// Sorted by (parent_id, archived) for allocation-free reads via Store::threads_of.
    pub(crate) threads: Vec<Thread>,
    /// Only private threads can lose access on removal from the member list.
    pub(crate) private_membership: SortedMap<bool>,
    pub(crate) owner_id: Option<u64>,
    pub(crate) roles: SortedMap<u64>,
    /// Nombre, color y posición de cada rol (lista de miembros).
    pub(crate) role_meta: SortedMap<RoleMeta>,
    /// None is unknown, Some([]) is a member with only @everyone.
    pub(crate) my_roles: Option<Vec<u64>>,
    /// Nuestro apodo y avatar (hash) propios de este servidor.
    pub(crate) my_nick: Option<CompactString>,
    pub(crate) my_avatar: Option<CompactString>,
    /// Keyed by channel id. Missing, invalid and explicitly empty differ.
    pub(crate) overwrites: SortedMap<Overwrites>,
    /// `default_message_notifications`: 0 all messages, 1 only mentions.
    pub(crate) default_notifications: Option<u8>,
}

pub(crate) fn present_icon<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<CompactString>>, D::Error> {
    optional_hash(d).map(Some)
}

#[derive(Deserialize, Default)]
pub(crate) struct GuildProps {
    #[serde(default, deserialize_with = "optional_name")]
    pub name: Option<CompactString>,
    #[serde(default, deserialize_with = "present_icon")]
    pub icon: Option<Option<CompactString>>,
    #[serde(default, deserialize_with = "present_icon")]
    pub banner: Option<Option<CompactString>>,
    #[serde(default, deserialize_with = "present")]
    pub owner_id: Option<Lenient<Sf>>,
    #[serde(default)]
    pub default_message_notifications: Option<Lenient<u8>>,
}

/// Guild metadata can be at the top level or under `properties`.
#[derive(Deserialize)]
pub(crate) struct RawGuild<'a> {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
    #[serde(default, deserialize_with = "optional_name")]
    pub name: Option<CompactString>,
    #[serde(default, deserialize_with = "present_icon")]
    pub icon: Option<Option<CompactString>>,
    #[serde(default, deserialize_with = "present_icon")]
    pub banner: Option<Option<CompactString>>,
    #[serde(default)]
    pub properties: Option<GuildProps>,
    #[serde(default, deserialize_with = "present")]
    pub owner_id: Option<Lenient<Sf>>,
    #[serde(default, deserialize_with = "present")]
    pub roles: Option<PermissionList<Role, MAX_ROLES>>,
    #[serde(default, borrow)]
    pub members: Option<&'a RawValue>,
    #[serde(default, deserialize_with = "bounded_ids::<_, _, MAX_GUILD_CHANNELS>")]
    pub channels: Vec<RawChannel>,
    #[serde(default)]
    pub emojis: Option<Lenient<CheckedList<GuildEmoji, MAX_GUILD_EMOJIS>>>,
    #[serde(default)]
    pub default_message_notifications: Option<Lenient<u8>>,
    #[serde(default, borrow)]
    pub threads: Option<&'a RawValue>,
}

impl Guild {
    pub(crate) fn channel_ids(&self) -> impl Iterator<Item = u64> {
        self.channels
            .iter()
            .map(|c| c.id)
            .chain(self.threads.iter().map(|t| t.id))
    }

    pub(crate) fn upsert_thread(&mut self, raw: RawChannel, created: bool) {
        if raw.kind.is_some() && !raw.is_thread() {
            return;
        }
        let old = self
            .threads
            .iter()
            .position(|t| t.id == raw.id)
            .map(|index| self.threads.remove(index));
        let metadata = raw.thread_metadata.unwrap_or_default();
        // Partial updates can omit the parent, name or metadata.
        let Some(parent_id) = raw.parent_id.or_else(|| old.as_ref().map(|t| t.parent_id)) else {
            return;
        };
        let thread = Thread {
            id: raw.id,
            parent_id,
            archived: metadata
                .archived
                .or(raw.archived)
                .unwrap_or_else(|| old.as_ref().is_some_and(|t| t.archived)),
            locked: metadata
                .locked
                .or(raw.locked)
                .unwrap_or_else(|| old.as_ref().is_some_and(|t| t.locked)),
            last_message_id: raw
                .last_message_id
                .max(old.as_ref().and_then(|t| t.last_message_id)),
            owner_id: raw.owner_id.or(old.as_ref().and_then(|t| t.owner_id)),
            joined: raw.member.is_some() || old.as_ref().is_some_and(|t| t.joined),
            private: raw
                .kind
                .map_or_else(|| old.as_ref().is_some_and(|t| t.private), |k| k == 12),
            visiting: old.as_ref().is_some_and(|t| t.visiting),
            messages: raw.message_count.map_or_else(
                || old.as_ref().map_or(0, |t| t.messages),
                |n| u16::try_from(n).unwrap_or(u16::MAX),
            ),
            name: raw.name.or_else(|| old.map(|t| t.name)).unwrap_or_default(),
        };
        if self.threads.len() >= MAX_THREADS {
            let (index, oldest) = self
                .threads
                .iter()
                .enumerate()
                .min_by_key(|(_, t)| t.priority())
                .unwrap();
            if thread.priority() <= oldest.priority() {
                return;
            }
            self.private_membership.remove(&oldest.id);
            self.threads.remove(index);
        }
        if raw.kind == Some(12) {
            if created {
                // THREAD_CREATE also announces a new invitation after removal.
                self.private_membership.insert(thread.id, true);
            } else {
                self.private_membership
                    .get_or_insert_with(thread.id, || true);
            }
        } else if raw.kind.is_some() {
            self.private_membership.remove(&thread.id);
        }
        self.insert_thread(thread);
    }

    /// Lo deja en su sitio del orden (canal, archivado).
    pub(crate) fn insert_thread(&mut self, thread: Thread) {
        let index = self
            .threads
            .partition_point(|t| (t.parent_id, t.archived) <= (thread.parent_id, thread.archived));
        self.threads.insert(index, thread);
    }

    pub(crate) fn retain_threads(&mut self, keep: impl Fn(&Thread) -> bool) {
        self.threads.retain(|t| {
            if keep(t) {
                return true;
            }
            self.private_membership.remove(&t.id);
            false
        });
    }

    /// An omitted scope replaces the entire guild. Stream the array so even
    /// a large READY or sync never allocates a second, unbounded thread list.
    pub(crate) fn sync_threads(&mut self, data: &RawValue, parents: Option<&HashSet<u64>>) {
        struct Sync<'a> {
            guild: &'a mut Guild,
            parents: Option<&'a HashSet<u64>>,
        }
        impl<'de> Visitor<'de> for Sync<'_> {
            type Value = ();

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a thread array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                let in_scope = |id| self.parents.is_none_or(|ids| ids.contains(&id));
                self.guild
                    .retain_threads(|t| t.visiting || !in_scope(t.parent_id));
                while let Some(entry) = seq.next_element::<Lenient<RawChannel>>()? {
                    if let Some(raw) = entry.0
                        && raw.parent_id.is_some_and(in_scope)
                    {
                        self.guild.upsert_thread(raw, false);
                    }
                }
                Ok(())
            }
        }
        // A non-array never enters visit_seq, preserving the previous snapshot.
        let _ = serde_json::Deserializer::from_str(data.get()).deserialize_seq(Sync {
            guild: self,
            parents,
        });
    }

    /// GUILD_UPDATE omits channels and may include only some guild fields.
    pub(crate) fn update_metadata(&mut self, r: &mut RawGuild<'_>) {
        if let Some(emojis) = r.emojis.take().and_then(|v| v.0) {
            self.emojis = emojis.entries;
            self.emojis.shrink_to_fit();
        }
        if let Some(name) = r.name.take().or_else(|| r.properties.as_mut()?.name.take()) {
            self.name = name;
        }
        if let Some(icon) = r.icon.take().or_else(|| r.properties.as_mut()?.icon.take()) {
            self.icon = icon;
        }
        if let Some(banner) = r
            .banner
            .take()
            .or_else(|| r.properties.as_mut()?.banner.take())
        {
            self.banner = banner;
        }
        if let Some(owner) = r
            .owner_id
            .take()
            .or_else(|| r.properties.as_mut()?.owner_id.take())
        {
            self.owner_id = owner.0.map(|id| id.0);
        }
        if let Some(level) = r
            .default_message_notifications
            .take()
            .or_else(|| r.properties.as_mut()?.default_message_notifications.take())
        {
            self.default_notifications = level.0.filter(|l| *l <= 1);
        }
        if let Some(roles) = r.roles.take() {
            let roles = roles.0.unwrap_or_default();
            self.role_meta = roles.iter().map(|role| (role.id, role.meta())).collect();
            self.roles = roles
                .iter()
                .map(|role| (role.id, role.permissions))
                .collect();
        }
    }
}

impl From<RawGuild<'_>> for Guild {
    fn from(mut r: RawGuild<'_>) -> Self {
        let mut guild = Guild {
            id: r.id,
            ..Default::default()
        };
        guild.update_metadata(&mut r);
        if let Some(threads) = r.threads {
            guild.sync_threads(threads, None);
        }
        // Casi todos los canales llevan las reglas de su categoría: una sola
        // copia para todos.
        let mut lists = HashSet::<Arc<[Overwrite]>>::new();
        let mut overwrites = Vec::with_capacity(r.channels.len());
        guild.channels.reserve_exact(r.channels.len());
        for mut raw in r.channels {
            if raw.is_thread() {
                guild.upsert_thread(raw, false);
                continue;
            }
            let rules = raw.permission_overwrites.take();
            if let Some(channel) = raw.into_channel(&[]) {
                if let Some(PermissionList(rules)) = rules {
                    let rules = rules.map(|list| match lists.get(&list) {
                        Some(same) => Arc::clone(same),
                        None => {
                            lists.insert(Arc::clone(&list));
                            list
                        }
                    });
                    overwrites.push((channel.id, PermissionList(rules)));
                }
                guild.channels.push(channel);
            }
        }
        guild.overwrites = overwrites.into_iter().collect();
        sort_channels(&mut guild.channels);
        guild.channels.shrink_to_fit();
        guild
    }
}

pub(crate) fn sort_channels(chs: &mut [Channel]) {
    chs.sort_unstable_by_key(|c| (c.position, c.id));
}

/// An available custom emoji. Its id, not its display name, is its identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "EmojiEntry")]
pub struct GuildEmoji {
    pub id: u64,
    pub name: CompactString,
    pub animated: bool,
}

#[derive(Deserialize)]
struct EmojiEntry {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    #[serde(deserialize_with = "bounded_text::<_, 33>")]
    name: CompactString,
    #[serde(default)]
    animated: bool,
    available: Option<bool>,
}

impl TryFrom<EmojiEntry> for GuildEmoji {
    type Error = &'static str;
    fn try_from(e: EmojiEntry) -> Result<Self, Self::Error> {
        if e.id == 0
            || e.available == Some(false)
            || !(1..=32).contains(&e.name.len())
            || !e
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("invalid or unavailable guild emoji");
        }
        Ok(Self {
            id: e.id,
            name: e.name,
            animated: e.animated,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    /// Unicode emoji, `name:id` for custom emoji, or `_:id` if deleted.
    pub emoji: CompactString,
    pub count: u32,
    pub me: bool,
}

#[derive(Deserialize)]
pub(crate) struct RawEmoji {
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub id: Option<u64>,
    #[serde(default, deserialize_with = "optional_name")]
    pub name: Option<CompactString>,
}

/// A literal colon would allow a name without an id to impersonate a custom key.
pub(crate) fn valid_emoji_name(name: &str) -> bool {
    !matches!(name.trim(), "" | "." | "..")
        && !name
            .chars()
            .any(|c| c == ':' || c.is_control() || crate::text::is_bidi(c))
}

impl RawEmoji {
    pub fn key(self) -> Option<CompactString> {
        let name = match self.name {
            Some(name) if valid_emoji_name(&name) => name,
            None if self.id.is_some() => CompactString::const_new("_"),
            _ => return None,
        };
        match self.id {
            Some(0) => None,
            Some(id) => Some(compact_str::format_compact!("{name}:{id}")),
            None => Some(name),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct RawReaction {
    pub emoji: RawEmoji,
    #[serde(default)]
    pub count: u64,
    #[serde(default)]
    pub me: bool,
}

fn bounded_reactions<'de, D: Deserializer<'de>>(d: D) -> Result<SmallVec<[Reaction; 2]>, D::Error> {
    struct Reactions;
    impl<'de> Visitor<'de> for Reactions {
        type Value = SmallVec<[Reaction; 2]>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an array of reactions")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut reactions = SmallVec::new();
            // Limit parsing work separately from the number of valid reactions.
            for _ in 0..4 * MAX_REACTIONS {
                let Some(entry) = seq.next_element::<Lenient<RawReaction>>()? else {
                    return Ok(reactions);
                };
                let Some(r) = entry.0 else {
                    continue;
                };
                let Some(emoji) = r.emoji.key() else {
                    continue;
                };
                reactions.push(Reaction {
                    emoji,
                    count: u32::try_from(r.count).unwrap_or(u32::MAX),
                    me: r.me,
                });
                if reactions.len() == MAX_REACTIONS {
                    break;
                }
            }
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(reactions)
        }
    }
    d.deserialize_seq(Reactions)
}

/// Any optional text, cut to LIMIT characters. `null` or a non-string is `None`.
pub(crate) fn optional_text<'de, D: Deserializer<'de>, const LIMIT: usize>(
    d: D,
) -> Result<Option<CompactString>, D::Error> {
    #[derive(Deserialize)]
    struct Text<const N: usize>(#[serde(deserialize_with = "bounded_text::<_, N>")] CompactString);
    Ok(Option::<Lenient<Text<LIMIT>>>::deserialize(d)?.and_then(|t| t.0.map(|t| t.0)))
}

/// A URL is useless once cut: over the limit, or not a string, it is `None`.
pub(crate) fn optional_url<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<CompactString>, D::Error> {
    struct Url;
    impl Visitor<'_> for Url {
        type Value = Option<CompactString>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a URL")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
            Ok(
                (value.chars().nth(MAX_URL_CHARS).is_none() && !value.is_empty())
                    .then(|| CompactString::from(value)),
            )
        }
    }
    let raw: &'de RawValue = Deserialize::deserialize(d)?;
    let mut parser = serde_json::Deserializer::from_str(raw.get());
    Ok(parser.deserialize_str(Url).ok().flatten())
}

fn url<'de, D: Deserializer<'de>>(d: D) -> Result<CompactString, D::Error> {
    optional_url(d).map(Option::unwrap_or_default)
}

/// A dimension or size that is not a valid `u32` is `None`.
pub(crate) fn lenient_u32<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    Ok(Option::<Lenient<u32>>::deserialize(d)?.and_then(|n| n.0))
}

fn saturating_u32<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(Option::<Lenient<u64>>::deserialize(d)?
        .and_then(|n| n.0)
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)))
}

/// Keeps the valid entries among the first LIMIT. A missing, `null` or
/// non-list value is an empty list; it never fails the message.
fn bounded_list<'de, D: Deserializer<'de>, T: DeserializeOwned, const LIMIT: usize>(
    d: D,
) -> Result<SmallVec<[T; 1]>, D::Error> {
    struct List<T, const N: usize>(PhantomData<T>);
    impl<'de, T: DeserializeOwned, const N: usize> Visitor<'de> for List<T, N> {
        type Value = SmallVec<[T; 1]>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a list")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut items = SmallVec::new();
            while items.len() < N {
                let Some(entry) = seq.next_element::<Lenient<T>>()? else {
                    return Ok(items);
                };
                items.extend(entry.0);
            }
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(items)
        }
    }
    let raw: &'de RawValue = Deserialize::deserialize(d)?;
    let mut parser = serde_json::Deserializer::from_str(raw.get());
    Ok(parser
        .deserialize_seq(List::<T, LIMIT>(PhantomData))
        .unwrap_or_default())
}

pub(crate) fn attachments<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<SmallVec<[Attachment; 1]>, D::Error> {
    bounded_list::<_, _, MAX_ATTACHMENTS>(d)
}

pub(crate) fn embeds<'de, D: Deserializer<'de>>(d: D) -> Result<SmallVec<[Embed; 1]>, D::Error> {
    bounded_list::<_, _, MAX_EMBEDS>(d)
}

/// A file attached to a message. URLs over 2048 characters are empty.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Attachment {
    #[serde(default, deserialize_with = "optional_text::<_, 128>")]
    pub placeholder: Option<CompactString>,
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
    #[serde(default, deserialize_with = "bounded_text::<_, MAX_FILENAME_CHARS>")]
    pub filename: CompactString,
    #[serde(default, deserialize_with = "url")]
    pub url: CompactString,
    #[serde(default, deserialize_with = "url")]
    pub proxy_url: CompactString,
    #[serde(default, deserialize_with = "lenient_u32")]
    pub width: Option<u32>,
    #[serde(default, deserialize_with = "lenient_u32")]
    pub height: Option<u32>,
    #[serde(default, deserialize_with = "saturating_u32")]
    pub size: u32,
    #[serde(default, deserialize_with = "optional_text::<_, MAX_METADATA_CHARS>")]
    pub content_type: Option<CompactString>,
    /// Voice message or video: its length in milliseconds. The waveform
    /// only comes with voice messages.
    #[serde(default, rename = "duration_secs", deserialize_with = "millis")]
    pub voice_ms: Option<u32>,
    #[serde(default, rename = "waveform", deserialize_with = "wave")]
    pub wave: Option<Box<[u8; crate::media::WAVE]>>,
    /// Discord's attachment flags (`1 << 5`: an animated picture).
    #[serde(default, deserialize_with = "saturating_u32")]
    pub flags: u32,
}

/// Seconds (a float) as milliseconds, at most a day.
fn millis<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    Ok(Option::<Lenient<f64>>::deserialize(d)?
        .and_then(|n| n.0)
        .filter(|s| *s > 0. && *s < 86_400.)
        .map(|s| (s * 1000.) as u32))
}

fn wave<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Box<[u8; crate::media::WAVE]>>, D::Error> {
    Ok(Option::<Lenient<String>>::deserialize(d)?
        .and_then(|t| t.0)
        .and_then(|t| crate::media::parse_wave(&t))
        .map(Box::new))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EmbedImage {
    #[serde(default, deserialize_with = "optional_url")]
    pub proxy_url: Option<CompactString>,
    #[serde(default, deserialize_with = "lenient_u32")]
    pub width: Option<u32>,
    #[serde(default, deserialize_with = "lenient_u32")]
    pub height: Option<u32>,
}

#[derive(Deserialize)]
struct RawProvider {
    #[serde(
        default,
        deserialize_with = "optional_text::<_, MAX_EMBED_TITLE_CHARS>"
    )]
    name: Option<CompactString>,
}

fn provider_name<'de, D: Deserializer<'de>>(d: D) -> Result<Option<CompactString>, D::Error> {
    Ok(Option::<Lenient<RawProvider>>::deserialize(d)?
        .and_then(|p| p.0)
        .and_then(|p| p.name))
}

fn embed_image<'de, D: Deserializer<'de>>(d: D) -> Result<Option<EmbedImage>, D::Error> {
    Ok(Option::<Lenient<EmbedImage>>::deserialize(d)?.and_then(|i| i.0))
}

fn clip_duration<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(Option::<Lenient<f64>>::deserialize(d)?
        .and_then(|v| v.0)
        .map_or(0, |n| n.round() as u32))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EmbedVideo {
    #[serde(default, deserialize_with = "optional_url")]
    pub proxy_url: Option<CompactString>,
    #[serde(default, deserialize_with = "lenient_u32")]
    pub width: Option<u32>,
    #[serde(default, deserialize_with = "lenient_u32")]
    pub height: Option<u32>,
    #[serde(default, deserialize_with = "optional_url")]
    pub url: Option<CompactString>,
    #[serde(default, rename = "duration_secs", deserialize_with = "clip_duration")]
    pub duration: u32,
}

fn embed_video<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<EmbedVideo>>, D::Error> {
    Ok(Option::<Lenient<Box<EmbedVideo>>>::deserialize(d)?.and_then(|i| i.0))
}

/// A rich embed or link preview, with its text cut like message content.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Embed {
    #[serde(default, deserialize_with = "embed_video")]
    pub video: Option<Box<EmbedVideo>>,
    #[serde(
        default,
        rename = "type",
        deserialize_with = "optional_text::<_, MAX_METADATA_CHARS>"
    )]
    pub kind: Option<CompactString>,
    #[serde(
        default,
        deserialize_with = "optional_text::<_, MAX_EMBED_TITLE_CHARS>"
    )]
    pub title: Option<CompactString>,
    #[serde(
        default,
        deserialize_with = "optional_text::<_, MAX_EMBED_DESCRIPTION_CHARS>"
    )]
    pub description: Option<CompactString>,
    #[serde(default, deserialize_with = "optional_url")]
    pub url: Option<CompactString>,
    #[serde(default, deserialize_with = "lenient_u32")]
    pub color: Option<u32>,
    #[serde(default, deserialize_with = "embed_image")]
    pub thumbnail: Option<EmbedImage>,
    #[serde(default, deserialize_with = "embed_image")]
    pub image: Option<EmbedImage>,
    #[serde(default, deserialize_with = "provider_name")]
    pub provider: Option<CompactString>,
    /// `author.name`.
    #[serde(default, deserialize_with = "provider_name")]
    pub author: Option<CompactString>,
    /// `footer.text`.
    #[serde(default, deserialize_with = "footer_text")]
    pub footer: Option<CompactString>,
    /// At most 25, as Discord allows.
    #[serde(default, deserialize_with = "embed_fields")]
    pub fields: SmallVec<[EmbedField; 1]>,
}

/// A name/value pair of a rich embed (bots use them instead of a description).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EmbedField {
    #[serde(default, deserialize_with = "bounded_text::<_, MAX_EMBED_TITLE_CHARS>")]
    pub name: CompactString,
    #[serde(default, deserialize_with = "bounded_text::<_, MAX_EMBED_FIELD_CHARS>")]
    pub value: CompactString,
}

const MAX_EMBED_FIELDS: usize = 25;
const MAX_EMBED_FIELD_CHARS: usize = 1024;

fn embed_fields<'de, D: Deserializer<'de>>(d: D) -> Result<SmallVec<[EmbedField; 1]>, D::Error> {
    bounded_list::<_, _, MAX_EMBED_FIELDS>(d)
}

#[derive(Deserialize)]
struct RawFooter {
    #[serde(
        default,
        deserialize_with = "optional_text::<_, MAX_EMBED_DESCRIPTION_CHARS>"
    )]
    text: Option<CompactString>,
}

fn footer_text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<CompactString>, D::Error> {
    Ok(Option::<Lenient<RawFooter>>::deserialize(d)?
        .and_then(|p| p.0)
        .and_then(|p| p.text))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MessageMentions {
    pub user: bool,
    pub role: bool,
    /// Discord sets the same flag for @everyone and @here.
    pub everyone: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: u64,
    pub channel_id: u64,
    pub author: User,
    pub content: CompactString,
    pub timestamp: CompactString,
    pub edited: bool,
    pub referenced_id: Option<u64>,
    pub mentions: MessageMentions,
    pub reactions: SmallVec<[Reaction; 2]>,
    /// At most 10.
    pub attachments: SmallVec<[Attachment; 1]>,
    /// At most 5.
    pub embeds: SmallVec<[Embed; 1]>,
    /// Discord's message `type` (0 normal, 19 reply, 7 join, …).
    pub kind: u8,
    /// Components, polls, stickers, forwards…; `None` for a plain message.
    pub extra: Option<Box<Extra>>,
}

impl Message {
    pub fn mentions_me(&self) -> bool {
        self.mentions.user || self.mentions.role || self.mentions.everyone
    }
}

#[derive(Deserialize)]
pub(crate) struct RawReference {
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub message_id: Option<u64>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub channel_id: Option<u64>,
}

/// Bounded role IDs from a gateway message, before matching our membership.
#[derive(Default, Deserialize)]
pub struct MentionRoles(
    #[serde(deserialize_with = "bounded_ids::<_, _, MAX_ROLES>")] pub(crate) Vec<Sf>,
);

/// Wire data. Only the result of matching role IDs is kept in a message.
#[derive(Deserialize)]
pub(crate) struct RawMessage {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub channel_id: u64,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub guild_id: Option<u64>,
    pub author: User,
    /// Apodo y avatar del autor en el servidor (solo MESSAGE_CREATE).
    #[serde(default)]
    pub member: Option<Lenient<crate::voice::MemberLook>>,
    #[serde(default, deserialize_with = "bounded_text::<_, MAX_CONTENT_CHARS>")]
    pub content: CompactString,
    #[serde(default, deserialize_with = "timestamp")]
    pub timestamp: CompactString,
    #[serde(default)]
    pub edited_timestamp: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    pub message_reference: Option<RawReference>,
    /// El mensaje al que responde, tal como era al enviarse.
    #[serde(default)]
    pub referenced_message: Option<Box<Lenient<RawMessage>>>,
    #[serde(default)]
    pub mention_everyone: bool,
    #[serde(default, deserialize_with = "bounded_ids::<_, _, MAX_USER_IDS>")]
    pub mentions: Vec<Mentioned>,
    #[serde(default)]
    pub mention_roles: MentionRoles,
    #[serde(default, deserialize_with = "bounded_reactions")]
    pub reactions: SmallVec<[Reaction; 2]>,
    #[serde(default, deserialize_with = "attachments")]
    pub attachments: SmallVec<[Attachment; 1]>,
    #[serde(default, deserialize_with = "embeds")]
    pub embeds: SmallVec<[Embed; 1]>,
    #[serde(rename = "type", default, deserialize_with = "lenient_u32")]
    pub kind: Option<u32>,
    #[serde(default, deserialize_with = "crate::message_extra::components")]
    pub components: Vec<Part>,
    #[serde(default, deserialize_with = "crate::message_extra::stickers")]
    pub sticker_items: SmallVec<[Sticker; 1]>,
    #[serde(default, deserialize_with = "crate::message_extra::poll")]
    pub poll: Option<Poll>,
    #[serde(default, deserialize_with = "crate::message_extra::snapshot")]
    pub message_snapshots: Option<Box<Snapshot>>,
    #[serde(default, deserialize_with = "crate::message_extra::command")]
    pub interaction_metadata: Option<CompactString>,
    #[serde(default, deserialize_with = "crate::message_extra::command")]
    pub interaction: Option<CompactString>,
    #[serde(default, deserialize_with = "crate::message_extra::call")]
    pub call: Option<CallInfo>,
    /// El hilo que salió de este mensaje.
    #[serde(default, deserialize_with = "crate::message_extra::thread")]
    pub thread: Option<Box<ThreadRef>>,
}

/// Message types whose text the client builds itself (joins, boosts, pins…).
pub fn is_system_kind(kind: u8) -> bool {
    !matches!(kind, 0 | 19 | 20 | 23)
}

impl RawMessage {
    pub fn into_message(self, me: u64, role: bool) -> Message {
        let kind = self.kind.and_then(|k| u8::try_from(k).ok()).unwrap_or(0);
        // «Empezó un hilo» (18): la referencia lleva a él.
        let thread = self.thread.or_else(|| {
            let id = self.message_reference.as_ref()?.channel_id?;
            (kind == 18 && id != self.channel_id).then(|| {
                Box::new(ThreadRef {
                    id,
                    name: self.content.clone(),
                    messages: 0,
                })
            })
        });
        let quoted = self.referenced_message.and_then(|m| m.0).map(|m| {
            let m = m.into_message(me, false);
            Box::new(Quoted {
                text: crate::message_extra::quote(&m),
                author: m.author,
            })
        });
        let names = if self.content.contains("<@") {
            let named = self.mentions.iter();
            let named = named.filter_map(|u| Some((u.id, u.name()?)));
            named.take(MAX_MENTION_NAMES).collect()
        } else {
            Vec::new()
        };
        let extra = Extra {
            quoted,
            names,
            thread,
            parts: self.components,
            stickers: self.sticker_items,
            poll: self.poll,
            forwarded: self.message_snapshots,
            command: self.interaction_metadata.or(self.interaction),
            target: if is_system_kind(kind) {
                self.mentions.first().map(|u| u.id)
            } else {
                None
            },
            call: self.call,
        };
        Message {
            kind,
            extra: (!extra.is_empty()).then(|| Box::new(extra)),
            id: self.id,
            channel_id: self.channel_id,
            author: self.author,
            content: self.content,
            timestamp: self.timestamp,
            edited: self.edited_timestamp.is_some(),
            referenced_id: self.message_reference.and_then(|r| r.message_id),
            mentions: MessageMentions {
                user: self.mentions.iter().any(|u| u.id == me),
                role,
                everyone: self.mention_everyone,
            },
            reactions: self.reactions,
            attachments: self.attachments,
            embeds: self.embeds,
        }
    }
}

/// Discord's `message_notifications` level after resolving inheritance.
pub const NOTIFY_ALL: u8 = 0;
pub const NOTIFY_MENTIONS: u8 = 1;
pub const NOTIFY_NOTHING: u8 = 2;

/// A mute with an optional end (`mute_config.end_time`, Unix ms).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mute {
    pub muted: bool,
    /// `None` while muted means until unmuted.
    pub end_ms: Option<u64>,
}

impl Mute {
    /// An expired mute no longer counts.
    pub fn active(self, now_ms: u64) -> bool {
        self.muted && self.end_ms.is_none_or(|end| now_ms < end)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChannelOverride {
    pub channel_id: u64,
    pub mute: Mute,
    /// 0 all, 1 mentions, 2 nothing; `None` inherits (3 or missing).
    pub level: Option<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(from = "RawGuildSettings")]
pub struct GuildSettings {
    /// `None` holds the DM settings.
    pub guild_id: Option<u64>,
    pub mute: Mute,
    /// 0 all, 1 mentions, 2 nothing; `None` inherits the guild default.
    pub level: Option<u8>,
    pub suppress_everyone: bool,
    pub suppress_roles: bool,
    pub channel_overrides: Vec<ChannelOverride>,
}

impl GuildSettings {
    pub fn channel(&self, id: u64) -> Option<&ChannelOverride> {
        self.channel_overrides.iter().find(|o| o.channel_id == id)
    }
}

#[derive(Deserialize, Default)]
struct RawMuteConfig {
    #[serde(default, deserialize_with = "short_text")]
    end_time: Option<CompactString>,
}

/// 0..=2 are levels; 3 (inherit), unknown numbers and other types inherit.
fn level(raw: Option<Lenient<u8>>) -> Option<u8> {
    raw.and_then(|l| l.0).filter(|l| *l <= NOTIFY_NOTHING)
}

fn mute(muted: bool, config: Option<Lenient<RawMuteConfig>>) -> Mute {
    let end = config
        .and_then(|c| c.0)
        .and_then(|c| c.end_time)
        .filter(|t| !t.is_empty());
    Mute {
        muted,
        // An unreadable end keeps the mute: muting is the safe side.
        end_ms: end.and_then(|t| parse_iso_ms(&t)),
    }
}

#[derive(Deserialize)]
pub(crate) struct RawOverride {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub channel_id: u64,
    #[serde(default)]
    muted: bool,
    #[serde(default)]
    mute_config: Option<Lenient<RawMuteConfig>>,
    #[serde(default)]
    message_notifications: Option<Lenient<u8>>,
}

#[derive(Deserialize)]
pub(crate) struct RawGuildSettings {
    #[serde(default, deserialize_with = "present")]
    guild_id: Option<Option<Sf>>,
    #[serde(default, deserialize_with = "present")]
    muted: Option<bool>,
    #[serde(default)]
    mute_config: Option<Lenient<RawMuteConfig>>,
    #[serde(default)]
    message_notifications: Option<Lenient<u8>>,
    #[serde(default, deserialize_with = "present")]
    suppress_everyone: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    suppress_roles: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    channel_overrides: Option<CheckedList<RawOverride, MAX_CHANNEL_OVERRIDES>>,
}

impl RawGuildSettings {
    pub(crate) fn guild_id(&self) -> Option<u64> {
        self.guild_id.as_ref()?.as_ref().map(|id| id.0)
    }

    pub(crate) fn incomplete(&self) -> bool {
        let invalid = |level: &Option<Lenient<u8>>| {
            level.as_ref().is_some_and(|l| !matches!(l.0, Some(0..=3)))
        };
        self.guild_id.is_none()
            || invalid(&self.message_notifications)
            || self.channel_overrides.as_ref().is_some_and(|list| {
                list.incomplete
                    || list
                        .entries
                        .iter()
                        .any(|o| invalid(&o.message_notifications))
            })
    }

    /// Settings updates can omit unrelated fields. An explicit empty
    /// override list clears it, while omission keeps the current mutes.
    pub(crate) fn apply(self, target: &mut GuildSettings) {
        target.guild_id = self.guild_id();
        if self.muted.is_some() || self.mute_config.is_some() {
            target.mute = mute(self.muted.unwrap_or(target.mute.muted), self.mute_config);
        }
        if self.message_notifications.is_some() {
            target.level = level(self.message_notifications);
        }
        if let Some(value) = self.suppress_everyone {
            target.suppress_everyone = value;
        }
        if let Some(value) = self.suppress_roles {
            target.suppress_roles = value;
        }
        if let Some(list) = self.channel_overrides {
            target.channel_overrides = list
                .entries
                .into_iter()
                .map(|o| ChannelOverride {
                    channel_id: o.channel_id,
                    mute: mute(o.muted, o.mute_config),
                    level: level(o.message_notifications),
                })
                .collect();
        }
    }
}

impl From<RawGuildSettings> for GuildSettings {
    fn from(r: RawGuildSettings) -> Self {
        let mut settings = Self::default();
        r.apply(&mut settings);
        settings
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub guilds: Vec<GuildSettings>,
    /// READY carried settings that could not be read: mutes may be lost,
    /// so nothing notifies until a readable READY arrives.
    pub unreadable: bool,
}

impl Settings {
    /// Private balloons: only «Mensaje nuevo», no author, channel or text.
    /// No UI yet; flip this constant to enable it.
    pub const PRIVATE_NOTIFICATIONS: bool = false;

    pub fn guild(&self, guild_id: Option<u64>) -> Option<&GuildSettings> {
        self.guilds.iter().find(|g| g.guild_id == guild_id)
    }
}

/// `2026-12-17T10:00:00(.ffffff)?(Z|±HH:MM)` → Unix ms; `None` otherwise.
pub fn parse_iso_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = s.get(from..from + len)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    let mut ms = 0i64;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return None;
        }
        let digits = &s[start..i.min(start + 3)];
        ms = digits.parse::<i64>().ok()? * 10i64.pow(3 - digits.len() as u32);
    }
    let offset_min = match b.get(i) {
        None | Some(b'Z' | b'z') if b.len() <= i + 1 => 0,
        Some(sign @ (b'+' | b'-')) if b.len() == i + 6 && b[i + 3] == b':' => {
            let m = num(i + 1, 2)? * 60 + num(i + 4, 2)?;
            if *sign == b'-' { -m } else { m }
        }
        _ => return None,
    };
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let total = ((days * 24 + h) * 60 + mi - offset_min) * 60_000 + sec * 1000 + ms;
    u64::try_from(total).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(content: &str, reactions: serde_json::Value) -> Message {
        let json = json!({
            "id": 1, "channel_id": 2, "author": {"id": 3, "username": "ana"},
            "content": content, "reactions": reactions,
        });
        serde_json::from_str::<RawMessage>(&json.to_string())
            .unwrap()
            .into_message(3, false)
    }

    #[test]
    fn long_content_truncated_on_char_boundary() {
        let prefix = "é".repeat(3999);
        let m = message(&format!("{prefix}🦀extra"), json!([]));
        assert_eq!(m.content.chars().count(), 4000);
        assert_eq!(m.content, format!("{prefix}🦀"));
    }

    fn message_with(extra: serde_json::Value) -> Message {
        let mut json = json!({
            "id": 1, "channel_id": 2, "author": {"id": 3, "username": "ana"},
        });
        for (k, v) in extra.as_object().unwrap() {
            json[k] = v.clone();
        }
        serde_json::from_str::<RawMessage>(&json.to_string())
            .unwrap()
            .into_message(3, false)
    }

    #[test]
    fn voice_message_length_and_wave() {
        let a: Attachment =
            serde_json::from_str(r#"{"id":"1","duration_secs":2.5,"waveform":"AP8="}"#).unwrap();
        assert_eq!(a.voice_ms, Some(2500));
        assert_eq!(a.wave.as_deref().unwrap()[crate::media::WAVE - 1], 255);
        let a: Attachment =
            serde_json::from_str(r#"{"id":"2","duration_secs":"x","waveform":3}"#).unwrap();
        assert_eq!((a.voice_ms, a.wave), (None, None));
    }

    #[test]
    fn attachments_capped_at_10() {
        let att = |id: u64| {
            json!({
                "id": id.to_string(), "filename": "a.png", "url": "https://cdn.discordapp.com/a.png",
                "proxy_url": "https://media.discordapp.net/a.png", "width": 640, "height": 480,
                "size": 1234, "content_type": "image/png",
            })
        };
        let mut list: Vec<_> = (1..=12).map(att).collect();
        // Malformed entries are skipped, not fatal.
        list.insert(1, json!({"filename": "no id"}));
        list.insert(2, json!("nonsense"));
        let m = message_with(json!({"attachments": list}));
        assert_eq!(m.attachments.len(), 10);
        assert_eq!(m.attachments[0].id, 1);
        assert_eq!(m.attachments[9].id, 10);
        let a = &m.attachments[0];
        assert_eq!(
            (a.width, a.height, a.size, a.content_type.as_deref()),
            (Some(640), Some(480), 1234, Some("image/png"))
        );
        assert_eq!(a.proxy_url, "https://media.discordapp.net/a.png");

        let long_name = format!("{}.png", "ñ".repeat(300));
        let long_url = format!("https://cdn.discordapp.com/{}", "a".repeat(2100));
        let m = message_with(json!({"attachments": [{
            "id": 1, "filename": long_name, "url": long_url, "proxy_url": null,
            "width": -5, "height": "x", "size": 1u64 << 40,
        }]}));
        let a = &m.attachments[0];
        assert_eq!(a.filename.chars().count(), 255);
        assert_eq!(a.url, "");
        assert_eq!(a.proxy_url, "");
        assert_eq!((a.width, a.height, a.size), (None, None, u32::MAX));
        for bad in [json!(null), json!("x"), json!({"a": 1})] {
            let m = message_with(json!({"attachments": bad, "embeds": bad}));
            assert!(m.attachments.is_empty() && m.embeds.is_empty());
        }
    }

    #[test]
    fn embed_fields_capped() {
        let title = "é".repeat(300);
        let description = "🦀".repeat(3000);
        let embed = json!({
            "title": title, "description": description, "url": "https://example.com",
            "color": 0x00ff00, "provider": {"name": "YouTube", "url": "https://youtube.com"},
            "thumbnail": {"url": "https://i.ytimg.com/x.jpg", "proxy_url": "https://media.discordapp.net/external/x.jpg", "width": 1280, "height": 720},
            "image": {"proxy_url": format!("https://media.discordapp.net/{}", "b".repeat(2100))},
        });
        let mut embeds = vec![embed; 7];
        embeds.insert(0, json!(17));
        let m = message_with(json!({"embeds": embeds}));
        assert_eq!(m.embeds.len(), 5);
        let e = &m.embeds[0];
        assert_eq!(e.title.as_deref().map(|t| t.chars().count()), Some(256));
        assert_eq!(
            e.description.as_deref().map(|d| d.chars().count()),
            Some(2048)
        );
        assert_eq!(e.url.as_deref(), Some("https://example.com"));
        assert_eq!(e.color, Some(0x00ff00));
        assert_eq!(e.provider.as_deref(), Some("YouTube"));
        let thumb = e.thumbnail.as_ref().unwrap();
        assert_eq!(
            (thumb.proxy_url.as_deref(), thumb.width, thumb.height),
            (
                Some("https://media.discordapp.net/external/x.jpg"),
                Some(1280),
                Some(720)
            )
        );
        // A URL over 2048 characters is unusable once cut: it is dropped.
        assert_eq!(e.image.as_ref().unwrap().proxy_url, None);
        let m = message_with(json!({"embeds": [{"color": "red", "title": null}]}));
        assert_eq!(
            (m.embeds[0].color, m.embeds[0].title.as_deref()),
            (None, None)
        );
    }

    #[test]
    fn names_capped_at_100_chars() {
        let expected = "🌍".repeat(100);
        let name = format!("{expected}x");
        let user: User = serde_json::from_value(json!({
            "id": 3, "username": name, "global_name": name,
        }))
        .unwrap();
        assert_eq!(user.username, expected);
        assert_eq!(user.display_name(), expected);
        for guild in [
            json!({"id": 1, "name": name}),
            json!({"id": 1, "properties": {"name": name}}),
        ] {
            let json = guild.to_string();
            let raw: RawGuild = serde_json::from_str(&json).unwrap();
            assert_eq!(Guild::from(raw).name, expected);
        }
        let channel: RawChannel = serde_json::from_value(json!({
            "id": 2, "type": 0, "name": name,
        }))
        .unwrap();
        assert_eq!(channel.into_channel(&[]).unwrap().name, expected);
        let emoji: RawEmoji = serde_json::from_value(json!({"name": name})).unwrap();
        assert_eq!(emoji.key().unwrap(), expected);
    }

    #[test]
    fn avatar_discarded_over_64_chars() {
        let user = |avatar: &str| {
            serde_json::from_value::<User>(json!({
                "id": 3, "username": "ana", "avatar": avatar,
            }))
            .unwrap()
        };
        let valid = "é".repeat(64);
        assert_eq!(user(&valid).avatar.as_deref(), Some(valid.as_str()));
        assert_eq!(user(&format!("{valid}x")).avatar, None);
    }

    #[test]
    fn icon_discarded_over_64_chars_in_both_guild_formats() {
        let valid = "é".repeat(64);
        let long = format!("{valid}x");
        for (icon, expected) in [(&valid, Some(valid.as_str())), (&long, None)] {
            for guild in [
                json!({"id": 1, "icon": icon}),
                json!({"id": 1, "properties": {"icon": icon}}),
            ] {
                let json = guild.to_string();
                let raw: RawGuild = serde_json::from_str(&json).unwrap();
                assert_eq!(Guild::from(raw).icon.as_deref(), expected);
            }
        }
    }

    #[test]
    fn timestamp_empty_over_64_chars() {
        let timestamp = |value: &str| {
            serde_json::from_value::<RawMessage>(json!({
                "id": 1, "channel_id": 2, "author": {"id": 3, "username": "ana"},
                "timestamp": value,
            }))
            .unwrap()
            .into_message(3, false)
            .timestamp
        };
        let valid = "é".repeat(64);
        assert_eq!(timestamp(&valid), valid);
        assert_eq!(timestamp(&format!("{valid}x")), "");
    }

    #[test]
    fn null_timestamp_becomes_empty() {
        let raw: RawMessage = serde_json::from_str(
            r#"{"id":1,"channel_id":2,"author":{"id":3,"username":"ana","avatar":null},"timestamp":null}"#,
        )
        .unwrap();
        let message = raw.into_message(3, false);
        assert_eq!(message.timestamp, "");
        assert_eq!(message.author.avatar, None);
    }

    #[test]
    fn mentions_skip_invalid_entries_within_limit() {
        let mut mentions: Vec<_> = (1..=101).map(|id| json!({"id": id})).collect();
        mentions[1] = json!({"invalid": true});
        let data = json!({
            "id": 1, "channel_id": 2, "author": {"id": 3, "username": "ana"},
            "mentions": mentions,
        });
        let raw: RawMessage = serde_json::from_str(&data.to_string()).unwrap();
        assert_eq!(raw.mentions.len(), 99);
        assert_eq!(raw.mentions[0].id, 1);
        assert!(raw.into_message(100, false).mentions_me());
    }

    #[test]
    fn dm_keeps_recipient_avatar() {
        let raw: RawChannel = serde_json::from_str(
            r#"{"id":2,"type":1,"recipients":[{"id":"5","username":"ana","avatar":"ab12"}]}"#,
        )
        .unwrap();
        let ch = raw.into_channel(&[]).unwrap();
        assert_eq!(ch.dm_avatar(), Some(&(5, "ab12".into())));
        // Group DMs and guild channels have none.
        let raw: RawChannel = serde_json::from_str(
            r#"{"id":3,"type":3,"recipients":[{"id":"5","username":"ana","avatar":"ab12"}]}"#,
        )
        .unwrap();
        assert_eq!(raw.into_channel(&[]).unwrap().dm_avatar(), None);
    }

    #[test]
    fn recipient_ids_skip_invalid_entries_within_limit() {
        let raw: RawChannel =
            serde_json::from_str(r#"{"id":2,"type":1,"recipient_ids":["1","bad",3]}"#).unwrap();
        assert_eq!(raw.recipient_ids.len(), 2);
        assert_eq!(raw.recipient_ids[0].0, 1);
        assert_eq!(raw.recipient_ids[1].0, 3);
    }

    #[test]
    fn mentions_capped_at_100() {
        let mut mentions: Vec<_> = (1..=101).map(|id| json!({"id": id})).collect();
        mentions.push(json!({"invalid": true}));
        let data = json!({
            "id": 1, "channel_id": 2, "author": {"id": 3, "username": "ana"},
            "mentions": mentions,
        })
        .to_string();
        let parse = || serde_json::from_str::<RawMessage>(&data).unwrap();
        let raw = parse();
        assert_eq!(raw.mentions.len(), 100);
        assert!(raw.into_message(100, false).mentions_me());
        assert!(!parse().into_message(101, false).mentions_me());
    }

    #[test]
    fn recipients_capped_at_10() {
        let mut ids: Vec<_> = (1..=11).map(|id| json!(id.to_string())).collect();
        ids.push(json!({"invalid": true}));
        let users: Vec<_> = (1..=11)
            .map(|id| json!({"id": id, "username": "u"}))
            .collect();
        let data = json!({"id": 2, "type": 3, "recipient_ids": ids, "recipients": users});
        let raw: RawChannel = serde_json::from_str(&data.to_string()).unwrap();
        assert_eq!(raw.recipient_ids.len(), 10);
        assert_eq!(raw.recipient_ids[0].0, 1);
        assert_eq!(raw.recipient_ids[9].0, 10);
        assert_eq!(raw.recipients.len(), 10);
    }

    #[test]
    fn guild_channels_capped_counting_invalid_entries() {
        let mut channels: Vec<_> = vec![json!({"bad": true}); 10];
        channels.extend((1..=600).map(|id| json!({"id": id, "type": 0})));
        let json = json!({"id": 1, "channels": channels}).to_string();
        let raw: RawGuild = serde_json::from_str(&json).unwrap();
        assert_eq!(Guild::from(raw).channels.len(), 490);
    }

    #[test]
    fn guild_default_notifications() {
        for (guild, expected) in [
            (
                json!({"id": 1, "default_message_notifications": 0}),
                Some(0),
            ),
            (
                json!({"id": 1, "properties": {"default_message_notifications": 1}}),
                Some(1),
            ),
            (json!({"id": 1, "default_message_notifications": "x"}), None),
            (json!({"id": 1}), None),
        ] {
            let json = guild.to_string();
            let raw: RawGuild = serde_json::from_str(&json).unwrap();
            assert_eq!(Guild::from(raw).default_notifications, expected);
        }
    }

    #[test]
    fn iso_timestamps() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_iso_ms("2020-01-01T00:00:00.123456+00:00"),
            Some(1_577_836_800_123)
        );
        assert_eq!(
            parse_iso_ms("2020-01-01T02:00:00+02:00"),
            Some(1_577_836_800_000)
        );
        assert_eq!(parse_iso_ms("2026-12-17T10:05:00"), Some(1_797_501_900_000));
        for bad in [
            "",
            "soon",
            "2020-13-01T00:00:00Z",
            "2020-01-01T00:00:00+0200",
            "2020-01-01T00:00:00Zx",
        ] {
            assert_eq!(parse_iso_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn reactions_capped_at_20() {
        let items: Vec<_> = (0..25)
            .map(|i| json!({"emoji": {"name": i.to_string()}}))
            .collect();
        let m = message("", json!(items));
        assert_eq!(m.reactions.len(), 20);
        assert_eq!(m.reactions[19].emoji, "19");
    }

    #[test]
    fn invalid_reactions_do_not_consume_valid_slots() {
        let mut items = vec![json!({"emoji":{"name":".."}}); MAX_REACTIONS];
        items.extend([
            json!({"emoji":{"id":0,"name":null}}),
            json!({"emoji":{"id":1,"name":"bad:name"}}),
            json!({"emoji":{"name":null}}),
            json!({"emoji":{"id":"invalid"}}),
            json!({"invalid":true}),
        ]);
        items.extend((0..25).map(|i| json!({"emoji":{"name":i.to_string()}})));
        let m = message("", json!(items));
        assert_eq!(m.reactions.len(), MAX_REACTIONS);
        assert_eq!(m.reactions[0].emoji, "0");
        assert_eq!(m.reactions[19].emoji, "19");
    }

    #[test]
    fn reaction_scan_is_bounded_even_with_invalid_entries() {
        let mut items = vec![json!({"emoji":{"name":"."}}); 4 * MAX_REACTIONS - 1];
        items.push(json!({"emoji":{"name":"last"}}));
        items.push(json!({"emoji":{"name":"ignored"}}));
        let m = message("", json!(items));
        assert_eq!(m.reactions.len(), 1);
        assert_eq!(m.reactions[0].emoji, "last");
    }

    #[test]
    fn ignores_malformed_reactions_beyond_limit() {
        let mut items = vec![json!({"emoji": {"name": "x"}}); 20];
        items.push(json!({"invalid": true}));
        assert_eq!(message("", json!(items)).reactions.len(), 20);
    }

    #[test]
    fn reaction_count_saturates() {
        let m = message(
            "",
            json!([
                {"emoji":{"name":"x"}, "count": u64::MAX},
                {"emoji":{"name":"y"}, "count": 42},
            ]),
        );
        assert_eq!(m.reactions[0].count, u32::MAX);
        assert_eq!(m.reactions[1].count, 42);
    }
}
