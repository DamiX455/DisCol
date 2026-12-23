//! Client state: guilds, DMs, settings and a bounded message cache.

use crate::gateway::protocol::MAX_SEARCH_MEMBERS;
use crate::gateway::ready_split::ReadyGuilds;
use crate::model::{
    Attachment, Channel, ChannelKind, CheckedList, Embed, Guild, GuildEmoji, GuildSettings, IdOnly,
    Lenient, MAX_GUILD_CHANNELS, MAX_GUILD_EMOJIS, MAX_REACTIONS, MAX_ROLES, MentionRoles, Message,
    Overwrites, PermissionList, RawChannel, RawEmoji, RawGuild, RawGuildSettings, RawMessage,
    Reaction, Role, Settings, Sf, Thread, User, bounded_ids, snowflake, sort_channels,
};
use crate::notify_rules::{self, NotifyContext};
use crate::permissions::cache_hidden;
use crate::sorted_map::SortedMap;
use crate::voice::{GuildVoice, MembersChunk, RawCall, RawVoiceState, VoiceStates};
use compact_str::CompactString;
use serde::de::{IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use smallvec::SmallVec;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::{Duration, Instant};

// Amigos, grupos y bandeja de menciones.
#[path = "store_social.rs"]
mod social;
pub use social::Unread;

#[derive(Debug)]
pub struct StoreError(serde_json::Error);

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "bad event payload: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        StoreError(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Messages(u64),
    Channels(u64),
    /// Invalidate guilds and their dependent views (channels, voice
    /// participants and video), including on READY_SUPPLEMENTAL.
    Guilds,
    Typing {
        channel: u64,
        user: u64,
    },
    /// Who is in these voice channels or calls changed.
    Voice {
        from: Option<u64>,
        to: Option<u64>,
    },
    /// A private call started, changed who rings, or ended. `rings` signals
    /// an incoming call even in DND. The UI can check [`Store::my_status`]
    /// before playing sound. `caller` is someone already in it, when known.
    Call {
        channel: u64,
        rings: bool,
        caller: Option<u64>,
    },
    /// Our own user, status or custom status changed.
    Me,
    /// La lista de miembros abierta o la presencia de alguien de un MD.
    Members,
    /// Amigos, solicitudes o bloqueados.
    Relations,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenResult {
    Cached,
    NeedsHistory,
}

/// Messages kept per channel.
pub const CACHE_PER_CHANNEL: usize = 50;
/// Messages the most recently opened channel may hold after loading older
/// history; the others are trimmed back to [`CACHE_PER_CHANNEL`].
pub const ACTIVE_CACHE: usize = 200;
/// Channels whose messages stay in memory at once.
pub const CACHED_CHANNELS: usize = 3;
/// Aggregate limits: a hostile or broken payload cannot grow the state
/// past these, however many entries it carries.
pub const MAX_GUILDS: usize = 200;
pub const MAX_DMS: usize = 1000;
pub const MAX_USERS: usize = 5000;
pub const MAX_SETTINGS: usize = MAX_GUILDS + 50;
pub const MAX_READ_STATES: usize = 2000;
/// Read states also created for channels without one at READY.
const MAX_READ_TRACKED: usize = 2000;
pub const MAX_THREAD_SYNC_IDS: usize = MAX_GUILD_CHANNELS;
/// A REST page never holds more than this many messages.
pub const MAX_HISTORY_PAGE: usize = 100;
/// MESSAGE_DELETE_BULK ids applied per event.
pub const MAX_BULK_DELETE: usize = 100;
/// Deletions remembered so that a late history page cannot restore them.
const MAX_TOMBSTONES: usize = 200;
/// At most one read acknowledgement per channel in this window.
pub const ACK_INTERVAL: Duration = Duration::from_secs(3);

/// What to do about marking a channel as read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ack {
    /// Nothing unread.
    No,
    /// Send the ack for this message now, then mark read on success.
    Now(u64),
    /// Acked recently; ask again after this wait.
    Later(Duration),
}

#[derive(Debug, Default)]
struct ReadMark {
    last: u64,
    mentions: u32,
    /// Casi todas las marcas no tienen menciones sin leer: aparte, y solo
    /// mientras dice algo.
    detail: Option<Box<MentionDetail>>,
}

#[derive(Debug, Default, Clone)]
struct MentionDetail {
    // Exact for recent arrivals, even outside the message cache. READY
    // and older overflow counts have only an upper bound on their ids.
    recent: SmallVec<[u64; 2]>,
    older_until: Option<u64>,
    /// (visible message, mentions covered) at send time, before an
    /// arbitrarily large burst can evict those ids from the recent list.
    pending: Option<(u64, u32)>,
}

impl ReadMark {
    fn mention(&mut self, id: u64, before: Option<u64>) {
        if id <= self.last {
            return;
        }
        let d = self.detail.get_or_insert_default();
        if d.recent.contains(&id) {
            return;
        }
        if self.mentions > d.recent.len() as u32 && d.older_until.is_none() {
            d.older_until = before;
        }
        if d.recent.len() == 32 {
            d.older_until = d.older_until.max(Some(d.recent.remove(0)));
        }
        d.recent.push(id);
        self.mentions = self.mentions.saturating_add(1);
    }

    fn covered(&self, message: u64, latest: Option<u64>) -> u32 {
        let (recent, older_until) = self
            .detail
            .as_ref()
            .map_or((&[][..], None), |d| (&d.recent[..], d.older_until));
        let older = self.mentions.saturating_sub(recent.len() as u32);
        let known = recent.iter().filter(|&&id| id <= message).count() as u32;
        if Some(message) >= older_until.or(latest) {
            older.saturating_add(known)
        } else {
            known
        }
    }

    fn acknowledge(&mut self, message: u64, latest: Option<u64>, reported: Option<u32>) {
        let pending = self.detail.as_ref().and_then(|d| d.pending);
        let covered = pending
            .filter(|(id, _)| *id == message)
            .map_or_else(|| self.covered(message, latest), |(_, count)| count);
        let mut d = self.detail.take().unwrap_or_default();
        if let Some((id, count)) = &mut d.pending {
            if message >= *id {
                d.pending = None;
            } else {
                *count = count.saturating_sub(covered);
            }
        }
        self.last = message;
        d.recent.retain(|id| *id > message);
        let remaining = d.recent.len() as u32;
        let local = self.mentions.saturating_sub(covered).max(remaining);
        self.mentions = if latest.is_some_and(|last| last > message) {
            local.max(reported.unwrap_or(0))
        } else {
            reported.unwrap_or(local).max(remaining)
        };
        if self.mentions == remaining {
            d.older_until = None;
        } else if reported.is_some() {
            d.older_until = latest;
        }
        if d.pending.is_some() || d.older_until.is_some() || !d.recent.is_empty() {
            self.detail = Some(d);
        }
    }
}

/// Where a known channel lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelRef<'a> {
    /// `None` for DMs and group DMs.
    pub guild: Option<u64>,
    pub kind: ChannelKind,
    pub name: &'a str,
}

struct CachedChannel {
    id: u64,
    arrivals: Arrivals,
    msgs: Arc<Vec<Message>>,
    /// Newest known message beyond the window while browsing old history.
    newer_until: Option<u64>,
    stale: bool,
}

/// Cambios en vivo entre dos refrescos. Una ráfaga nunca retiene mensajes,
/// solo los últimos identificadores y la última reacción.
#[derive(Default)]
pub struct Arrivals {
    pub messages: [u64; 8],
    pub reaction: Option<(u64, CompactString)>,
}

#[derive(Default)]
pub struct Store {
    me: User,
    my_status: Status,
    /// Our custom status from the settings proto (may be expired).
    my_custom: Option<crate::presence::CustomStatus>,
    guilds: Vec<Guild>,
    /// Carpetas del carril, en su orden (solo lectura).
    folders: Vec<crate::folders::GuildFolder>,
    /// Channel ids are globally unique. Only store known denials.
    hidden: HashSet<u64>,
    dms: Arc<Vec<Channel>>,
    dm_index: HashMap<u64, usize>,
    settings: Settings,
    // Silencios temporales de esta sesión, independientes de los ajustes remotos.
    local_mutes: Vec<(Option<u64>, Option<u64>, u64)>,
    /// Least recently used first.
    cache: Vec<CachedChannel>,
    /// Los dos chats a la vista, cuando hay dos en paralelo: ninguno se
    /// recorta ni se suelta, y los dos cargan historial.
    viewed: [Option<u64>; 3],
    /// Channels Discord refused to open (403) in this session.
    denied: HashSet<u64>,
    /// Last read message and mention count per channel.
    read: SortedMap<ReadMark>,
    acks: Vec<(u64, Instant)>,
    /// (channel, message) deleted while its channel was loading.
    tombstones: Vec<(u64, u64)>,
    /// Bumped by every READY; REST answers from an older epoch are stale.
    epoch: u64,
    /// The last MESSAGE_CREATE, parsed and validated, for notifications.
    incoming: Option<(Message, Option<u64>)>,
    voice: VoiceStates,
    /// Lista de miembros del canal abierto (solo uno; ver `member_list`).
    members: Option<crate::member_list::MemberList>,
    /// Estado y actividad de amigos y gente de los MD (PRESENCE_UPDATE sin
    /// servidor y READY_SUPPLEMENTAL), acotado.
    peers: SortedMap<crate::rich::Presence>,
    /// `premium_type` de nuestro usuario en READY (0: sin Nitro).
    premium: u8,
    /// Sube cuando cambia un apodo o avatar de servidor ya conocido, o
    /// llegan los que faltaban: los mensajes a la vista se rehacen.
    looks: u32,
    /// Apodo con que llegó el último mensaje (para su notificación).
    incoming_nick: Option<CompactString>,
    /// Amigos, solicitudes y bloqueados.
    relations: crate::relationships::Relations,
}

/// El tipo de Nitro de nuestro usuario en READY.
#[derive(Deserialize)]
struct Premium {
    #[serde(default)]
    premium_type: Option<u8>,
}

/// Presencias ajenas guardadas como mucho.
const MAX_PEERS: usize = 2000;

/// PRESENCE_UPDATE de otra persona, o un amigo de READY_SUPPLEMENTAL.
#[derive(Deserialize)]
struct OtherPresence {
    #[serde(default)]
    user: Option<IdOnly>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    user_id: Option<u64>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    guild_id: Option<u64>,
    #[serde(flatten)]
    presence: crate::member_list::RawPresence,
}

impl OtherPresence {
    fn id(&self) -> Option<u64> {
        self.user.as_ref().map(|u| u.id).or(self.user_id)
    }
}

#[derive(Deserialize, Default)]
struct MergedPresences {
    #[serde(default, deserialize_with = "capped::<_, _, MAX_PEERS>")]
    friends: Vec<Lenient<OtherPresence>>,
}

/// Session fields from READY that the gateway session needs for RESUME.
#[derive(Clone, PartialEq, Eq)]
pub struct ReadyInfo {
    pub session_id: String,
    pub resume_gateway_url: String,
}

impl fmt::Debug for ReadyInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadyInfo").finish_non_exhaustive()
    }
}

/// Keeps the first `N` entries of a sequence and skips the rest without
/// storing them.
pub(crate) fn capped<'de, D: Deserializer<'de>, T: Deserialize<'de>, const N: usize>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    struct Capped<T, const N: usize>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for Capped<T, N> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "an array (first {N} entries kept)")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while out.len() < N {
                let Some(entry) = seq.next_element()? else {
                    return Ok(out);
                };
                out.push(entry);
            }
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(out)
        }
    }
    d.deserialize_seq(Capped::<T, N>(PhantomData))
}

/// A list that is either an array or `{ "entries": [...] }`, keeping the
/// valid entries among the first `N` positions.
#[derive(Deserialize)]
#[serde(bound(deserialize = "T: serde::de::DeserializeOwned"))]
struct Bounded<T, const N: usize>(#[serde(deserialize_with = "bounded_ids::<_, T, N>")] Vec<T>);

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: serde::de::DeserializeOwned"))]
struct Entries<T, const N: usize> {
    entries: Bounded<T, N>,
}

fn entries<T: serde::de::DeserializeOwned, const N: usize>(raw: &RawValue) -> Option<Vec<T>> {
    serde_json::from_str::<Bounded<T, N>>(raw.get())
        .or_else(|_| serde_json::from_str::<Entries<T, N>>(raw.get()).map(|e| e.entries))
        .ok()
        .map(|b| b.0)
}

fn mute_slot(
    settings: &mut Settings,
    guild: Option<u64>,
    channel: Option<u64>,
) -> Option<&mut crate::model::Mute> {
    let list = &mut settings.guilds;
    let i = list
        .iter()
        .position(|g| g.guild_id == guild)
        .unwrap_or(list.len());
    if i == list.len() {
        if i >= MAX_SETTINGS {
            return None;
        }
        list.push(GuildSettings {
            guild_id: guild,
            ..Default::default()
        });
    }
    let g = &mut list[i];
    let Some(id) = channel else {
        return Some(&mut g.mute);
    };
    let list = &mut g.channel_overrides;
    let i = list
        .iter()
        .position(|c| c.channel_id == id)
        .unwrap_or(list.len());
    if i == list.len() {
        if i >= crate::model::MAX_CHANNEL_OVERRIDES {
            return None;
        }
        list.push(crate::model::ChannelOverride {
            channel_id: id,
            ..Default::default()
        });
    }
    Some(&mut list[i].mute)
}

fn parse_settings(raw: Option<&RawValue>) -> Settings {
    #[derive(Deserialize)]
    struct Envelope {
        entries: CheckedList<RawGuildSettings, MAX_SETTINGS>,
    }
    let Some(raw) = raw else {
        return Settings::default();
    };
    let Ok(list) = parse::<CheckedList<RawGuildSettings, MAX_SETTINGS>>(raw)
        .or_else(|_| parse::<Envelope>(raw).map(|e| e.entries))
    else {
        return Settings {
            unreadable: true,
            ..Default::default()
        };
    };
    Settings {
        unreadable: list.incomplete || list.entries.iter().any(RawGuildSettings::incomplete),
        guilds: list.entries.into_iter().map(GuildSettings::from).collect(),
    }
}

#[derive(Deserialize)]
struct RawReadState {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    last_message_id: Option<u64>,
    #[serde(default)]
    mention_count: Option<Lenient<u32>>,
    /// Non-zero types are guild events and the like, not channels.
    #[serde(default)]
    read_state_type: u8,
}

/// Un servidor del READY ya convertido, sin su JSON.
pub struct ReadyGuild {
    guild: Guild,
    /// Solo en los READY sin `merged_members`.
    members: Option<Box<RawValue>>,
    voice: Option<Vec<RawVoiceState>>,
}

impl ReadyGuild {
    /// `None` si no se puede leer.
    pub fn parse(raw: &RawValue) -> Option<Self> {
        let guild: RawGuild = parse(raw).ok()?;
        Some(Self {
            members: guild.members.map(ToOwned::to_owned),
            guild: Guild::from(guild),
            voice: parse::<GuildVoice>(raw).ok().map(|v| v.voice_states),
        })
    }

    pub fn guild(&self) -> &Guild {
        &self.guild
    }
}

/// Only `user` and the session fields are required; a malformed guild,
/// channel or DM is skipped instead of failing the login.
#[derive(Deserialize)]
struct Ready<'a> {
    /// Nuestro usuario; se lee dos veces: [`User`] y [`Premium`].
    #[serde(borrow)]
    user: &'a RawValue,
    session_id: String,
    resume_gateway_url: String,
    #[serde(default, borrow)]
    sessions: Option<&'a RawValue>,
    #[serde(default, borrow)]
    user_settings: Option<&'a RawValue>,
    /// Base64 settings proto (capability USER_SETTINGS_PROTO).
    #[serde(default)]
    user_settings_proto: Option<String>,
    #[serde(default, borrow, deserialize_with = "capped::<_, _, MAX_GUILDS>")]
    guilds: Vec<&'a RawValue>,
    #[serde(default, borrow)]
    merged_members: Option<&'a RawValue>,
    #[serde(default, deserialize_with = "bounded_ids::<_, _, MAX_DMS>")]
    private_channels: Vec<RawChannel>,
    #[serde(default, deserialize_with = "bounded_ids::<_, _, MAX_USERS>")]
    users: Vec<User>,
    #[serde(default, borrow, deserialize_with = "crate::model::present")]
    user_guild_settings: Option<&'a RawValue>,
    #[serde(default, borrow)]
    read_state: Option<&'a RawValue>,
    #[serde(default, borrow)]
    relationships: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    #[default]
    Online,
    Idle,
    Dnd,
    Invisible,
}

impl From<crate::presence::Status> for Status {
    fn from(s: crate::presence::Status) -> Self {
        match s {
            crate::presence::Status::Online => Status::Online,
            crate::presence::Status::Idle => Status::Idle,
            crate::presence::Status::Dnd => Status::Dnd,
            crate::presence::Status::Invisible => Status::Invisible,
        }
    }
}

#[derive(Deserialize)]
struct SessionStatus<'a> {
    #[serde(default, borrow)]
    session_id: Option<&'a str>,
    status: Status,
}

#[derive(Deserialize)]
struct Presence {
    user: IdOnly,
    status: Status,
}

/// Prefer the aggregate session, then this connection on READY, then the
/// first recognized status. Session ids stay in the gateway, not the store.
fn session_status(sessions: &RawValue, current: Option<&str>) -> Option<Status> {
    let mut fallback = None;
    find_in_array(sessions, |raw| {
        let session = parse::<SessionStatus>(raw).ok()?;
        if session.session_id == Some("all") {
            return Some(session.status);
        }
        if fallback.is_none() || (current.is_some() && session.session_id == current) {
            fallback = Some(session.status);
        }
        None
    })
    .or(fallback)
}

/// READY_SUPPLEMENTAL: only the guilds' voice states are read.
#[derive(Deserialize)]
struct Supplemental<'a> {
    #[serde(default, borrow, deserialize_with = "capped::<_, _, MAX_GUILDS>")]
    guilds: Vec<&'a RawValue>,
    #[serde(default)]
    merged_presences: Option<Lenient<MergedPresences>>,
}

#[derive(Deserialize)]
struct CallGone {
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
}

/// One entry of `merged_members`, parallel to `guilds`.
#[derive(Deserialize)]
struct Merged<'a>(
    #[serde(borrow, deserialize_with = "capped::<_, _, MAX_GUILDS>")] Vec<&'a RawValue>,
);

#[derive(Deserialize)]
struct Member<'a> {
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    guild_id: Option<u64>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    user_id: Option<u64>,
    #[serde(default)]
    user: Option<IdOnly>,
    #[serde(default, borrow)]
    roles: Option<&'a RawValue>,
    /// Ausente no es `null`: un evento parcial no borra el apodo.
    #[serde(default, deserialize_with = "present_name")]
    nick: Option<Option<CompactString>>,
    #[serde(default, deserialize_with = "crate::model::present_icon")]
    avatar: Option<Option<CompactString>>,
}

fn present_name<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<CompactString>>, D::Error> {
    crate::model::optional_name(d).map(Some)
}

impl Member<'_> {
    fn id(&self) -> Option<u64> {
        self.user_id.or_else(|| self.user.as_ref().map(|u| u.id))
    }

    fn is_me(&self, me: u64) -> bool {
        self.id() == Some(me)
    }

    /// Nuestros roles, apodo y avatar de `guild` (lo que el evento traiga).
    fn apply_to(mut self, guild: &mut Guild) {
        if let Some(nick) = self.nick.take() {
            guild.my_nick = nick.filter(|n| !n.is_empty());
        }
        if let Some(avatar) = self.avatar.take() {
            guild.my_avatar = avatar.filter(|h| !h.is_empty());
        }
        guild.my_roles = self.role_ids();
    }

    fn role_ids(self) -> Option<Vec<u64>> {
        let roles: PermissionList<Sf, MAX_ROLES> = parse(self.roles?).ok()?;
        Some(roles.0?.iter().map(|id| id.0).collect())
    }
}

/// Search even the end of a large array without retaining a list.
fn find_in_array<T>(data: &RawValue, select: impl FnMut(&RawValue) -> Option<T>) -> Option<T> {
    struct Find<F>(F);
    impl<'de, T, F: FnMut(&RawValue) -> Option<T>> Visitor<'de> for Find<F> {
        type Value = Option<T>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("an array")
        }

        fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self::Value, A::Error> {
            while let Some(raw) = seq.next_element::<&RawValue>()? {
                if let Some(found) = (self.0)(raw) {
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    return Ok(Some(found));
                }
            }
            Ok(None)
        }
    }
    serde_json::Deserializer::from_str(data.get())
        .deserialize_seq(Find(select))
        .ok()
        .flatten()
}

/// Lo nuestro en la lista de miembros de `guild`.
fn set_own_member(guild: &mut Guild, members: Option<&RawValue>, me: u64) {
    let Some(members) = members else {
        return;
    };
    let _ = find_in_array(members, |raw| {
        let member = parse::<Member>(raw).ok()?;
        member.is_me(me).then(|| member.apply_to(guild))
    });
}

#[derive(Deserialize)]
struct RoleEvent {
    #[serde(deserialize_with = "snowflake::deserialize")]
    guild_id: u64,
    #[serde(default)]
    role: Option<Lenient<Role>>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    role_id: Option<u64>,
}

#[derive(Deserialize)]
struct ThreadSync<'a> {
    #[serde(deserialize_with = "snowflake::deserialize")]
    guild_id: u64,
    #[serde(default)]
    channel_ids: Option<Bounded<Sf, MAX_THREAD_SYNC_IDS>>,
    #[serde(borrow)]
    threads: &'a RawValue,
    /// Nuestra pertenencia: un elemento por cada hilo en el que estamos.
    #[serde(borrow, default)]
    members: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ThreadMembers<'a> {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    guild_id: u64,
    #[serde(borrow)]
    removed_member_ids: Option<&'a RawValue>,
    #[serde(borrow)]
    added_members: Option<&'a RawValue>,
}

impl ThreadMembers<'_> {
    fn membership(&self, me: u64) -> Option<bool> {
        if let Some(ids) = self.removed_member_ids
            && find_in_array(ids, |raw| (parse::<Sf>(raw).ok()?.0 == me).then_some(())).is_some()
        {
            return Some(false);
        }
        find_in_array(self.added_members?, |raw| {
            parse::<Member>(raw).ok()?.is_me(me).then_some(true)
        })
    }
}

#[derive(Deserialize)]
struct BulkDelete {
    #[serde(deserialize_with = "bounded_ids::<_, _, MAX_BULK_DELETE>")]
    ids: Vec<Sf>,
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
}

#[derive(Deserialize)]
struct MessageAck {
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    message_id: u64,
    #[serde(default)]
    mention_count: Option<Lenient<u32>>,
}

#[derive(Deserialize)]
struct EmojiUpdate {
    #[serde(deserialize_with = "snowflake::deserialize")]
    guild_id: u64,
    emojis: CheckedList<GuildEmoji, MAX_GUILD_EMOJIS>,
}

#[derive(Deserialize)]
struct GuildGone {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    /// `true` is an outage; the user is still a member.
    #[serde(default)]
    unavailable: bool,
}

#[derive(Deserialize)]
struct MessageUpdate {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    guild_id: Option<u64>,
    #[serde(default, deserialize_with = "crate::model::optional_content")]
    content: Option<CompactString>,
    #[serde(default)]
    edited_timestamp: Option<IgnoredAny>,
    #[serde(default)]
    mention_everyone: Option<bool>,
    #[serde(default, deserialize_with = "crate::model::optional_mentions")]
    mentions: Option<Vec<IdOnly>>,
    mention_roles: Option<MentionRoles>,
    /// Link previews often arrive later in an update with only this field.
    /// Absent: unchanged. A list, `[]` or an explicit `null`: replaced, so
    /// `null` clears them (Discord sends it when they are removed). The
    /// same holds for `attachments`.
    #[serde(default, deserialize_with = "present_embeds")]
    embeds: Option<SmallVec<[Embed; 1]>>,
    #[serde(default, deserialize_with = "present_attachments")]
    attachments: Option<SmallVec<[Attachment; 1]>>,
    /// Bots edit their buttons, containers and polls: present means
    /// replaced (an empty list clears them).
    #[serde(default, deserialize_with = "present_components")]
    components: Option<Vec<crate::model::Part>>,
    #[serde(default, deserialize_with = "present_poll")]
    poll: Option<Option<crate::model::Poll>>,
    /// Alguien abrió un hilo en el mensaje.
    #[serde(default, deserialize_with = "crate::message_extra::thread")]
    thread: Option<Box<crate::model::ThreadRef>>,
}

fn present_components<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Vec<crate::model::Part>>, D::Error> {
    crate::message_extra::components(d).map(Some)
}

fn present_poll<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<crate::model::Poll>>, D::Error> {
    crate::message_extra::poll(d).map(Some)
}

/// MESSAGE_POLL_VOTE_ADD / _REMOVE.
#[derive(Deserialize)]
struct PollVote {
    #[serde(deserialize_with = "snowflake::deserialize")]
    user_id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    message_id: u64,
    answer_id: u32,
}

fn present_embeds<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<SmallVec<[Embed; 1]>>, D::Error> {
    crate::model::embeds(d).map(Some)
}

fn present_attachments<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<SmallVec<[Attachment; 1]>>, D::Error> {
    crate::model::attachments(d).map(Some)
}

#[derive(Deserialize)]
struct MessageDelete {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
}

#[derive(Deserialize)]
struct ClearReactions {
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    message_id: u64,
    emoji: Option<RawEmoji>,
}

#[derive(Deserialize)]
struct ReactionEvent {
    #[serde(deserialize_with = "snowflake::deserialize")]
    user_id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    message_id: u64,
    emoji: RawEmoji,
}

#[derive(Deserialize)]
struct Typing {
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    user_id: u64,
}

fn parse<'a, T: Deserialize<'a>>(data: &'a RawValue) -> Result<T, StoreError> {
    Ok(serde_json::from_str(data.get())?)
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MemberMatch {
    pub user: User,
    #[serde(default, deserialize_with = "crate::model::optional_name")]
    pub nick: Option<CompactString>,
    /// Hash del avatar propio del servidor.
    #[serde(default, deserialize_with = "crate::model::optional_hash")]
    pub avatar: Option<CompactString>,
}

/// Parse one GUILD_MEMBERS_CHUNK for the active search, independently of
/// the voice profile cache. Ignore uncorrelated and superseded responses.
pub fn parse_member_search(
    data: &RawValue,
    guild: u64,
    nonce: u64,
) -> Result<Vec<MemberMatch>, StoreError> {
    #[derive(Deserialize)]
    struct Chunk<'a> {
        #[serde(deserialize_with = "snowflake::deserialize")]
        guild_id: u64,
        #[serde(default, borrow)]
        nonce: Option<&'a str>,
        #[serde(default, borrow)]
        members: Option<&'a RawValue>,
    }
    let chunk: Chunk = parse(data)?;
    if chunk.guild_id != guild || chunk.nonce != Some(format!("search-{nonce}").as_str()) {
        return Ok(Vec::new());
    }
    let Some(members) = chunk.members else {
        return Ok(Vec::new());
    };
    Ok(parse::<Bounded<MemberMatch, MAX_SEARCH_MEMBERS>>(members)?.0)
}

// Custom ids survive a rename or deletion. Unicode keys match exactly.
fn same_emoji(old: &str, key: &str) -> bool {
    match key.split_once(':') {
        Some((_, id)) => old.split_once(':').is_some_and(|(_, old_id)| id == old_id),
        None => old == key,
    }
}

impl CachedChannel {
    fn push_live(&mut self, m: Message, pos: usize) {
        if let Some(latest) = &mut self.newer_until {
            *latest = (*latest).max(m.id);
            return;
        }
        let limit = if self.msgs.len() > CACHE_PER_CHANNEL {
            ACTIVE_CACHE
        } else {
            CACHE_PER_CHANNEL
        };
        if self.msgs.len() == limit && pos == 0 {
            return;
        }
        let v = Arc::make_mut(&mut self.msgs);
        if v.len() == limit {
            v.remove(0);
            v.insert(pos - 1, m);
        } else {
            if v.is_empty() {
                v.reserve_exact(CACHE_PER_CHANNEL);
            }
            v.insert(pos, m);
        }
    }
}

/// Parses a REST message list (`GET /channels/{id}/messages`), keeping at
/// most [`MAX_HISTORY_PAGE`] while reading and skipping invalid entries.
/// Without a guild membership snapshot only user and everyone mentions are known.
pub fn parse_messages(json: &[u8], me: u64) -> Result<Vec<Message>, StoreError> {
    let raw: Bounded<RawMessage, MAX_HISTORY_PAGE> = serde_json::from_slice(json)?;
    Ok(raw
        .0
        .into_iter()
        .map(|m| m.into_message(me, false))
        .collect())
}

impl Store {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply_ready(&mut self, data: &RawValue) -> Result<ReadyInfo, StoreError> {
        let (prepared, info) = Self::prepare_ready(data)?;
        self.replace_ready(prepared);
        Ok(info)
    }

    /// Build the next state without holding the shared store lock.
    pub fn prepare_ready(data: &RawValue) -> Result<(Store, ReadyInfo), StoreError> {
        Self::prepare_split_ready(data, Vec::new())
    }

    /// [`Store::prepare_ready`] with the guilds already taken out of `data`
    /// and converted while it arrived ([`crate::gateway::ready_split`]).
    pub fn prepare_split_ready(
        data: &RawValue,
        guilds: ReadyGuilds,
    ) -> Result<(Store, ReadyInfo), StoreError> {
        let mut prepared = Self::new();
        let info = prepared.load_ready(data, guilds)?;
        Ok((prepared, info))
    }

    /// Publish a prepared READY. Drop the returned state after unlocking.
    pub fn replace_ready(&mut self, mut prepared: Store) -> Store {
        prepared.epoch = self.epoch.wrapping_add(1);
        if prepared.settings.unreadable
            && self.me.id == prepared.me.id
            && !self.settings.guilds.is_empty()
        {
            std::mem::swap(&mut prepared.settings.guilds, &mut self.settings.guilds);
        }
        if self.me.id == prepared.me.id {
            prepared.local_mutes = std::mem::take(&mut self.local_mutes);
            prepared.restore_mutes();
        }
        // La suscripción se repite tras cada READY: la lista sigue, vacía
        // hasta su SYNC.
        prepared.members = self
            .members
            .take()
            .map(|l| crate::member_list::MemberList::new(l.guild, l.channel));
        // El hilo archivado que se está leyendo no viene en el READY.
        let visited: Vec<Thread> = self
            .guilds
            .iter()
            .flat_map(|g| g.threads.iter().filter(|t| t.visiting).cloned())
            .collect();
        for t in visited {
            prepared.visit_thread(t);
        }
        std::mem::replace(self, prepared)
    }

    fn load_ready(
        &mut self,
        data: &RawValue,
        mut guilds: ReadyGuilds,
    ) -> Result<ReadyInfo, StoreError> {
        let r: Ready = parse(data)?;
        if guilds.is_empty() {
            guilds = r.guilds.iter().map(|raw| ReadyGuild::parse(raw)).collect();
        }
        self.me = parse(r.user)?;
        self.premium = parse::<Premium>(r.user)
            .ok()
            .and_then(|p| p.premium_type)
            .unwrap_or(0);
        let proto = r
            .user_settings_proto
            .as_deref()
            .and_then(crate::presence::decode_b64);
        let (proto_status, proto_custom) = proto
            .as_deref()
            .map(crate::presence::read_status)
            .unwrap_or_default();
        self.folders = proto
            .as_deref()
            .and_then(crate::folders::read)
            .or_else(|| crate::folders::from_json(r.user_settings?))
            .unwrap_or_default();
        self.my_custom = proto_custom;
        self.my_status = r
            .sessions
            .and_then(|sessions| session_status(sessions, Some(&r.session_id)))
            .or_else(|| {
                parse::<SessionStatus>(r.user_settings?)
                    .ok()
                    .map(|s| s.status)
            })
            .or_else(|| proto_status.map(Status::from))
            .unwrap_or_default();
        // merged_members is parallel to the original guilds array, including
        // slots for guilds we cannot parse.
        let merged: Vec<&RawValue> = r
            .merged_members
            .and_then(|raw| parse::<Merged>(raw).ok())
            .map(|m| m.0)
            .unwrap_or_default();
        let mut voice = Vec::new();
        self.guilds = Vec::with_capacity(guilds.len());
        for (i, entry) in guilds.into_iter().enumerate() {
            let Some(mut entry) = entry else { continue };
            let members = merged.get(i).copied().or(entry.members.as_deref());
            set_own_member(&mut entry.guild, members, self.me.id);
            cache_hidden(&entry.guild, self.me.id, &mut self.hidden, &self.denied);
            if let Some(states) = entry.voice {
                voice.push((entry.guild.id, states));
            }
            self.guilds.push(entry.guild);
        }
        let users = r.users;
        self.dms = Arc::new(
            r.private_channels
                .into_iter()
                .filter_map(|c| c.into_channel(&users))
                .filter(|c| c.kind.is_private())
                .collect(),
        );
        self.relations = r
            .relationships
            .map(|raw| crate::relationships::Relations::from_ready(raw, &users))
            .unwrap_or_default();
        self.name_dms();
        self.sort_dms();
        self.settings = parse_settings(r.user_guild_settings);
        self.read = r
            .read_state
            .and_then(entries::<RawReadState, MAX_READ_STATES>)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.read_state_type == 0)
            .map(|e| {
                let mark = ReadMark {
                    last: e.last_message_id.unwrap_or(0),
                    mentions: e.mention_count.and_then(|c| c.0).unwrap_or(0),
                    ..Default::default()
                };
                (e.id, mark)
            })
            .collect();
        for (id, states) in voice {
            self.voice.set_guild(id, states);
        }
        Ok(ReadyInfo {
            session_id: r.session_id,
            resume_gateway_url: r.resume_gateway_url,
        })
    }

    /// Match only our roles in this guild, including for channels outside the cache.
    pub fn mentions_own_role(
        &self,
        guild: Option<u64>,
        channel: u64,
        roles: &MentionRoles,
    ) -> bool {
        if roles.0.is_empty() {
            return false;
        }
        let guild = self.guilds.iter().find(|g| match guild {
            Some(id) => g.id == id,
            None => g.channel_ids().any(|id| id == channel),
        });
        guild
            .and_then(|g| g.my_roles.as_deref())
            .is_some_and(|mine| roles.0.iter().any(|role| mine.contains(&role.0)))
    }

    /// Merge the result of a successful send (None) or edit (Some(id)).
    /// Never generate a notification from an HTTP response. Check epoch first.
    pub fn reconcile_message(
        &mut self,
        channel: u64,
        edited: Option<u64>,
        json: &[u8],
    ) -> Result<Option<Change>, StoreError> {
        if let Some(id) = edited {
            let u: MessageUpdate = serde_json::from_slice(json)?;
            if u.channel_id != channel || u.id != id {
                return Ok(None);
            }
            return Ok(self.update_message(u));
        }
        let raw: RawMessage = serde_json::from_slice(json)?;
        if raw.channel_id != channel || raw.author.id != self.me.id || raw.id == 0 {
            return Ok(None);
        }
        Ok(self.create_message(raw, false))
    }

    fn create_message(&mut self, mut raw: RawMessage, from_gateway: bool) -> Option<Change> {
        // Un CREATE repetido no debe deshacer ediciones ni volver a avisar.
        let (ch, id) = (raw.channel_id, raw.id);
        if self.tombstones.contains(&(ch, id)) {
            return None;
        }
        let pos = self
            .messages(ch)
            .binary_search_by_key(&id, |m| m.id)
            .err()?;
        self.incoming_nick = raw
            .member
            .as_ref()
            .and_then(|m| m.0.as_ref()?.name().map(CompactString::from));
        // El apodo y el avatar del autor en el servidor, solo de los canales
        // guardados: los demás llenarían la caché sin verse.
        if let (Some(guild), Some(look)) = (raw.guild_id, raw.member.take().and_then(|m| m.0))
            && self.cache.iter().any(|c| c.id == raw.channel_id)
            && self.voice.observe_author(guild, &raw.author, look)
        {
            self.looks = self.looks.wrapping_add(1);
        }
        let role = self.mentions_own_role(raw.guild_id, raw.channel_id, &raw.mention_roles);
        let guild = raw.guild_id;
        let m = raw.into_message(self.me.id, role);
        let before = self.last_message_of(ch);
        let owner = self.record_activity(ch, id);
        if owner.is_some() {
            self.track_unread(&m, guild, before);
        }
        if from_gateway {
            self.incoming = Some((m.clone(), guild));
        }
        if let Some(cached) = self.cached_mut(ch) {
            if from_gateway
                && cached.newer_until.is_none()
                && cached.msgs.last().is_none_or(|last| last.id < id)
            {
                cached.arrivals.messages.rotate_right(1);
                cached.arrivals.messages[0] = id;
            }
            cached.push_live(m, pos);
            Some(Change::Messages(ch))
        } else {
            owner.map(Change::Channels)
        }
    }

    fn update_message(&mut self, u: MessageUpdate) -> Option<Change> {
        let me = self.me.id;
        let role = u
            .mention_roles
            .as_ref()
            .map(|roles| self.mentions_own_role(u.guild_id, u.channel_id, roles));
        let m = self.message_mut(u.channel_id, u.id)?;
        if let Some(c) = u.content {
            m.content = c;
        }
        if u.edited_timestamp.is_some() {
            m.edited = true;
        }
        if let Some(mentions) = u.mentions {
            m.mentions.user = mentions.iter().any(|x| x.id == me);
        }
        if let Some(everyone) = u.mention_everyone {
            m.mentions.everyone = everyone;
        }
        if let Some(role) = role {
            m.mentions.role = role;
        }
        if let Some(embeds) = u.embeds {
            m.embeds = embeds;
        }
        if let Some(attachments) = u.attachments {
            m.attachments = attachments;
        }
        if u.components.is_some() || u.poll.is_some() || u.thread.is_some() {
            let mut extra = m.extra.take().map(|e| *e).unwrap_or_default();
            if let Some(parts) = u.components {
                extra.parts = parts;
            }
            if let Some(poll) = u.poll {
                extra.poll = poll;
            }
            if u.thread.is_some() {
                extra.thread = u.thread;
            }
            m.extra = (!extra.is_empty()).then(|| Box::new(extra));
        }
        Some(Change::Messages(u.channel_id))
    }

    /// A vote added or removed in a cached poll.
    fn poll_vote(&mut self, v: PollVote, add: bool) -> Option<Change> {
        let mine = v.user_id == self.me.id;
        let m = self.message_mut(v.channel_id, v.message_id)?;
        let poll = m.extra.as_mut()?.poll.as_mut()?;
        let a = poll.answers.iter_mut().find(|a| a.id == v.answer_id)?;
        if mine {
            // Our own vote also arrives as REST success: count it once.
            if a.me == add {
                return None;
            }
            a.me = add;
        }
        a.votes = if add {
            a.votes.saturating_add(1)
        } else {
            a.votes.saturating_sub(1)
        };
        poll.counted = true;
        Some(Change::Messages(v.channel_id))
    }

    pub fn remove_message(&mut self, channel: u64, id: u64) -> Option<Change> {
        self.delete_messages(channel, &[id])
    }

    pub fn set_own_reaction(
        &mut self,
        channel: u64,
        id: u64,
        emoji: &str,
        add: bool,
    ) -> Option<Change> {
        if emoji.chars().nth(121).is_some() || !crate::rest::valid_reaction_key(emoji) {
            return None;
        }
        self.react(channel, id, emoji.into(), true, add)
    }

    fn react(
        &mut self,
        channel: u64,
        id: u64,
        key: CompactString,
        mine: bool,
        add: bool,
    ) -> Option<Change> {
        let m = self.message_mut(channel, id)?;
        let added = add.then(|| key.clone());
        if let Some(i) = m.reactions.iter().position(|r| same_emoji(&r.emoji, &key)) {
            let r = &mut m.reactions[i];
            // REST success and the gateway echo can arrive in either order.
            if mine && r.me == add && r.count != 0 {
                return None;
            }
            r.emoji = key;
            if mine {
                r.me = add;
            }
            if add {
                r.count = r.count.saturating_add(1);
            } else {
                r.count = r.count.saturating_sub(1);
                if r.count == 0 {
                    m.reactions.remove(i);
                }
            }
        } else if add && m.reactions.len() < MAX_REACTIONS {
            m.reactions.push(Reaction {
                emoji: key,
                count: 1,
                me: mine,
            });
        } else {
            return None;
        }
        if let Some(emoji) = added
            && let Some(cached) = self.cached_mut(channel)
        {
            cached.arrivals.reaction = Some((id, emoji));
        }
        Some(Change::Messages(channel))
    }

    /// Consume una vez las entradas del canal, sin marcar el historial REST.
    pub fn take_arrivals(&mut self, channel: u64) -> Arrivals {
        self.cached_mut(channel)
            .map(|c| std::mem::take(&mut c.arrivals))
            .unwrap_or_default()
    }

    /// Remove all reactions or all instances of one Unicode or custom key.
    pub fn clear_reactions(
        &mut self,
        channel: u64,
        id: u64,
        emoji: Option<&str>,
    ) -> Option<Change> {
        let m = self.message_mut(channel, id)?;
        let before = m.reactions.len();
        if let Some(key) = emoji {
            m.reactions.retain(|r| !same_emoji(&r.emoji, key));
        } else {
            m.reactions.clear();
        }
        (before != m.reactions.len()).then_some(Change::Messages(channel))
    }

    pub fn apply_dispatch(
        &mut self,
        kind: &str,
        data: &RawValue,
    ) -> Result<Option<Change>, StoreError> {
        Ok(match kind {
            "MESSAGE_CREATE" => self.create_message(parse(data)?, true),
            "MESSAGE_UPDATE" => self.update_message(parse(data)?),
            "MESSAGE_DELETE" => {
                let d: MessageDelete = parse(data)?;
                self.delete_messages(d.channel_id, &[d.id])
            }
            "MESSAGE_DELETE_BULK" => {
                let d: BulkDelete = parse(data)?;
                let ids: Vec<u64> = d.ids.into_iter().map(|id| id.0).collect();
                self.delete_messages(d.channel_id, &ids)
            }
            "MESSAGE_ACK" => {
                let a: MessageAck = parse(data)?;
                let Some(owner) = self.channel_owner(a.channel_id) else {
                    return Ok(None);
                };
                self.acknowledge(
                    a.channel_id,
                    a.message_id,
                    a.mention_count.and_then(|c| c.0),
                )
                .then_some(Change::Channels(owner))
            }
            "MESSAGE_POLL_VOTE_ADD" | "MESSAGE_POLL_VOTE_REMOVE" => {
                self.poll_vote(parse(data)?, kind == "MESSAGE_POLL_VOTE_ADD")
            }
            "MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE" => {
                let e: ReactionEvent = parse(data)?;
                e.emoji.key().and_then(|key| {
                    self.react(
                        e.channel_id,
                        e.message_id,
                        key,
                        e.user_id == self.me.id,
                        kind == "MESSAGE_REACTION_ADD",
                    )
                })
            }
            "MESSAGE_REACTION_REMOVE_ALL" | "MESSAGE_REACTION_REMOVE_EMOJI" => {
                let e: ClearReactions = parse(data)?;
                let key = if kind == "MESSAGE_REACTION_REMOVE_EMOJI" {
                    let Some(key) = e.emoji.and_then(RawEmoji::key) else {
                        return Ok(None);
                    };
                    Some(key)
                } else {
                    None
                };
                self.clear_reactions(e.channel_id, e.message_id, key.as_deref())
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
                let mut raw: RawChannel = parse(data)?;
                let gid = raw.guild_id;
                if raw.is_thread() || matches!(kind, "THREAD_CREATE" | "THREAD_UPDATE") {
                    return Ok(gid.and_then(|id| {
                        self.update_guild(id, |g| g.upsert_thread(raw, kind == "THREAD_CREATE"))
                    }));
                }
                let overwrites = raw.permission_overwrites.take();
                let Some(c) = raw.into_channel(&[]) else {
                    return Ok(None);
                };
                self.upsert_channel(gid, c, overwrites)
            }
            "THREAD_LIST_SYNC" => {
                let sync: ThreadSync = parse(data)?;
                let parents = sync
                    .channel_ids
                    .map(|ids| ids.0.into_iter().map(|id| id.0).collect());
                self.update_guild(sync.guild_id, |g| {
                    g.sync_threads(sync.threads, parents.as_ref());
                    if let Some(list) = sync.members {
                        find_in_array::<()>(list, |raw| {
                            let id = parse::<IdOnly>(raw).ok()?.id;
                            g.threads.iter_mut().find(|t| t.id == id)?.joined = true;
                            None
                        });
                    }
                })
            }
            "THREAD_MEMBERS_UPDATE" => {
                let e: ThreadMembers = parse(data)?;
                let Some(joined) = e.membership(self.me.id) else {
                    return Ok(None);
                };
                self.update_guild(e.guild_id, |g| {
                    if let Some(member) = g.private_membership.get_mut(&e.id) {
                        *member = joined;
                    }
                    if let Some(t) = g.threads.iter_mut().find(|t| t.id == e.id) {
                        t.joined = joined;
                    }
                })
            }
            "CHANNEL_DELETE" | "THREAD_DELETE" => {
                let raw: RawChannel = parse(data)?;
                self.drop_cache(raw.id);
                if let Some(g) = raw.guild_id {
                    self.update_guild(g, |guild| {
                        guild.retain_threads(|t| t.id != raw.id && t.parent_id != raw.id);
                        guild.channels.retain(|c| c.id != raw.id);
                        guild.overwrites.remove(&raw.id);
                    })
                } else {
                    Arc::make_mut(&mut self.dms).retain(|c| c.id != raw.id);
                    self.index_dms();
                    Some(Change::Channels(0))
                }
            }
            "GUILD_CREATE" => {
                let voice: Option<GuildVoice> = serde_json::from_str(data.get()).ok();
                let raw: RawGuild = parse(data)?;
                let members = raw.members;
                let mut g = Guild::from(raw);
                set_own_member(&mut g, members, self.me.id);
                if self.guilds.iter().any(|old| old.id == g.id) {
                    self.update_guild(g.id, |old| {
                        if members.is_none() {
                            g.my_roles = old.my_roles.take();
                            g.my_nick = old.my_nick.take();
                            g.my_avatar = old.my_avatar.take();
                        }
                        *old = g;
                    });
                } else if self.guilds.len() >= MAX_GUILDS {
                    return Ok(None);
                } else {
                    cache_hidden(&g, self.me.id, &mut self.hidden, &self.denied);
                    self.guilds.push(g);
                }
                if let Some(GuildVoice {
                    id: Some(id),
                    voice_states,
                }) = voice
                {
                    self.voice.set_guild(id, voice_states);
                }
                Some(Change::Guilds)
            }
            "GUILD_UPDATE" => {
                let mut raw: RawGuild = parse(data)?;
                self.update_guild(raw.id, |g| g.update_metadata(&mut raw))
                    .map(|_| Change::Guilds)
            }
            "GUILD_EMOJIS_UPDATE" => {
                let update: EmojiUpdate = parse(data)?;
                let Some(g) = self.guilds.iter_mut().find(|g| g.id == update.guild_id) else {
                    return Ok(None);
                };
                g.emojis = update.emojis.entries;
                Some(Change::Guilds)
            }
            "GUILD_MEMBERS_CHUNK" => {
                let chunk: MembersChunk = parse(data)?;
                let guild = chunk.guild_id;
                let changed = self.voice.apply_members_chunk(chunk);
                if changed {
                    self.looks = self.looks.wrapping_add(1);
                }
                changed.then_some(Change::Channels(guild))
            }
            "GUILD_MEMBER_UPDATE" => {
                let mut member: Member = parse(data)?;
                let (Some(guild), Some(user)) = (member.guild_id, member.id()) else {
                    return Ok(None);
                };
                if user != self.me.id {
                    let (nick, avatar) = (member.nick.take(), member.avatar.take());
                    if !self.voice.update_member(guild, user, nick, avatar) {
                        return Ok(None);
                    }
                    self.looks = self.looks.wrapping_add(1);
                    return Ok(Some(Change::Channels(guild)));
                }
                self.voice
                    .update_member(guild, user, member.nick.clone(), member.avatar.clone());
                self.looks = self.looks.wrapping_add(1);
                self.update_guild(guild, |g| member.apply_to(g))
            }
            "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" | "GUILD_ROLE_DELETE" => {
                let event: RoleEvent = parse(data)?;
                self.update_guild(event.guild_id, |g| {
                    if kind == "GUILD_ROLE_DELETE" {
                        if let Some(id) = event.role_id {
                            g.roles.remove(&id);
                            g.role_meta.remove(&id);
                            if let Some(roles) = &mut g.my_roles {
                                roles.retain(|&role| role != id);
                            }
                        }
                    } else if let Some(role) = event.role.and_then(|r| r.0)
                        && (g.roles.len() < MAX_ROLES || g.roles.contains_key(&role.id))
                    {
                        g.role_meta.insert(role.id, role.meta());
                        g.roles.insert(role.id, role.permissions);
                    } else {
                        // Malformed or overflowing updates invalidate this snapshot.
                        g.roles.clear();
                        g.role_meta.clear();
                    }
                })
            }
            "GUILD_DELETE" => {
                let gone = parse::<GuildGone>(data)?;
                if let Some(pos) = self.guilds.iter().position(|g| g.id == gone.id) {
                    let g = self.guilds.remove(pos);
                    self.voice.remove_guild(g.id);
                    for id in g.channel_ids() {
                        self.hidden.remove(&id);
                        self.denied.remove(&id);
                        self.read.remove(&id);
                        self.drop_cache(id);
                    }
                }
                if !gone.unavailable {
                    // Left or removed: its settings would only pile up.
                    self.settings.guilds.retain(|s| s.guild_id != Some(gone.id));
                    self.local_mutes
                        .retain(|(guild, _, _)| *guild != Some(gone.id));
                }
                Some(Change::Guilds)
            }
            "SESSIONS_REPLACE" => {
                let Some(status) = session_status(data, None) else {
                    return Ok(None);
                };
                self.my_status = status;
                Some(Change::Me)
            }
            "PRESENCE_UPDATE" => {
                let Ok(presence) = parse::<Presence>(data) else {
                    // Otra persona (su estado puede ser "offline").
                    return Ok(parse::<OtherPresence>(data)
                        .ok()
                        .and_then(|p| self.other_presence(&p)));
                };
                if presence.user.id != self.me.id {
                    return Ok(parse::<OtherPresence>(data)
                        .ok()
                        .and_then(|p| self.other_presence(&p)));
                }
                self.my_status = presence.status;
                Some(Change::Me)
            }
            "USER_UPDATE" => {
                let user: User = parse(data)?;
                if user.id != self.me.id {
                    return Ok(None);
                }
                self.me = user;
                Some(Change::Me)
            }
            "USER_SETTINGS_PROTO_UPDATE" => {
                #[derive(Deserialize)]
                struct Inner {
                    #[serde(rename = "type")]
                    kind: u8,
                    proto: String,
                }
                #[derive(Deserialize)]
                struct ProtoUpdate {
                    settings: Inner,
                }
                let u: ProtoUpdate = parse(data)?;
                if u.settings.kind != 1 {
                    return Ok(None);
                }
                let Some(blob) = crate::presence::decode_b64(&u.settings.proto) else {
                    return Ok(None);
                };
                let folders = crate::folders::read(&blob).filter(|f| *f != self.folders);
                let moved = folders.is_some();
                if let Some(folders) = folders {
                    self.folders = folders;
                }
                let (status, custom) = crate::presence::read_status(&blob);
                if status.is_none() && custom.is_none() {
                    // A partial update of other settings.
                    return Ok(moved.then_some(Change::Guilds));
                }
                // `status` (11) llega entero: sin estado personalizado
                // dentro, es que se borró.
                if let Some(status) = status {
                    self.my_status = status.into();
                }
                self.my_custom = custom;
                // `Guilds` rehace el carril; el estado propio se relee igual.
                Some(if moved { Change::Guilds } else { Change::Me })
            }
            "VOICE_STATE_UPDATE" => {
                let raw: RawVoiceState = parse(data)?;
                let known = raw
                    .guild_id
                    .is_some_and(|id| self.guilds.iter().any(|g| g.id == id));
                let known_dm = |id: u64| self.dm_index.contains_key(&id);
                self.voice
                    .update(raw, known, known_dm)
                    .map(|m| Change::Voice {
                        from: m.from,
                        to: m.to,
                    })
            }
            "GUILD_MEMBER_LIST_UPDATE" => {
                let Some(list) = self.members.as_mut() else {
                    return Ok(None);
                };
                let guild = self.guilds.iter().find(|g| g.id == list.guild);
                let color_of = |roles: &[u64]| -> Option<u32> {
                    let g = guild?;
                    roles
                        .iter()
                        .filter_map(|r| g.role_meta.get(r))
                        .filter(|m| m.color != 0)
                        .max_by_key(|m| m.position)
                        .map(|m| m.color)
                };
                list.apply(data, &color_of).then_some(Change::Members)
            }
            "READY_SUPPLEMENTAL" => {
                let r: Supplemental = parse(data)?;
                let known: HashSet<u64> = self.guilds.iter().map(|g| g.id).collect();
                self.voice
                    .set_guilds_from(&r.guilds, |id| known.contains(&id));
                let friends = r
                    .merged_presences
                    .and_then(|m| m.0)
                    .map(|m| m.friends)
                    .unwrap_or_default();
                for p in friends.into_iter().filter_map(|p| p.0) {
                    self.set_peer(&p);
                }
                Some(Change::Guilds)
            }
            "CALL_CREATE" | "CALL_UPDATE" => {
                let raw: RawCall = parse(data)?;
                let channel = raw.channel_id;
                if self.dm(channel).is_none() {
                    return Ok(None);
                }
                let Some((rings, caller)) =
                    self.voice
                        .upsert_call(raw, kind == "CALL_CREATE", self.me.id)
                else {
                    return Ok(None);
                };
                Some(Change::Call {
                    channel,
                    rings,
                    caller,
                })
            }
            "CALL_DELETE" => {
                let gone: CallGone = parse(data)?;
                self.voice
                    .delete_call(gone.channel_id)
                    .then_some(Change::Call {
                        channel: gone.channel_id,
                        rings: false,
                        caller: None,
                    })
            }
            "TYPING_START" => {
                let t: Typing = parse(data)?;
                Some(Change::Typing {
                    channel: t.channel_id,
                    user: t.user_id,
                })
            }
            "USER_GUILD_SETTINGS_UPDATE" => {
                let Some(raw) = parse::<RawGuildSettings>(data)
                    .ok()
                    .filter(|s| !s.incomplete())
                else {
                    self.settings.unreadable = true;
                    return Ok(Some(Change::Guilds));
                };
                let list = &mut self.settings.guilds;
                match list.iter().position(|x| x.guild_id == raw.guild_id()) {
                    Some(i) => raw.apply(&mut list[i]),
                    None if list.len() < MAX_SETTINGS => list.push(raw.into()),
                    None => self.settings.unreadable = true,
                }
                self.restore_mutes();
                Some(Change::Guilds)
            }
            _ => self.social_dispatch(kind, data)?,
        })
    }

    /// Marks the channel as most recently used. Keeps at most
    /// [`CACHED_CHANNELS`] channels with messages; the oldest one is freed.
    pub fn open_channel(&mut self, id: u64) -> OpenResult {
        if let Some(pos) = self.cache.iter().position(|c| c.id == id) {
            let entry = self.cache.remove(pos);
            let empty = entry.msgs.is_empty() || entry.stale || entry.newer_until.is_some();
            self.cache.push(entry);
            self.trim_inactive();
            return if empty {
                OpenResult::NeedsHistory
            } else {
                OpenResult::Cached
            };
        }
        if self.cache.len() >= CACHED_CHANNELS {
            // Dropping the Vec frees its buffer. Nunca un chat a la vista.
            let oldest = self.cache.iter().position(|c| !self.is_viewed(c.id));
            drop(self.cache.remove(oldest.unwrap_or(0)));
        }
        self.cache.push(CachedChannel {
            id,
            arrivals: Arrivals::default(),
            msgs: Arc::default(),
            newer_until: None,
            stale: false,
        });
        self.trim_inactive();
        OpenResult::NeedsHistory
    }

    /// Hasta tres chats en paralelo (`[None; 3]`: uno solo, como siempre).
    pub fn set_viewed(&mut self, viewed: [Option<u64>; 3]) {
        self.viewed = viewed;
    }

    /// Se cerró un chat de los dos: sus mensajes se sueltan enteros.
    pub fn close_channel(&mut self, id: u64) {
        self.viewed = [None; 3];
        self.drop_cache(id);
    }

    fn is_viewed(&self, id: u64) -> bool {
        self.viewed.contains(&Some(id))
    }

    /// Posición en `cache` de un canal a la vista: el último abierto o uno
    /// de los dos en paralelo.
    fn on_view(&self, channel: u64) -> Option<usize> {
        let at = self.cache.iter().position(|c| c.id == channel)?;
        (at + 1 == self.cache.len() || self.is_viewed(channel)).then_some(at)
    }

    /// Stores REST history (Discord sends newest first). Live messages that
    /// arrived meanwhile are kept. Ignored if the channel is no longer open.
    pub fn insert_history(&mut self, channel: u64, mut msgs: Vec<Message>) {
        self.keep_valid(channel, &mut msgs);
        let Some(c) = self.cached_mut(channel) else {
            return;
        };
        msgs.sort_unstable_by_key(|m| m.id);
        msgs.dedup_by_key(|m| m.id);
        if c.newer_until.is_none() {
            let live = Arc::unwrap_or_clone(std::mem::take(&mut c.msgs));
            let newest = msgs.last().map_or(0, |m| m.id);
            for m in live {
                if m.id > newest {
                    msgs.push(m);
                } else if let Ok(i) = msgs.binary_search_by_key(&m.id, |row| row.id) {
                    msgs[i] = m;
                }
            }
        }
        if msgs.len() > CACHE_PER_CHANNEL {
            msgs.drain(..msgs.len() - CACHE_PER_CHANNEL);
        }
        msgs.shrink_to_fit();
        c.msgs = Arc::new(msgs);
        c.newer_until = None;
        c.stale = false;
        self.want_authors(channel);
    }

    /// Pide el perfil de servidor de los autores de `channel` que falten:
    /// el historial de REST no trae su apodo ni su avatar.
    fn want_authors(&mut self, channel: u64) {
        let Some(guild) = self.channel_owner(channel).filter(|&g| g != 0) else {
            return;
        };
        let me = self.me.id;
        let Some(c) = self.cache.iter().find(|c| c.id == channel) else {
            return;
        };
        let msgs = Arc::clone(&c.msgs);
        let users = msgs.iter().map(|m| m.author.id).filter(|&id| id != me);
        self.voice.want_members(guild, users);
    }

    /// Prepends older REST history (newest first, as Discord sends it) to
    /// the channel. Skips messages already cached; the channel holds at most
    /// [`ACTIVE_CACHE`] messages. Returns how many were added.
    pub fn prepend_history(&mut self, channel: u64, mut older: Vec<Message>) -> usize {
        self.keep_valid(channel, &mut older);
        let Some(at) = self.on_view(channel) else {
            return 0;
        };
        older.sort_unstable_by_key(|m| m.id);
        let c = &mut self.cache[at];
        let first = c.msgs.first().map(|m| m.id);
        older.retain(|m| first.is_none_or(|f| m.id < f));
        older.dedup_by_key(|m| m.id);
        let room = ACTIVE_CACHE.saturating_sub(c.msgs.len());
        if older.len() > room {
            // Keep the newest of the older batch, next to the cached ones.
            older.drain(..older.len() - room);
        }
        let added = older.len();
        if added > 0 {
            older.append(Arc::make_mut(&mut c.msgs));
            c.msgs = Arc::new(older);
        }
        added
    }

    /// Slide toward older messages. The cursor must still be the first
    /// cached id. Returns the number inserted, even if the length is unchanged.
    pub fn insert_before(&mut self, channel: u64, before: u64, msgs: Vec<Message>) -> usize {
        self.slide(channel, before, msgs, true)
    }

    /// Slide toward the present, accepting either order of REST results.
    pub fn insert_after(&mut self, channel: u64, after: u64, msgs: Vec<Message>) -> usize {
        self.slide(channel, after, msgs, false)
    }

    fn slide(&mut self, channel: u64, cursor: u64, mut page: Vec<Message>, older: bool) -> usize {
        let empty_response = page.is_empty();
        page.truncate(MAX_HISTORY_PAGE);
        self.keep_valid(channel, &mut page);
        let Some(c) = self
            .on_view(channel)
            .map(|at| &mut self.cache[at])
            .filter(|c| !c.stale)
        else {
            return 0;
        };
        let edge = if older { c.msgs.first() } else { c.msgs.last() };
        if edge.map(|m| m.id) != Some(cursor) {
            return 0;
        }
        page.retain(|m| if older { m.id < cursor } else { m.id > cursor });
        page.sort_unstable_by_key(|m| m.id);
        page.dedup_by_key(|m| m.id);
        let added = page.len();
        if added == 0 {
            if !older
                && empty_response
                && c.newer_until
                    .is_some_and(|id| self.tombstones.contains(&(channel, id)))
            {
                c.newer_until = None;
            }
            return 0;
        }
        let rows = Arc::make_mut(&mut c.msgs);
        let excess = (rows.len() + added).saturating_sub(ACTIVE_CACHE);
        if older {
            if excess > 0 {
                c.newer_until = c.newer_until.max(rows.last().map(|m| m.id));
                rows.truncate(rows.len() - excess);
            }
            rows.reserve_exact(added);
            rows.extend(page);
            rows.rotate_right(added);
        } else {
            rows.drain(..excess);
            rows.reserve_exact(added);
            rows.extend(page);
            if rows.last().map(|m| m.id) >= c.newer_until {
                c.newer_until = None;
            }
        }
        self.want_authors(channel);
        added
    }

    /// Live messages only advance the watermark while a gap exists.
    pub fn has_newer(&self, channel: u64) -> bool {
        self.cache
            .iter()
            .any(|c| c.id == channel && c.newer_until.is_some())
    }

    /// Cambia la ventana del canal por la página que rodea a un mensaje
    /// lejano. Queda como al subir en el historial: «hay más recientes».
    pub fn insert_around(&mut self, channel: u64, mut page: Vec<Message>) {
        self.keep_valid(channel, &mut page);
        let newest = self.last_message_of(channel);
        let Some(c) = self.cached_mut(channel) else {
            return;
        };
        page.sort_unstable_by_key(|m| m.id);
        page.dedup_by_key(|m| m.id);
        let last = page.last().map(|m| m.id);
        c.newer_until = newest.max(c.newer_until).filter(|n| Some(*n) > last);
        c.msgs = Arc::new(page);
        c.stale = false;
        self.want_authors(channel);
    }

    /// Último mensaje conocido más allá de la ventana, si hay hueco.
    pub fn gap(&self, channel: u64) -> Option<u64> {
        self.cache
            .iter()
            .find(|c| c.id == channel)
            .and_then(|c| c.newer_until)
    }

    /// Discord no tiene nada después de `cursor`: el mensaje `until` que
    /// faltaba ya no existe. No hace nada si entretanto llegó otro.
    pub fn close_gap(&mut self, channel: u64, cursor: u64, until: u64) {
        if let Some(c) = self.cached_mut(channel)
            && c.newer_until == Some(until)
            && c.msgs.last().map(|m| m.id) == Some(cursor)
        {
            c.newer_until = None;
        }
    }

    /// Guarda un hilo abierto desde una lista (archivado, o activo que no
    /// conocíamos) mientras se lee: [`Self::leave_threads`] lo suelta.
    pub fn visit_thread(&mut self, t: Thread) {
        let parent = t.parent_id;
        let Some(guild) = self
            .guilds
            .iter()
            .find(|g| g.channels.iter().any(|c| c.id == parent))
            .map(|g| g.id)
        else {
            return;
        };
        if self.thread(t.id).is_none() {
            self.update_guild(guild, |g| {
                if t.private {
                    g.private_membership.insert(t.id, true);
                }
                g.insert_thread(t);
            });
        }
    }

    /// Suelta los hilos que solo estaban aquí por haberlos abierto, menos
    /// `keep`. Si nos unimos entretanto a uno activo, se queda.
    pub fn leave_threads(&mut self, keep: &[u64]) {
        let gone = |t: &Thread| t.visiting && !keep.contains(&t.id) && (t.archived || !t.joined);
        let guilds: SmallVec<[u64; 2]> = self
            .guilds
            .iter()
            .filter(|g| g.threads.iter().any(gone))
            .map(|g| g.id)
            .collect();
        for id in guilds {
            self.update_guild(id, |g| g.retain_threads(|t| !gone(t)));
        }
    }

    /// Force a refresh on the next open after a discontinuity in dispatches.
    pub fn invalidate_history(&mut self, channel: u64) {
        if let Some(c) = self.cached_mut(channel) {
            c.stale = true;
            c.newer_until = None;
            c.msgs = Arc::default();
        }
    }

    /// Trims every channel but the most recently opened (last) back to
    /// [`CACHE_PER_CHANNEL`], dropping the oldest messages.
    fn trim_inactive(&mut self) {
        let n = self.cache.len();
        let viewed = self.viewed;
        for c in self.cache.iter_mut().take(n.saturating_sub(1)) {
            if viewed.contains(&Some(c.id)) {
                continue;
            }
            if c.newer_until.take().is_some() {
                c.stale = true;
                c.msgs = Arc::default();
            } else if c.msgs.len() > CACHE_PER_CHANNEL {
                let rows = Arc::make_mut(&mut c.msgs);
                rows.drain(..rows.len() - CACHE_PER_CHANNEL);
                rows.shrink_to_fit();
            }
        }
    }

    pub fn messages(&self, channel: u64) -> &[Message] {
        self.cache
            .iter()
            .find(|c| c.id == channel)
            .map_or(&[], |c| &c.msgs)
    }

    /// Keep only during row construction; subsequent writes use copy-on-write.
    pub fn messages_snapshot(&self, channel: u64) -> Arc<Vec<Message>> {
        self.cache
            .iter()
            .find(|c| c.id == channel)
            .map(|c| Arc::clone(&c.msgs))
            .unwrap_or_default()
    }

    pub fn guilds(&self) -> &[Guild] {
        &self.guilds
    }

    /// Las carpetas de servidores y los sueltos, en el orden del carril.
    pub fn folders(&self) -> &[crate::folders::GuildFolder] {
        &self.folders
    }

    pub fn guild_emojis(&self, guild: u64) -> &[GuildEmoji] {
        self.guilds
            .iter()
            .find(|g| g.id == guild)
            .map_or(&[], |g| &g.emojis)
    }

    /// All active threads for a parent, including hidden ones. For display
    /// use [`Self::visible_threads_of`].
    pub(crate) fn threads_of(&self, channel_id: u64) -> &[Thread] {
        for guild in &self.guilds {
            let start = guild.threads.partition_point(|t| t.parent_id < channel_id);
            let rest = &guild.threads[start..];
            let count = rest.partition_point(|t| t.parent_id == channel_id && !t.archived);
            if count != 0 {
                return &rest[..count];
            }
        }
        &[]
    }

    /// Threads and forum posts to display one level below their parent.
    pub fn visible_threads_of(&self, channel_id: u64) -> impl Iterator<Item = &Thread> {
        self.threads_of(channel_id)
            .iter()
            .filter(|t| self.channel_visible(t.id))
    }

    /// Metadata for an open thread, including after it leaves the active list.
    /// Check `channel_visible` before displaying it.
    pub fn thread(&self, id: u64) -> Option<&Thread> {
        self.guilds
            .iter()
            .flat_map(|g| &g.threads)
            .find(|t| t.id == id)
    }

    /// Visibility for the current user. DMs and unknown channels stay
    /// visible unless Discord refused them.
    pub fn channel_visible(&self, id: u64) -> bool {
        !self.hidden.contains(&id) && !self.denied.contains(&id)
    }

    /// Discord answered 403 for this channel: hide it and drop its messages.
    pub fn deny(&mut self, channel: u64) {
        self.denied.insert(channel);
        for guild in &self.guilds {
            for thread in &guild.threads {
                if thread.parent_id == channel {
                    self.hidden.insert(thread.id);
                }
            }
        }
        self.cache
            .retain(|c| c.id != channel && !self.hidden.contains(&c.id));
    }

    /// Bumped by every READY. A REST answer started in an older epoch is stale.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The last MESSAGE_CREATE (validated) and its guild id, once.
    pub fn take_incoming(&mut self) -> Option<(Message, Option<u64>)> {
        self.incoming.take()
    }

    /// Kind, name and guild (`None` for DMs) of a known channel or thread.
    pub fn channel_ref(&self, id: u64) -> Option<ChannelRef<'_>> {
        if let Some(c) = self.dm(id) {
            return Some(ChannelRef {
                guild: None,
                kind: c.kind,
                name: &c.name,
            });
        }
        for g in &self.guilds {
            if let Some(c) = g.channels.iter().find(|c| c.id == id) {
                return Some(ChannelRef {
                    guild: Some(g.id),
                    kind: c.kind,
                    name: &c.name,
                });
            }
            if let Some(t) = g.threads.iter().find(|t| t.id == id) {
                return Some(ChannelRef {
                    guild: Some(g.id),
                    kind: ChannelKind::Thread,
                    name: &t.name,
                });
            }
        }
        None
    }

    /// Guild id of a known channel, `0` for a DM.
    pub fn channel_owner(&self, id: u64) -> Option<u64> {
        self.channel_ref(id).map(|c| c.guild.unwrap_or(0))
    }

    /// The guild's `default_message_notifications`, if known.
    pub fn guild_default_notifications(&self, guild: u64) -> Option<u8> {
        self.guilds
            .iter()
            .find(|g| g.id == guild)
            .and_then(|g| g.default_notifications)
    }

    /// Use both when receiving a message and immediately before displaying
    /// a notification so thread, parent and category use the same rules.
    pub fn should_notify(&self, msg: &Message, cx: NotifyContext) -> bool {
        let guild = cx
            .guild
            .and_then(|id| self.guilds.iter().find(|g| g.id == id));
        !self.is_blocked(msg.author.id)
            && notify_rules::should_notify_in(msg, &self.settings, cx, guild)
    }

    /// Newest message id known for a channel (list metadata or cache).
    fn last_message_of(&self, id: u64) -> Option<u64> {
        let listed = self
            .dm(id)
            .map(|c| c.last_message_id)
            .or_else(|| {
                self.guilds.iter().find_map(|g| {
                    g.channels
                        .iter()
                        .find(|c| c.id == id)
                        .map(|c| c.last_message_id)
                        .or_else(|| {
                            g.threads
                                .iter()
                                .find(|t| t.id == id)
                                .map(|t| t.last_message_id)
                        })
                })
            })
            .flatten();
        let cached = self.messages(id).last().map(|m| m.id);
        listed.max(cached)
    }

    /// Whether the channel has messages newer than the last one read.
    /// Channels without a read state count as read.
    pub fn unread(&self, channel: u64) -> bool {
        // Cheap miss first: most channels have no read state.
        self.read.contains_key(&channel) && self.unread_at(channel, self.last_message_of(channel))
    }

    /// Id of the last message read in `channel`, when Discord tracks it.
    pub fn read_mark(&self, channel: u64) -> Option<u64> {
        self.read.get(&channel).map(|m| m.last)
    }

    /// [`Store::unread`] for a channel already at hand (no lookup by id).
    pub fn channel_unread(&self, c: &Channel) -> bool {
        self.unread_at(c.id, c.last_message_id)
    }

    fn unread_at(&self, channel: u64, listed: Option<u64>) -> bool {
        let Some(mark) = self.read.get(&channel) else {
            return false;
        };
        let cached = self.messages(channel).last().map(|m| m.id);
        listed.max(cached).is_some_and(|last| last > mark.last)
    }

    /// Unread mentions in a channel (every message counts in a DM).
    pub fn mention_count(&self, channel: u64) -> u32 {
        self.read.get(&channel).map_or(0, |m| m.mentions)
    }

    /// (any unread, mentions) over a guild's visible channels and threads.
    /// Muted channels (or a muted guild) light no dot; their mentions still
    /// count. `now_ms` decides whether a timed mute is still on.
    pub fn guild_unread(&self, guild: u64, now_ms: u64) -> (bool, u32) {
        let Some(g) = self.guilds.iter().find(|g| g.id == guild) else {
            return (false, 0);
        };
        let gs = self.settings.guild(Some(guild));
        let muted = |id: u64| notify_rules::channel_rules(gs, Some(g), id, now_ms).0;
        let listed = g.channels.iter().map(|c| (c.id, c.last_message_id)).chain(
            g.threads
                .iter()
                .filter(|t| !t.archived)
                .map(|t| (t.id, t.last_message_id)),
        );
        listed
            .filter(|(id, _)| self.read.contains_key(id) && self.channel_visible(*id))
            .fold((false, 0u32), |(u, m), (id, last)| {
                (
                    u || (!muted(id) && self.unread_at(id, last)),
                    m.saturating_add(self.mention_count(id)),
                )
            })
    }

    /// (any unread, mentions) over the DMs.
    pub fn dms_unread(&self) -> (bool, u32) {
        self.dms.iter().fold((false, 0u32), |(u, m), c| {
            (
                u || self.channel_unread(c),
                m.saturating_add(self.mention_count(c.id)),
            )
        })
    }

    /// Marks the channel read up to `message` locally.
    pub fn mark_read(&mut self, channel: u64, message: u64) {
        self.acknowledge(channel, message, None);
    }

    fn acknowledge(&mut self, channel: u64, message: u64, reported: Option<u32>) -> bool {
        if !self.read.contains_key(&channel) && self.read.len() >= MAX_READ_TRACKED {
            return false;
        }
        let latest = self.last_message_of(channel);
        let mark = self.read.get_or_insert_with(channel, ReadMark::default);
        if message < mark.last {
            return false;
        }
        mark.acknowledge(message, latest, reported);
        true
    }

    /// Call only for a row actually displayed in the focused channel. Do
    /// not substitute the channel's latest id on a retry.
    pub fn plan_ack_visible(&mut self, channel: u64, message: u64, now: Instant) -> Ack {
        if self.cache.last().is_none_or(|c| c.id != channel)
            || !self.channel_visible(channel)
            || self
                .read
                .get(&channel)
                .is_none_or(|mark| message <= mark.last)
            || self
                .messages(channel)
                .binary_search_by_key(&message, |m| m.id)
                .is_err()
        {
            return Ack::No;
        }
        self.reserve_ack(channel, message, now)
    }

    /// Decides the read acknowledgement for `channel`: only when it has
    /// unread messages, and at most once per [`ACK_INTERVAL`]. `Now` only
    /// reserves the slot: the caller posts the ack and calls
    /// [`Store::mark_read`] once Discord accepts it, or
    /// [`Store::ack_failed`] if it could not be sent.
    pub fn plan_ack(&mut self, channel: u64, now: Instant) -> Ack {
        if !self.unread(channel) && self.mention_count(channel) == 0 {
            return Ack::No;
        }
        let Some(last) = self.last_message_of(channel) else {
            return Ack::No;
        };
        self.reserve_ack(channel, last, now)
    }

    fn reserve_ack(&mut self, channel: u64, last: u64, now: Instant) -> Ack {
        self.acks
            .retain(|(_, at)| now.saturating_duration_since(*at) < ACK_INTERVAL);
        if let Some((_, at)) = self.acks.iter().find(|(c, _)| *c == channel) {
            return Ack::Later(ACK_INTERVAL.saturating_sub(now.saturating_duration_since(*at)));
        }
        self.acks.push((channel, now));
        let latest = self.last_message_of(channel);
        if let Some(mark) = self.read.get_mut(&channel) {
            let covered = mark.covered(last, latest);
            mark.detail.get_or_insert_default().pending = Some((last, covered));
        }
        Ack::Now(last)
    }

    /// The ack planned for `channel` was not sent or failed: the channel
    /// stays unread and the next trigger may try again at once.
    pub fn ack_failed(&mut self, channel: u64) {
        self.acks.retain(|(c, _)| *c != channel);
        if let Some(d) = self.read.get_mut(&channel).and_then(|m| m.detail.as_mut()) {
            d.pending = None;
        }
    }

    /// Unread bookkeeping for a new message in a known channel. `before` is
    /// the channel's newest message before this one.
    fn track_unread(&mut self, m: &Message, guild: Option<u64>, before: Option<u64>) {
        if m.author.id == self.me.id {
            self.mark_read(m.channel_id, m.id);
            return;
        }
        if !self.read.contains_key(&m.channel_id) {
            if self.read.len() >= MAX_READ_TRACKED {
                return;
            }
            let last = before.unwrap_or(0).min(m.id.saturating_sub(1));
            self.read.insert(
                m.channel_id,
                ReadMark {
                    last,
                    ..Default::default()
                },
            );
        }
        let dm = guild.is_none() && self.dm(m.channel_id).is_some();
        let gs = self.settings.guild(guild);
        let mentioned = m.mentions.user
            || (m.mentions.role && !gs.is_some_and(|g| g.suppress_roles))
            || (m.mentions.everyone && !gs.is_some_and(|g| g.suppress_everyone));
        if let Some(mark) = self.read.get_mut(&m.channel_id)
            && m.id > mark.last
            && (dm || mentioned)
        {
            mark.mention(m.id, before);
        }
    }

    /// Drops history entries from another channel and ones deleted while
    /// the channel was loading.
    fn keep_valid(&self, channel: u64, msgs: &mut Vec<Message>) {
        msgs.retain(|m| m.channel_id == channel && !self.tombstones.contains(&(channel, m.id)));
    }

    fn delete_messages(&mut self, channel: u64, ids: &[u64]) -> Option<Change> {
        let c = self.cache.iter_mut().find(|c| c.id == channel)?;
        let removed = ids
            .iter()
            .any(|id| c.msgs.binary_search_by_key(id, |m| m.id).is_ok());
        if removed {
            Arc::make_mut(&mut c.msgs).retain(|m| !ids.contains(&m.id));
        }
        // A page in flight may still carry them.
        for &id in ids {
            if self.tombstones.contains(&(channel, id)) {
                continue;
            }
            if self.tombstones.len() >= MAX_TOMBSTONES {
                self.tombstones.remove(0);
            }
            self.tombstones.push((channel, id));
        }
        removed.then_some(Change::Messages(channel))
    }

    pub fn dms(&self) -> &[Channel] {
        &self.dms
    }

    pub fn dm(&self, id: u64) -> Option<&Channel> {
        self.dms.get(*self.dm_index.get(&id)?)
    }

    /// Clone the handle while locked, then build rows outside the lock.
    pub fn dms_snapshot(&self) -> Arc<Vec<Channel>> {
        Arc::clone(&self.dms)
    }

    fn index_dms(&mut self) {
        self.dm_index.clear();
        self.dm_index
            .extend(self.dms.iter().enumerate().map(|(i, c)| (c.id, i)));
    }

    fn sort_dms(&mut self) {
        Arc::make_mut(&mut self.dms)
            .sort_unstable_by_key(|c| std::cmp::Reverse((c.last_message_id, c.id)));
        self.index_dms();
    }

    /// Apply the successful POST response. A new empty DM must be openable
    /// even if the list already holds MAX_DMS active conversations.
    pub fn apply_dm(&mut self, json: &[u8]) -> Result<Option<u64>, StoreError> {
        let raw: RawChannel = serde_json::from_slice(json)?;
        if raw.guild_id.is_some() || raw.id == 0 {
            return Ok(None);
        }
        let Some(c) = raw.into_channel(&[]).filter(|c| c.kind == ChannelKind::Dm) else {
            return Ok(None);
        };
        let id = c.id;
        if self.dm(id).is_none()
            && self.dms.len() >= MAX_DMS
            && let Some(gone) = Arc::make_mut(&mut self.dms).pop()
        {
            self.dm_index.remove(&gone.id);
            self.drop_cache(gone.id);
        }
        self.upsert_channel(None, c, None);
        Ok(Some(id))
    }

    fn restore_mutes(&mut self) {
        for &(guild, channel, end) in &self.local_mutes {
            if let Some(slot) = mute_slot(&mut self.settings, guild, channel)
                && (!slot.muted || slot.end_ms.is_some_and(|old| old < end))
            {
                *slot = crate::model::Mute {
                    muted: true,
                    end_ms: Some(end),
                };
            }
        }
    }

    /// Devuelve None si la acción corresponde a un ajuste anterior de Discord.
    pub fn local_mute(
        &mut self,
        guild: Option<u64>,
        channel: Option<u64>,
        duration: crate::channel_ops::MuteFor,
        now: u64,
    ) -> Option<bool> {
        use crate::channel_ops::MuteFor;
        let settings = &mut self.settings;
        self.local_mutes.retain(|&(guild, channel, end)| {
            if end > now {
                return true;
            }
            if let Some(g) = settings.guilds.iter_mut().find(|g| g.guild_id == guild) {
                g.channel_overrides.retain(|o| {
                    Some(o.channel_id) != channel || o.level.is_some() || o.mute.end_ms != Some(end)
                });
            }
            false
        });
        let at = self
            .local_mutes
            .iter()
            .position(|&(g, c, _)| (g, c) == (guild, channel));
        match duration {
            MuteFor::Minutes(minutes) => {
                if at.is_none() && self.local_mutes.len() >= 256 {
                    return Some(false);
                }
                let end = now.saturating_add(u64::from(minutes) * 60_000);
                let Some(slot) = mute_slot(&mut self.settings, guild, channel) else {
                    return Some(false);
                };
                if slot.active(now) && at.is_none_or(|i| slot.end_ms != Some(self.local_mutes[i].2))
                {
                    return Some(false);
                }
                *slot = crate::model::Mute {
                    muted: true,
                    end_ms: Some(end),
                };
                if let Some(i) = at {
                    self.local_mutes[i].2 = end;
                } else {
                    self.local_mutes.push((guild, channel, end));
                }
                Some(true)
            }
            MuteFor::Off => {
                let end = self.local_mutes.swap_remove(at?).2;
                let slot = mute_slot(&mut self.settings, guild, channel)?;
                if slot.end_ms == Some(end) {
                    *slot = Default::default();
                    if let Some(g) = self
                        .settings
                        .guilds
                        .iter_mut()
                        .find(|g| g.guild_id == guild)
                    {
                        g.channel_overrides
                            .retain(|o| Some(o.channel_id) != channel || o.level.is_some());
                    }
                    Some(true)
                } else {
                    None
                }
            }
            MuteFor::Forever => None,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn voice(&self) -> &VoiceStates {
        &self.voice
    }

    /// Take at most one op 8 batch per guild every two seconds. Each returned
    /// (guild, user) pair is considered requested for the next five minutes.
    pub fn take_member_requests(&mut self, now: Instant) -> Vec<(u64, Vec<u64>)> {
        self.voice.take_member_requests(now)
    }

    /// Guild nickname, global name or username, plus the user's avatar hash.
    pub fn user_display(
        &self,
        guild: u64,
        user: u64,
    ) -> Option<(CompactString, Option<CompactString>)> {
        match self.own_look(guild, user) {
            Some(look) => Some((
                look.name().unwrap_or(self.me.display_name()).into(),
                look.avatar_ref(guild).or_else(|| self.me.avatar.clone()),
            )),
            None => self.voice.user_display(guild, user),
        }
    }

    /// Nuestro apodo y avatar de `guild`, si `user` somos nosotros y se
    /// conoce nuestro miembro.
    fn own_look(&self, guild: u64, user: u64) -> Option<crate::voice::MemberLook> {
        if user != self.me.id {
            return None;
        }
        let g = self.guilds.iter().find(|g| g.id == guild)?;
        g.my_roles.as_ref()?;
        Some(crate::voice::MemberLook {
            nick: g.my_nick.clone(),
            avatar: g.my_avatar.clone(),
        })
    }

    /// Nombre y avatar de `user` como se ve en `guild` (`None`: un MD): su
    /// apodo y su avatar de servidor o, si no tiene o no se conocen, los
    /// que trae `user`.
    pub fn user_look(
        &self,
        guild: Option<u64>,
        user: &User,
    ) -> (CompactString, Option<CompactString>) {
        let look = guild
            .and_then(|g| {
                let look = self
                    .own_look(g, user.id)
                    .or_else(|| self.voice.look(g, user.id))?;
                Some((
                    look.nick.clone().filter(|_| look.name().is_some()),
                    look.avatar_ref(g),
                ))
            })
            .unwrap_or_default();
        (
            look.0.unwrap_or_else(|| user.display_name().into()),
            look.1.or_else(|| user.avatar.clone()),
        )
    }

    /// Roles que se pueden mencionar; `all`: con permiso para todos.
    pub fn mentionable_roles(&self, guild: u64, all: bool) -> Vec<(u64, &str)> {
        let Some(g) = self.guilds.iter().find(|g| g.id == guild) else {
            return Vec::new();
        };
        let mut roles = self.guild_roles(guild);
        roles.retain(|r| all || g.role_meta.get(&r.0).is_some_and(|m| m.mentionable));
        roles
    }

    /// Roles de `guild` sin @everyone, del más alto al más bajo.
    pub fn guild_roles(&self, guild: u64) -> Vec<(u64, &str)> {
        let Some(g) = self.guilds.iter().find(|g| g.id == guild) else {
            return Vec::new();
        };
        let mut roles: Vec<_> = g.role_meta.iter().filter(|r| *r.0 != guild).collect();
        roles.sort_by_key(|(id, r)| (std::cmp::Reverse(r.position), **id));
        roles
            .into_iter()
            .map(|(id, r)| (*id, r.name.as_str()))
            .collect()
    }

    /// Nombre del rol `role` de `guild`.
    pub fn role_name(&self, guild: u64, role: u64) -> Option<&str> {
        let g = self.guilds.iter().find(|g| g.id == guild)?;
        g.role_meta.get(&role).map(|r| r.name.as_str())
    }

    /// Apodo del autor del último MESSAGE_CREATE en su servidor.
    pub fn incoming_nick(&self) -> Option<&str> {
        self.incoming_nick.as_deref()
    }

    /// Cambia cuando hay que volver a leer [`Store::user_look`].
    pub fn looks_version(&self) -> u32 {
        self.looks
    }

    /// Nitro completo (`premium_type` 2): avatar, banner y biografía
    /// distintos en cada servidor. Nitro Basic y Classic no los incluyen.
    pub fn server_profiles(&self) -> bool {
        self.premium == 2
    }

    /// Own gateway status. A READY without a recognized status defaults to online.
    pub fn my_status(&self) -> &'static str {
        match self.my_status {
            Status::Online => "online",
            Status::Idle => "idle",
            Status::Dnd => "dnd",
            Status::Invisible => "invisible",
        }
    }

    pub fn me(&self) -> &User {
        &self.me
    }

    /// Caracteres por mensaje que Discord acepta a esta cuenta: 4000 con
    /// Nitro o Nitro Basic (`premium_type` 2 o 3), 2000 si no.
    pub fn message_limit(&self) -> usize {
        if matches!(self.premium, 2 | 3) {
            4000
        } else {
            2000
        }
    }

    /// Our custom status as last saved (may be expired: check
    /// [`CustomStatus::active`](crate::presence::CustomStatus::active)).
    pub fn my_custom_status(&self) -> Option<&crate::presence::CustomStatus> {
        self.my_custom.as_ref()
    }

    /// What we just chose, before Discord echoes it back.
    pub fn set_my_presence(
        &mut self,
        status: crate::presence::Status,
        custom: Option<crate::presence::CustomStatus>,
    ) {
        self.my_status = status.into();
        self.my_custom = custom;
    }

    /// The user object Discord answered a profile change with.
    pub fn update_me(&mut self, body: &[u8]) -> bool {
        match serde_json::from_slice::<User>(body) {
            Ok(user) if user.id == self.me.id => {
                self.me = user;
                true
            }
            _ => false,
        }
    }

    fn cached_mut(&mut self, channel: u64) -> Option<&mut CachedChannel> {
        self.cache.iter_mut().find(|c| c.id == channel)
    }

    fn drop_cache(&mut self, channel: u64) {
        self.cache.retain(|c| c.id != channel);
    }

    fn message_mut(&mut self, channel: u64, id: u64) -> Option<&mut Message> {
        let c = self.cached_mut(channel)?;
        let i = c.msgs.binary_search_by_key(&id, |m| m.id).ok()?;
        Arc::make_mut(&mut c.msgs).get_mut(i)
    }

    /// Keep the latest snowflake even when messages arrive out of order.
    fn record_activity(&mut self, id: u64, message: u64) -> Option<u64> {
        if let Some(&i) = self.dm_index.get(&id) {
            let dm = &mut Arc::make_mut(&mut self.dms)[i];
            dm.last_message_id = dm.last_message_id.max(Some(message));
            self.sort_dms();
            return Some(0);
        }
        for g in &mut self.guilds {
            if let Some(c) = g.channels.iter_mut().find(|c| c.id == id) {
                c.last_message_id = c.last_message_id.max(Some(message));
                return Some(g.id);
            }
            if let Some(t) = g.threads.iter_mut().find(|t| t.id == id) {
                if Some(message) > t.last_message_id {
                    t.messages = t.messages.saturating_add(1);
                }
                t.last_message_id = t.last_message_id.max(Some(message));
                return Some(g.id);
            }
        }
        None
    }

    /// Remove old ids before mutation so deletions cannot leave stale denials.
    /// Empieza a seguir la lista de miembros de `channel` (de `guild`).
    /// `false` si ya era la seguida. Tira la anterior (RAM).
    pub fn watch_members(&mut self, guild: u64, channel: u64) -> bool {
        if self
            .members
            .as_ref()
            .is_some_and(|l| l.guild == guild && l.channel == channel)
        {
            return false;
        }
        self.members = Some(crate::member_list::MemberList::new(guild, channel));
        true
    }

    /// Deja de seguir la lista de miembros.
    pub fn unwatch_members(&mut self) {
        self.members = None;
    }

    pub fn member_list(&self) -> Option<&crate::member_list::MemberList> {
        self.members.as_ref()
    }

    /// Una reordenación REST solo cambia posiciones, nunca los permisos.
    pub fn set_role_positions(&mut self, guild: u64, positions: &[(u64, i32)]) -> bool {
        let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild) else {
            return false;
        };
        let mut changed = false;
        for &(id, position) in positions {
            if let Some(meta) = g.role_meta.get_mut(&id)
                && meta.position != position
            {
                meta.position = position;
                changed = true;
            }
        }
        changed
    }

    /// Nombre, color y posición de un rol.
    pub fn role_meta(&self, guild: u64, role: u64) -> Option<&crate::model::RoleMeta> {
        self.guilds
            .iter()
            .find(|g| g.id == guild)?
            .role_meta
            .get(&role)
    }

    /// Estado y actividad conocidos de alguien de fuera de los servidores
    /// (amigos, gente de los MD).
    pub fn peer(&self, user: u64) -> Option<&crate::rich::Presence> {
        self.peers.get(&user)
    }

    fn set_peer(&mut self, p: &OtherPresence) -> bool {
        let Some(id) = p.id().filter(|&id| id != self.me.id) else {
            return false;
        };
        let value = crate::member_list::presence_of(Some(&p.presence));
        if self.peers.get(&id) == Some(&value) {
            return false;
        }
        if self.peers.len() >= MAX_PEERS && !self.peers.contains_key(&id) {
            return false;
        }
        self.peers.insert(id, value);
        true
    }

    /// PRESENCE_UPDATE ajena. Las de servidor ya llegan por la lista de
    /// miembros: solo se guardan las de fuera.
    fn other_presence(&mut self, p: &OtherPresence) -> Option<Change> {
        if p.guild_id.is_some() {
            return None;
        }
        self.set_peer(p).then_some(Change::Members)
    }

    fn update_guild(&mut self, id: u64, update: impl FnOnce(&mut Guild)) -> Option<Change> {
        let guild = self.guilds.iter_mut().find(|g| g.id == id)?;
        // A sync or a parent deletion can remove several threads at once.
        // Track just the open ones so retained threads keep their history.
        let cached_threads: SmallVec<[u64; CACHED_CHANNELS]> = self
            .cache
            .iter()
            .filter(|c| guild.threads.iter().any(|t| t.id == c.id))
            .map(|c| c.id)
            .collect();
        for id in guild.channel_ids() {
            self.hidden.remove(&id);
        }
        update(guild);
        cache_hidden(guild, self.me.id, &mut self.hidden, &self.denied);
        // A channel that just became hidden loses its messages at once.
        let hidden = &self.hidden;
        self.cache.retain(|c| {
            (!cached_threads.contains(&c.id) || guild.threads.iter().any(|t| t.id == c.id))
                && !hidden.contains(&c.id)
        });
        Some(Change::Channels(id))
    }

    fn upsert_channel(
        &mut self,
        guild: Option<u64>,
        c: Channel,
        rules: Option<Overwrites>,
    ) -> Option<Change> {
        if c.kind.is_private() {
            let mut c = c;
            if let Some(name) = self.dm_name(&c) {
                c.name = name;
            }
            let dms = Arc::make_mut(&mut self.dms);
            match self.dm_index.get(&c.id) {
                Some(&i) => {
                    c.last_message_id = c.last_message_id.max(dms[i].last_message_id);
                    dms[i] = c;
                }
                None => dms.push(c),
            }
            self.sort_dms();
            // Over the cap, the least recently active conversation goes.
            if self.dms.len() > MAX_DMS
                && let Some(gone) = Arc::make_mut(&mut self.dms).pop()
            {
                self.dm_index.remove(&gone.id);
                self.drop_cache(gone.id);
            }
            return Some(Change::Channels(0));
        }
        self.update_guild(guild?, |g| {
            let id = c.id;
            match g.channels.iter().position(|x| x.id == id) {
                Some(i) => g.channels[i] = c,
                None if g.channels.len() < MAX_GUILD_CHANNELS => g.channels.push(c),
                None => return,
            }
            // An update without `permission_overwrites` keeps the known
            // rules (a 403 denial lives apart and stays too).
            if let Some(rules) = rules {
                g.overwrites.insert(id, rules);
            }
            sort_channels(&mut g.channels);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ChannelKind;
    use serde_json::{Value, json, value::to_raw_value};

    const READY: &str = include_str!("../tests/fixtures/ready_min.json");
    const MSG: &str = include_str!("../tests/fixtures/message_create.json");
    const ME: u64 = 100000000000000001;
    const G1: u64 = 200000000000000001;
    const GENERAL: u64 = 300000000000000001;

    fn raw(s: &str) -> Box<RawValue> {
        RawValue::from_string(s.to_owned()).unwrap()
    }

    fn ready() -> Store {
        let mut s = Store::new();
        s.apply_ready(&raw(READY)).unwrap();
        s
    }

    #[test]
    fn local_mutes_expire_and_can_be_cancelled_without_network() {
        use crate::channel_ops::MuteFor;
        let mut s = Store::new();
        for n in [15, 60, 480, 1440] {
            let end = 100 + n * 60_000;
            assert_eq!(
                s.local_mute(Some(G1), None, MuteFor::Minutes(n as u32), 100),
                Some(true)
            );
            let mute = s.settings().guild(Some(G1)).unwrap().mute;
            assert!(mute.active(end - 1));
            assert!(!mute.active(end));
            assert_eq!(s.local_mute(Some(G1), None, MuteFor::Off, 101), Some(true));
        }
        assert_eq!(
            s.local_mute(Some(G1), Some(GENERAL), MuteFor::Minutes(60), 0),
            Some(true)
        );
        s.replace_ready(Store::new());
        let settings = s.settings().guild(Some(G1)).unwrap();
        assert!(settings.channel(GENERAL).unwrap().mute.active(1));
        assert!(!settings.mute.active(1));
    }

    #[test]
    fn server_nick_and_avatar_of_authors() {
        let mut s = ready();
        let user = |id: &str| json!({"id": id, "username": "pepe", "avatar": "aa"});
        let msg = |id: &str, member: Value| {
            let v = json!({"id": id, "channel_id": GENERAL.to_string(), "guild_id": G1.to_string(),
                "author": user("77"), "content": "x", "timestamp": "2026-12-17T10:00:00Z",
                "type": 0, "member": member});
            to_raw_value(&v).unwrap()
        };
        let look = |s: &Store| {
            let u: User = serde_json::from_value(user("77")).unwrap();
            s.user_look(Some(G1), &u)
        };
        // Canal sin guardar: el apodo sirve para avisar, pero no se guarda.
        let nick = msg("500", json!({"nick": "Pepito", "avatar": "bb"}));
        s.apply_dispatch("MESSAGE_CREATE", &nick).unwrap();
        assert_eq!(s.incoming_nick(), Some("Pepito"));
        assert_eq!(look(&s), ("pepe".into(), Some("aa".into())));

        // El historial no trae el apodo: se pide una vez por autor.
        s.open_channel(GENERAL);
        let history: Vec<Message> = ["501", "502"]
            .iter()
            .map(|id| {
                serde_json::from_str::<RawMessage>(msg(id, Value::Null).get())
                    .unwrap()
                    .into_message(ME, false)
            })
            .collect();
        s.insert_history(GENERAL, history);
        assert_eq!(s.take_member_requests(Instant::now()), [(G1, vec![77])]);
        let v = s.looks_version();
        let chunk = json!({"guild_id": G1.to_string(),
            "members": [{"user": user("77"), "nick": "Pepito", "avatar": "bb"}]});
        s.apply_dispatch("GUILD_MEMBERS_CHUNK", &to_raw_value(&chunk).unwrap())
            .unwrap();
        assert_ne!(s.looks_version(), v);
        let hash = crate::cdn::member_image_ref(G1, "bb");
        assert_eq!(look(&s), ("Pepito".into(), Some(hash.clone())));

        // Un evento parcial solo cambia lo que trae; null lo quita.
        let update = |s: &mut Store, v: Value| {
            let mut v = v;
            v["guild_id"] = json!(G1.to_string());
            v["user"] = user("77");
            s.apply_dispatch("GUILD_MEMBER_UPDATE", &to_raw_value(&v).unwrap())
                .unwrap()
        };
        assert!(update(&mut s, json!({"nick": null})).is_some());
        assert_eq!(look(&s), ("pepe".into(), Some(hash)));
        assert!(update(&mut s, json!({"nick": null})).is_none());
        // En un MD, siempre el global.
        let u: User = serde_json::from_value(user("77")).unwrap();
        assert_eq!(s.user_look(None, &u).0, "pepe");
    }

    #[test]
    fn own_server_profile_is_known() {
        let mut s = ready();
        let me = s.me().clone();
        let v = json!({"guild_id": G1.to_string(), "user": {"id": ME.to_string(), "username": "yo"},
            "roles": [], "nick": "Jefa", "avatar": "cc"});
        s.apply_dispatch("GUILD_MEMBER_UPDATE", &to_raw_value(&v).unwrap())
            .unwrap();
        let hash = crate::cdn::member_image_ref(G1, "cc");
        assert_eq!(s.user_look(Some(G1), &me), ("Jefa".into(), Some(hash)));
        assert_eq!(s.user_look(None, &me).0, me.display_name());
    }

    #[test]
    fn ready_returns_session_fields() {
        let info = Store::new().apply_ready(&raw(READY)).unwrap();
        assert_eq!(info.session_id, "fakesession0001");
        assert_eq!(info.resume_gateway_url, "wss://gateway.example.invalid");
    }

    #[test]
    fn ready_debug_does_not_reveal_connection_data() {
        let info = Store::new().apply_ready(&raw(READY)).unwrap();
        let shown = format!("{info:#?}");
        assert!(!shown.contains(&info.session_id));
        assert!(!shown.contains(&info.resume_gateway_url));
    }

    #[test]
    fn ready_reads_the_message_limit() {
        let with = |premium: &str| {
            let json = format!(
                r#"{{"user":{{"id":"1","username":"a"{premium}}},"session_id":"s","resume_gateway_url":"wss://x.invalid"}}"#
            );
            let mut s = Store::new();
            s.apply_ready(&raw(&json)).unwrap();
            assert_eq!(s.me().id, 1);
            s.message_limit()
        };
        assert_eq!(with(""), 2000);
        assert_eq!(with(r#","premium_type":null"#), 2000);
        assert_eq!(with(r#","premium_type":1"#), 2000);
        assert_eq!(with(r#","premium_type":2"#), 4000);
        assert_eq!(with(r#","premium_type":3"#), 4000);
        // Raro pero sin romper el inicio de sesión.
        assert_eq!(with(r#","premium_type":"x""#), 2000);
    }

    #[test]
    fn ready_skips_malformed_entries() {
        let json = r#"{"user":{"id":"1","username":"a"},"session_id":"s","resume_gateway_url":"wss://x.invalid",
            "guilds":[{"id":"notanumber","name":"Bad"},
                      {"id":"7","name":"Good","channels":[{"id":"oops","type":0},{"id":"8","type":0,"name":"ok"}]}],
            "private_channels":[{"id":"9"},{"id":"10","type":1,"recipients":[{"id":"11","username":"p"}]}],
            "user_guild_settings":"oops"}"#;
        let mut s = Store::new();
        s.apply_ready(&raw(json)).unwrap();
        assert_eq!(s.guilds().len(), 1);
        assert_eq!(s.guilds()[0].name, "Good");
        assert_eq!(s.guilds()[0].channels.len(), 1);
        assert_eq!(s.dms().len(), 1);
        assert_eq!(s.dms()[0].name, "p");
        assert!(s.settings().guilds.is_empty());
    }

    #[test]
    fn ready_without_user_or_session_fails() {
        let mut s = Store::new();
        assert!(
            s.apply_ready(&raw(r#"{"session_id":"s","resume_gateway_url":"u"}"#))
                .is_err()
        );
        assert!(
            s.apply_ready(&raw(r#"{"user":{"id":"1","username":"a"}}"#))
                .is_err()
        );
    }

    fn msg(id: u64, channel: u64, content: &str) -> String {
        format!(
            r#"{{"id":"{id}","channel_id":"{channel}","author":{{"id":"100000000000000002","username":"rocky_pal"}},"content":"{content}","timestamp":"2026-12-17T10:00:00+00:00","edited_timestamp":null,"mentions":[],"extra":{{"x":[1,2]}}}}"#
        )
    }

    fn create(s: &mut Store, id: u64, channel: u64) -> Option<Change> {
        s.apply_dispatch("MESSAGE_CREATE", &raw(&msg(id, channel, "hi")))
            .unwrap()
    }

    fn channel(s: &Store, id: u64) -> &Channel {
        s.guilds()
            .iter()
            .flat_map(|g| &g.channels)
            .chain(s.dms())
            .find(|c| c.id == id)
            .unwrap()
    }

    #[test]
    fn ready_parses_and_ignores_extra() {
        let s = ready();
        assert_eq!(s.guilds().len(), 2);
        assert_eq!(s.dms().len(), 1);
        assert_eq!(s.me().username, "cave_tester");
        assert_eq!(s.me().id, ME);
        assert_eq!(s.guilds()[0].name, "Alpha Den");
        assert_eq!(s.guilds()[0].icon.as_deref(), Some("abc123"));
        assert_eq!(s.guilds()[1].name, "Beta Hut");
        let dm = &s.dms()[0];
        assert_eq!(dm.kind, ChannelKind::Dm);
        assert_eq!(dm.name, "Rocky Pal");
        assert_eq!(dm.last_message_id, Some(900000000000000005));
        let set = s.settings();
        assert_eq!(set.guilds.len(), 2);
        let g = set.guild(Some(G1)).unwrap();
        assert_eq!(g.channel_overrides.len(), 1);
        let o = g.channel(300000000000000002).unwrap();
        assert!(o.mute.muted);
        assert_eq!(o.level, None);
        assert!(set.guild(None).is_some());
    }

    #[test]
    fn settings_accept_plain_array() {
        let json = r#"{"user":{"id":"1","username":"a"},"session_id":"s","resume_gateway_url":"u","guilds":[],"private_channels":[],
            "user_guild_settings":[{"guild_id":"5","muted":true,"channel_overrides":[]}]}"#;
        let mut s = Store::new();
        s.apply_ready(&raw(json)).unwrap();
        assert!(s.settings().guild(Some(5)).unwrap().mute.muted);
    }

    #[test]
    fn unknown_channel_type_is_skipped() {
        let s = ready();
        let g2 = &s.guilds()[1];
        assert_eq!(g2.channels.len(), 1);
        assert_eq!(g2.channels[0].kind, ChannelKind::Voice);
        assert!(g2.channels.iter().all(|c| c.id != 300000000000000005));
    }

    #[test]
    fn channels_sorted_by_position() {
        let s = ready();
        let ids: Vec<u64> = s.guilds()[0].channels.iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            vec![300000000000000002, 300000000000000003, 300000000000000001]
        );
    }

    fn with_threads(threads: Value) -> Store {
        let mut store = Store::new();
        let data = json!({
            "user":{"id":1,"username":"ana"},"session_id":"s","resume_gateway_url":"wss://x.invalid",
            "guilds":[{
                "id":2,"owner_id":9,"roles":[{"id":2,"permissions":0}],
                "members":[{"user_id":1,"roles":[]}],
                "channels":[{"id":10,"type":0,"permission_overwrites":[]},
                            {"id":11,"type":15,"permission_overwrites":[]}],
                "threads":threads
            }]
        });
        store.apply_ready(&to_raw_value(&data).unwrap()).unwrap();
        store
    }

    fn thread_event(store: &mut Store, kind: &str, data: Value) {
        assert_eq!(
            store
                .apply_dispatch(kind, &to_raw_value(&data).unwrap())
                .unwrap(),
            Some(Change::Channels(2))
        );
    }

    #[test]
    fn thread_create_listed_under_parent() {
        let mut store = with_threads(json!([
            {"id":"20","type":10,"parent_id":"10","name":"ready"},
            {"id":21,"type":11,"parent_id":11,"thread_metadata":{"archived":true}}
        ]));
        assert_eq!(store.guilds()[0].channels.len(), 2);
        assert_eq!(store.threads_of(10).len(), 1);
        assert_eq!(store.threads_of(10)[0].name, "ready");
        assert!(store.threads_of(11).is_empty());
        thread_event(
            &mut store,
            "THREAD_CREATE",
            json!({
                "id":22,"type":12,"guild_id":2,"parent_id":11,"name":"new",
                "thread_metadata":{"locked":true,"archived":false}
            }),
        );
        thread_event(
            &mut store,
            "THREAD_UPDATE",
            json!({
                "id":22,"type":12,"guild_id":2,"name":"renamed"
            }),
        );
        assert_eq!(store.guilds()[0].channels.len(), 2);
        let [thread] = store.threads_of(11) else {
            panic!("expected one forum post")
        };
        assert_eq!((thread.id, thread.parent_id), (22, 11));
        assert_eq!(thread.name, "renamed");
        assert!(thread.locked);
        assert!(!thread.archived);
        assert!(!store.channel_visible(20));
        assert!(!store.channel_visible(21));
        assert!(!store.channel_visible(22));
        thread_event(
            &mut store,
            "CHANNEL_DELETE",
            json!({"id":11,"guild_id":2,"type":15}),
        );
        assert!(store.threads_of(11).is_empty());
        assert!(store.channel_visible(22));
        assert!(!store.channel_visible(20));
    }

    #[test]
    fn guild_create_lists_active_forum_posts_and_inherits_denials() {
        let mut s = store_from(base_ready(json!({})));
        let guild = json!({
            "id":2,"channels":[{"id":11,"type":15}],
            "threads":[{"id":20,"parent_id":11,"type":11,"name":"post"},
                       {"id":21,"parent_id":11,"type":11,"thread_metadata":{"archived":true}}]
        });
        assert_eq!(event(&mut s, "GUILD_CREATE", guild), Some(Change::Guilds));
        assert_eq!(s.threads_of(11).len(), 1);
        assert_eq!(s.threads_of(11)[0].name, "post");
        assert_eq!(
            s.visible_threads_of(11).map(|t| t.id).collect::<Vec<_>>(),
            [20]
        );
        assert_eq!(s.channel_ref(20).unwrap().kind, ChannelKind::Thread);
        assert!(s.channel_visible(20));
        s.open_channel(20);
        create(&mut s, 30, 20);
        assert_eq!(s.messages(20).len(), 1);
        s.deny(11);
        assert!(s.messages(20).is_empty());
        assert!(!s.channel_visible(20));
        thread_event(
            &mut s,
            "THREAD_CREATE",
            json!({"guild_id":2,"id":22,"parent_id":11,"type":11}),
        );
        assert!(!s.channel_visible(22));
        assert!(!s.channel_visible(21));
        assert!(s.visible_threads_of(11).next().is_none());
    }

    #[test]
    fn private_thread_membership_revokes_cached_access() {
        let mut s = store_from(base_ready(json!({})));
        for (id, kind) in [(20, 12), (21, 11)] {
            event(
                &mut s,
                "THREAD_CREATE",
                json!({"id":id,"guild_id":9,"parent_id":5,"type":kind}),
            );
            s.open_channel(id);
            create(&mut s, id + 100, id);
            event(
                &mut s,
                "THREAD_MEMBERS_UPDATE",
                json!({"id":id,"guild_id":9,"removed_member_ids":["2"]}),
            );
            assert!(s.channel_visible(id));
            event(
                &mut s,
                "THREAD_MEMBERS_UPDATE",
                json!({"id":id,"guild_id":9,"removed_member_ids":["1"]}),
            );
        }
        assert!(!s.channel_visible(20));
        assert!(s.messages(20).is_empty());
        assert!(s.channel_visible(21));
        assert_eq!(s.messages(21).len(), 1);
        assert_eq!(
            s.visible_threads_of(5).map(|t| t.id).collect::<Vec<_>>(),
            [21]
        );
        event(
            &mut s,
            "THREAD_MEMBERS_UPDATE",
            json!({"id":20,"guild_id":9,"added_members":[{"user_id":"1"}]}),
        );
        assert!(s.channel_visible(20));
    }

    #[test]
    fn private_thread_create_restores_membership_but_update_does_not() {
        let mut s = store_from(base_ready(json!({})));
        let thread = json!({"id":20,"guild_id":9,"parent_id":5,"type":12});
        event(&mut s, "THREAD_CREATE", thread.clone());
        event(
            &mut s,
            "THREAD_MEMBERS_UPDATE",
            json!({"id":20,"guild_id":9,"removed_member_ids":[1]}),
        );
        assert!(!s.channel_visible(20));
        event(&mut s, "THREAD_UPDATE", thread.clone());
        assert!(!s.channel_visible(20));
        event(&mut s, "THREAD_CREATE", thread);
        assert!(s.channel_visible(20));
    }

    #[test]
    fn private_thread_removal_at_end_of_large_member_update() {
        let mut s = store_from(base_ready(json!({})));
        event(
            &mut s,
            "THREAD_CREATE",
            json!({"id":20,"guild_id":9,"parent_id":5,"type":12}),
        );
        let mut removed = vec![7; 1000];
        removed.push(1);
        event(
            &mut s,
            "THREAD_MEMBERS_UPDATE",
            json!({
                "id":20,"guild_id":9,"removed_member_ids":removed
            }),
        );
        assert!(!s.channel_visible(20));
    }

    #[test]
    fn thread_sync_ids_capped() {
        let mut store = with_threads(json!([
            {"id":20,"parent_id":10},{"id":21,"parent_id":11}
        ]));
        let mut ids = vec![10; 500];
        ids.push(11);
        thread_event(
            &mut store,
            "THREAD_LIST_SYNC",
            json!({
                "guild_id":2,"channel_ids":ids,"threads":[{"id":22,"parent_id":11}]
            }),
        );
        assert!(store.threads_of(10).is_empty());
        assert_eq!(store.threads_of(11).len(), 1);
        assert_eq!(store.threads_of(11)[0].id, 21);
    }

    #[test]
    fn thread_cap_200() {
        let threads: Vec<_> = (100..=300)
            .rev()
            .map(|id| json!({"id":id,"type":11,"parent_id":10}))
            .collect();
        let mut store = with_threads(json!(threads));
        // Unknown ids are visible, retained threads follow their hidden parent.
        assert_eq!(store.threads_of(10).len(), 200);
        assert!(store.channel_visible(100));
        assert!(!store.channel_visible(101));
        create(&mut store, 500, 101);
        thread_event(
            &mut store,
            "THREAD_CREATE",
            json!({
                "id":301,"type":11,"guild_id":2,"parent_id":11
            }),
        );
        assert_eq!(store.threads_of(10).len(), 199);
        assert_eq!(store.threads_of(11).len(), 1);
        assert!(
            store
                .threads_of(10)
                .iter()
                .any(|t| t.id == 101 && t.last_message_id == Some(500))
        );
        assert!(!store.channel_visible(101));
        assert!(store.channel_visible(102));
        assert!(!store.channel_visible(301));
        thread_event(
            &mut store,
            "THREAD_CREATE",
            json!({
                "id":999,"guild_id":2,"parent_id":11,"archived":true
            }),
        );
        assert_eq!(store.guilds()[0].threads.len(), 200);
        assert_eq!(store.threads_of(10).len(), 199);
    }

    #[test]
    fn archived_thread_flagged() {
        let mut store = with_threads(json!([
            {"id":20,"type":11,"parent_id":10},{"id":21,"type":11,"parent_id":10}
        ]));
        assert!(!store.channel_visible(20));
        thread_event(
            &mut store,
            "THREAD_UPDATE",
            json!({
                "guild_id":2,"id":20,"type":11,"parent_id":10,"thread_metadata":{"archived":true}
            }),
        );
        assert_eq!(store.threads_of(10).len(), 1);
        assert_eq!(store.threads_of(10)[0].id, 21);
        assert!(!store.channel_visible(20));
        assert!(store.thread(20).unwrap().archived);
        assert!(!store.channel_visible(21));
        store.open_channel(21);
        create(&mut store, 22, 21);
        thread_event(&mut store, "THREAD_DELETE", json!({"guild_id":2,"id":21}));
        assert!(store.threads_of(10).is_empty());
        assert!(store.channel_visible(21));
        assert!(store.messages(21).is_empty());
    }

    #[test]
    fn membership_owner_and_count_follow_events() {
        let mut store = with_threads(json!([
            {"id":20,"type":11,"parent_id":10,"owner_id":7,"message_count":4},
            {"id":21,"type":11,"parent_id":10,"member":{"flags":1}}
        ]));
        let me = store.me().id;
        let t = store.thread(20).unwrap();
        assert_eq!((t.owner_id, t.messages, t.joined), (Some(7), 4, false));
        assert!(store.thread(21).unwrap().joined);
        thread_event(
            &mut store,
            "THREAD_MEMBERS_UPDATE",
            json!({"guild_id":2,"id":20,"added_members":[{"id":20,"user_id":me}]}),
        );
        assert!(store.thread(20).unwrap().joined);
        thread_event(
            &mut store,
            "THREAD_MEMBERS_UPDATE",
            json!({"guild_id":2,"id":21,"removed_member_ids":[me]}),
        );
        assert!(!store.thread(21).unwrap().joined);
        // Una actualización sin estos campos los conserva.
        thread_event(
            &mut store,
            "THREAD_UPDATE",
            json!({"guild_id":2,"id":20,"type":11,"parent_id":10,"name":"n"}),
        );
        let t = store.thread(20).unwrap();
        assert_eq!((t.owner_id, t.messages, t.joined), (Some(7), 4, true));
        // La sincronización dice en cuáles estamos en una lista aparte.
        thread_event(
            &mut store,
            "THREAD_LIST_SYNC",
            json!({"guild_id":2,"threads":[
                {"id":30,"type":11,"parent_id":10},{"id":31,"type":11,"parent_id":10}],
                "members":[{"id":31,"user_id":me}]}),
        );
        assert!(!store.thread(30).unwrap().joined);
        assert!(store.thread(31).unwrap().joined);
    }

    #[test]
    fn visited_threads_leave_with_the_reader() {
        let mut store = with_threads(json!([{"id":20,"type":11,"parent_id":10}]));
        let archived = |id: u64| Thread {
            id,
            parent_id: 10,
            name: "viejo".into(),
            archived: true,
            locked: false,
            last_message_id: Some(id + 1),
            owner_id: None,
            joined: false,
            private: false,
            visiting: true,
            messages: 3,
        };
        store.visit_thread(archived(40));
        store.visit_thread(archived(41));
        assert_eq!(store.channel_ref(40).unwrap().name, "viejo");
        // Se ve si se ve su canal, y no aparece en la lista de activos.
        assert_eq!(store.channel_visible(40), store.channel_visible(10));
        assert_eq!(store.threads_of(10).len(), 1);
        // Una sincronización del canal no se lo quita a quien lo lee.
        thread_event(
            &mut store,
            "THREAD_LIST_SYNC",
            json!({"guild_id":2,"threads":[{"id":20,"type":11,"parent_id":10}]}),
        );
        store.leave_threads(&[40]);
        assert!(store.thread(40).is_some() && store.thread(41).is_none());
        // Ni una sesión nueva (volver de la suspensión).
        let fresh = with_threads(json!([{"id":20,"type":11,"parent_id":10}]));
        store.replace_ready(fresh);
        assert!(store.thread(40).is_some() && store.thread(20).is_some());
        // Reabierto y con nosotros dentro: ya no es una visita.
        store.visit_thread(Thread {
            archived: false,
            joined: true,
            ..archived(42)
        });
        store.leave_threads(&[]);
        assert!(store.thread(40).is_none());
        assert!(store.thread(42).is_some() && store.thread(20).is_some());
        // Con el cupo lleno sigue habiendo sitio para el que se lee.
        let many: Vec<_> = (100..300)
            .map(|id| json!({"id":id,"type":11,"parent_id":10,"last_message_id":id + 1000}))
            .collect();
        let mut store = with_threads(json!(many));
        store.visit_thread(archived(40));
        thread_event(
            &mut store,
            "THREAD_CREATE",
            json!({"guild_id":2,"id":999,"type":11,"parent_id":10,"last_message_id":5000}),
        );
        assert!(store.thread(40).is_some());
        assert!(store.guilds()[0].threads.len() <= 201);
    }

    #[test]
    fn around_page_opens_a_gap_that_can_close() {
        let mut s = ready();
        s.open_channel(GENERAL);
        const LAST: u64 = 900_000_000_000_000_900;
        create(&mut s, LAST, GENERAL);
        s.insert_around(GENERAL, page(100, 120));
        assert_eq!(s.messages(GENERAL).len(), 21);
        assert!(s.has_newer(GENERAL));
        assert_eq!(s.gap(GENERAL), Some(LAST));
        // Otro límite o cursor: no se toca.
        s.close_gap(GENERAL, 120, 800);
        s.close_gap(GENERAL, 119, LAST);
        assert!(s.has_newer(GENERAL));
        s.close_gap(GENERAL, 120, LAST);
        assert!(!s.has_newer(GENERAL));
        // La página que llega al presente no deja hueco.
        create(&mut s, LAST + 1, GENERAL);
        s.insert_around(GENERAL, page(LAST - 20, LAST + 1));
        assert!(!s.has_newer(GENERAL));
        // Canal que ya no está en la caché: se ignora.
        s.insert_around(77, page(1, 2));
        assert!(s.messages(77).is_empty());
    }

    #[test]
    fn message_knows_the_thread_it_started() {
        let msg = |v: Value| parse_messages(json!([v]).to_string().as_bytes(), 1).unwrap();
        let author = json!({"id":2,"username":"x"});
        let m = msg(
            json!({"id":9,"channel_id":5,"author":author,"content":"hola",
            "thread":{"id":"9","name":"Debate","message_count":12}}),
        );
        let t = m[0].extra.as_ref().unwrap().thread.as_ref().unwrap();
        assert_eq!((t.id, t.name.as_str(), t.messages), (9, "Debate", 12));
        let m = msg(
            json!({"id":10,"type":18,"channel_id":5,"author":author,"content":"Suelto",
            "message_reference":{"channel_id":"33"}}),
        );
        let t = m[0].extra.as_ref().unwrap().thread.as_ref().unwrap();
        assert_eq!((t.id, t.name.as_str()), (33, "Suelto"));
        // Una respuesta normal también lleva `channel_id`, y no es un hilo.
        let m = msg(
            json!({"id":11,"type":19,"channel_id":5,"author":author,"content":"r",
            "message_reference":{"channel_id":"33","message_id":"1"}, "thread": 5}),
        );
        assert!(m[0].extra.is_none());
    }

    #[test]
    fn partial_thread_update_keeps_name_and_can_archive_by_id() {
        let mut store = with_threads(json!([{"id":20,"type":11,"parent_id":10,"name":"topic"}]));
        thread_event(
            &mut store,
            "THREAD_UPDATE",
            json!({"guild_id":2,"id":20,"locked":true}),
        );
        let thread = &store.threads_of(10)[0];
        assert_eq!(thread.name, "topic");
        assert!(thread.locked);
        thread_event(
            &mut store,
            "THREAD_UPDATE",
            json!({"guild_id":2,"id":20,"archived":true}),
        );
        assert!(store.threads_of(10).is_empty());
        assert!(!store.channel_visible(20));
        thread_event(
            &mut store,
            "THREAD_UPDATE",
            json!({"guild_id":2,"id":20,"name":"edited"}),
        );
        assert!(store.threads_of(10).is_empty());
        thread_event(
            &mut store,
            "THREAD_UPDATE",
            json!({"guild_id":2,"id":20,"archived":false}),
        );
        assert_eq!(store.threads_of(10)[0].name, "edited");
        assert!(store.threads_of(10)[0].locked);
    }

    #[test]
    fn thread_list_sync_replaces() {
        let mut store = with_threads(json!([
            {"id":20,"type":11,"parent_id":10},{"id":21,"type":11,"parent_id":11}
        ]));
        for id in [20, 21] {
            store.open_channel(id);
            create(&mut store, 100 + id, id);
        }
        thread_event(
            &mut store,
            "THREAD_LIST_SYNC",
            json!({
                "guild_id":"2","channel_ids":["10"],"threads":[
                    {"id":22,"type":11,"parent_id":10},
                    {"id":24,"type":11,"parent_id":11},
                    {"id":23,"type":11,"parent_id":10,"thread_metadata":{"archived":true}}
                ]
            }),
        );
        assert_eq!(store.threads_of(10).len(), 1);
        assert_eq!(store.threads_of(10)[0].id, 22);
        assert_eq!(store.threads_of(11).len(), 1);
        assert_eq!(store.threads_of(11)[0].id, 21);
        assert!(store.messages(20).is_empty());
        // 21 is kept as a thread, but hidden: hidden channels keep no messages.
        assert!(store.messages(21).is_empty());
        assert!(store.channel_visible(20));
        assert!(!store.channel_visible(21));
        assert!(!store.channel_visible(22));
        assert!(!store.channel_visible(23));
        thread_event(
            &mut store,
            "THREAD_LIST_SYNC",
            json!({
                "guild_id":2,"threads":[]
            }),
        );
        assert!(store.channel_visible(21));
        assert!(store.channel_visible(22));
        assert!(store.threads_of(10).is_empty());
        assert!(store.threads_of(11).is_empty());
    }

    #[test]
    fn cache_caps_50_per_channel() {
        let mut s = ready();
        assert_eq!(s.open_channel(GENERAL), OpenResult::NeedsHistory);
        for i in 1..=60 {
            assert_eq!(create(&mut s, i, GENERAL), Some(Change::Messages(GENERAL)));
        }
        let m = s.messages(GENERAL);
        assert_eq!(m.len(), 50);
        assert_eq!(m[0].id, 11);
        assert_eq!(m[49].id, 60);
        assert_eq!(s.open_channel(GENERAL), OpenResult::Cached);
    }

    #[test]
    fn max_three_channels_with_history() {
        let mut s = ready();
        for ch in 1..=3u64 {
            assert_eq!(s.open_channel(ch), OpenResult::NeedsHistory);
            create(&mut s, ch * 10, ch);
        }
        // touch 1 so 2 becomes the least recently used
        assert_eq!(s.open_channel(1), OpenResult::Cached);
        assert_eq!(s.open_channel(4), OpenResult::NeedsHistory);
        assert!(s.messages(2).is_empty());
        assert_eq!(s.messages(1).len(), 1);
        assert_eq!(s.messages(3).len(), 1);
        assert_eq!(s.open_channel(2), OpenResult::NeedsHistory);
    }

    #[test]
    fn message_create_in_unopened_channel_only_updates_last_id() {
        let mut s = ready();
        let ch = s.apply_dispatch("MESSAGE_CREATE", &raw(MSG)).unwrap();
        assert_eq!(ch, Some(Change::Channels(G1)));
        assert!(s.messages(GENERAL).is_empty());
        assert_eq!(
            channel(&s, GENERAL).last_message_id,
            Some(900000000000000011)
        );
    }

    #[test]
    fn message_fields_parsed() {
        let mut s = ready();
        s.open_channel(GENERAL);
        s.apply_dispatch("MESSAGE_CREATE", &raw(MSG)).unwrap();
        let m = &s.messages(GENERAL)[0];
        assert_eq!(m.author.display_name(), "Rocky Pal");
        assert_eq!(m.content, "hello <@100000000000000001>");
        assert!(m.mentions_me());
        assert!(!m.edited);
        assert_eq!(m.referenced_id, Some(900000000000000010));
        assert_eq!(m.reactions.len(), 1);
        assert_eq!(m.reactions[0].emoji, "🔥");
        assert_eq!(m.reactions[0].count, 2);
        assert!(m.reactions[0].me);
    }

    #[test]
    fn replay_after_edit_keeps_the_edit_and_skips_notification() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        s.take_incoming().unwrap();
        let update = json!({"id": 1, "channel_id": GENERAL, "content": "editado"});
        s.apply_dispatch("MESSAGE_UPDATE", &to_raw_value(&update).unwrap())
            .unwrap();
        create(&mut s, 1, GENERAL);
        assert_eq!(s.messages(GENERAL)[0].content, "editado");
        assert!(s.take_incoming().is_none());
    }

    #[test]
    fn late_message_outside_window_keeps_shared_snapshot() {
        let mut s = ready();
        s.open_channel(GENERAL);
        for id in 2..2 + CACHE_PER_CHANNEL as u64 {
            create(&mut s, id, GENERAL);
        }
        let before = s.messages_snapshot(GENERAL);
        create(&mut s, 1, GENERAL);
        assert!(Arc::ptr_eq(&before, &s.messages_snapshot(GENERAL)));
    }

    #[test]
    fn missing_delete_keeps_shared_snapshot() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        let before = s.messages_snapshot(GENERAL);
        assert!(s.remove_message(GENERAL, 2).is_none());
        assert!(Arc::ptr_eq(&before, &s.messages_snapshot(GENERAL)));
        assert_eq!(create(&mut s, 2, GENERAL), None);
    }

    #[test]
    fn delete_and_update_apply() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        create(&mut s, 2, GENERAL);
        let upd = r#"{"id":"1","channel_id":"300000000000000001","content":"changed","edited_timestamp":"2026-12-17T11:00:00+00:00"}"#;
        assert_eq!(
            s.apply_dispatch("MESSAGE_UPDATE", &raw(upd)).unwrap(),
            Some(Change::Messages(GENERAL))
        );
        let del = r#"{"id":"2","channel_id":"300000000000000001","guild_id":"200000000000000001"}"#;
        assert_eq!(
            s.apply_dispatch("MESSAGE_DELETE", &raw(del)).unwrap(),
            Some(Change::Messages(GENERAL))
        );
        let m = s.messages(GENERAL);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].content, "changed");
        assert!(m[0].edited);
        assert_eq!(m[0].author.username, "rocky_pal");
    }

    #[test]
    fn update_with_only_embeds_keeps_content() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        let embed = serde_json::json!({"title": "Vista previa", "url": "https://example.com"});
        let update = serde_json::json!({"id": 1, "channel_id": GENERAL, "embeds": [embed]});
        assert_eq!(
            s.apply_dispatch("MESSAGE_UPDATE", &raw(&update.to_string()))
                .unwrap(),
            Some(Change::Messages(GENERAL))
        );
        let m = &s.messages(GENERAL)[0];
        assert_eq!(m.content, "hi");
        assert!(!m.edited);
        assert_eq!(m.embeds.len(), 1);
        assert_eq!(m.embeds[0].title.as_deref(), Some("Vista previa"));
        // An update without the field leaves the embeds alone.
        let update = serde_json::json!({"id": 1, "channel_id": GENERAL, "content": "nuevo"});
        s.apply_dispatch("MESSAGE_UPDATE", &raw(&update.to_string()))
            .unwrap();
        let m = &s.messages(GENERAL)[0];
        assert_eq!((m.content.as_str(), m.embeds.len()), ("nuevo", 1));
        // An empty list removes them.
        let update = serde_json::json!({"id": 1, "channel_id": GENERAL, "embeds": []});
        s.apply_dispatch("MESSAGE_UPDATE", &raw(&update.to_string()))
            .unwrap();
        assert!(s.messages(GENERAL)[0].embeds.is_empty());
    }

    #[test]
    fn update_with_null_embeds_clears_them() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        let full = serde_json::json!({
            "id": 1, "channel_id": GENERAL,
            "embeds": [{"title": "a"}], "attachments": [{"id": 5, "filename": "a.png"}],
        });
        s.apply_dispatch("MESSAGE_UPDATE", &raw(&full.to_string()))
            .unwrap();
        let m = &s.messages(GENERAL)[0];
        assert_eq!((m.embeds.len(), m.attachments.len()), (1, 1));
        let null = serde_json::json!({
            "id": 1, "channel_id": GENERAL, "embeds": null, "attachments": null,
        });
        s.apply_dispatch("MESSAGE_UPDATE", &raw(&null.to_string()))
            .unwrap();
        let m = &s.messages(GENERAL)[0];
        assert!(m.embeds.is_empty() && m.attachments.is_empty());
        assert_eq!(m.content, "hi");
    }

    #[test]
    fn update_content_capped_at_4000_chars() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        let update = serde_json::json!({
            "id": 1, "channel_id": GENERAL, "content": "é".repeat(10_000),
        });
        s.apply_dispatch("MESSAGE_UPDATE", &raw(&update.to_string()))
            .unwrap();
        assert_eq!(s.messages(GENERAL)[0].content.chars().count(), 4000);
    }

    #[test]
    fn update_mentions_capped_at_100() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        for (position, expected) in [(100, true), (101, false)] {
            let mut mentions = vec![serde_json::json!({"id": 5}); position - 1];
            mentions.push(serde_json::json!({"id": ME}));
            mentions.push(serde_json::json!({"invalid": true}));
            let update = serde_json::json!({"id": 1, "channel_id": GENERAL, "mentions": mentions});
            s.apply_dispatch("MESSAGE_UPDATE", &raw(&update.to_string()))
                .unwrap();
            assert_eq!(s.messages(GENERAL)[0].mentions_me(), expected);
        }
    }

    #[test]
    fn history_does_not_trigger_arrivals() {
        let mut s = ready();
        s.open_channel(GENERAL);
        s.insert_history(GENERAL, page(1000, 1049));
        s.prepend_history(GENERAL, page(950, 999));
        assert_eq!(s.take_arrivals(GENERAL).messages, [0; 8]);
        create(&mut s, 1050, GENERAL);
        assert_eq!(s.take_arrivals(GENERAL).messages[0], 1050);
    }

    #[test]
    fn arrivals_are_bounded_and_consumed_once() {
        let mut s = ready();
        s.open_channel(GENERAL);
        for id in 1..=10 {
            create(&mut s, id, GENERAL);
        }
        assert_eq!(s.take_arrivals(GENERAL).messages, [10, 9, 8, 7, 6, 5, 4, 3]);
        create(&mut s, 10, GENERAL);
        s.set_own_reaction(GENERAL, 10, "👍", true);
        let batch = s.take_arrivals(GENERAL);
        assert_eq!(batch.messages, [0; 8]);
        assert_eq!(batch.reaction, Some((10, "👍".into())));
        s.set_own_reaction(GENERAL, 10, "👍", false);
        assert!(s.take_arrivals(GENERAL).reaction.is_none());
    }

    #[test]
    fn reactions_add_and_remove() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        let add = |user: u64| {
            format!(
                r#"{{"user_id":"{user}","channel_id":"300000000000000001","message_id":"1","emoji":{{"id":"77","name":"blob"}}}}"#
            )
        };
        s.apply_dispatch("MESSAGE_REACTION_ADD", &raw(&add(ME)))
            .unwrap();
        s.apply_dispatch("MESSAGE_REACTION_ADD", &raw(&add(5)))
            .unwrap();
        let r = &s.messages(GENERAL)[0].reactions[0];
        assert_eq!((r.emoji.as_str(), r.count, r.me), ("blob:77", 2, true));
        s.apply_dispatch("MESSAGE_REACTION_REMOVE", &raw(&add(ME)))
            .unwrap();
        let r = &s.messages(GENERAL)[0].reactions[0];
        assert_eq!((r.count, r.me), (1, false));
        let res = s
            .apply_dispatch("MESSAGE_REACTION_REMOVE", &raw(&add(5)))
            .unwrap();
        assert_eq!(res, Some(Change::Messages(GENERAL)));
        assert!(s.messages(GENERAL)[0].reactions.is_empty());
    }

    fn store_with_reaction(count: u32) -> Store {
        let mut s = ready();
        s.open_channel(GENERAL);
        let message = serde_json::json!({
            "id": 1, "channel_id": GENERAL, "author": {"id": 5, "username": "ana"},
            "reactions": [{"emoji": {"name": "x"}, "count": count}],
        });
        s.apply_dispatch("MESSAGE_CREATE", &raw(&message.to_string()))
            .unwrap();
        s
    }

    fn reaction_event(name: &str) -> Box<RawValue> {
        serde_json::value::to_raw_value(&serde_json::json!({
            "user_id": ME, "channel_id": GENERAL, "message_id": 1, "emoji": {"name": name},
        }))
        .unwrap()
    }

    #[test]
    fn deleted_emoji_survives_snapshot_and_reaction_events() {
        let mut s = ready();
        s.open_channel(GENERAL);
        event(
            &mut s,
            "MESSAGE_CREATE",
            json!({
                "id":1,"channel_id":GENERAL,"author":{"id":5,"username":"ana"},
                "reactions":[{"emoji":{"id":"77","name":null},"count":2},
                             {"emoji":{"id":"88"},"count":1},
                             {"emoji":{"id":"99","name":"blob"},"count":2,"me":true}]
            }),
        );
        let reactions = &s.messages(GENERAL)[0].reactions;
        assert_eq!(reactions.len(), 3);
        assert_eq!(reactions[0].emoji, "_:77");
        assert_eq!(reactions[1].emoji, "_:88");
        let data = json!({
            "user_id":ME,"channel_id":GENERAL,"message_id":1,"emoji":{"id":77,"name":null}
        });
        event(&mut s, "MESSAGE_REACTION_ADD", data.clone());
        let r = &s.messages(GENERAL)[0].reactions[0];
        assert_eq!((r.count, r.me), (3, true));
        event(&mut s, "MESSAGE_REACTION_REMOVE", data);
        let r = &s.messages(GENERAL)[0].reactions[0];
        assert_eq!((r.count, r.me), (2, false));

        // The emoji can disappear after the message has already been cached.
        let deleted = json!({
            "user_id":ME,"channel_id":GENERAL,"message_id":1,"emoji":{"id":99,"name":null}
        });
        event(&mut s, "MESSAGE_REACTION_REMOVE", deleted.clone());
        let r = &s.messages(GENERAL)[0].reactions[2];
        assert_eq!((r.emoji.as_str(), r.count), ("_:99", 1));
        event(&mut s, "MESSAGE_REACTION_ADD", deleted);
        let reactions = &s.messages(GENERAL)[0].reactions;
        assert_eq!(reactions.len(), 3);
        assert_eq!(reactions[2].count, 2);
    }

    #[test]
    fn reaction_keys_cannot_impersonate_custom_emoji() {
        let mut s = ready();
        s.open_channel(GENERAL);
        event(
            &mut s,
            "MESSAGE_CREATE",
            json!({
                "id":1,"channel_id":GENERAL,"author":{"id":5,"username":"ana"},
                "reactions":[{"emoji":{"name":"blob","id":77},"count":2},
                             {"emoji":{"name":"blob","id":88},"count":1,"me":true},
                             {"emoji":{"name":"blob:77"}},{"emoji":{"name":".."}}]
            }),
        );
        assert_eq!(s.messages(GENERAL)[0].reactions.len(), 2);
        for name in ["blob:77", "", ".", ".."] {
            assert_eq!(
                s.apply_dispatch("MESSAGE_REACTION_ADD", &reaction_event(name))
                    .unwrap(),
                None
            );
        }
        assert_eq!(s.messages(GENERAL)[0].reactions[0].count, 2);
        let m = &s.messages(GENERAL)[0];
        let add = crate::rest::toggle_reaction(m, "blob:77").unwrap();
        let remove = crate::rest::toggle_reaction(m, "blob:88").unwrap();
        assert_eq!(add.method, crate::rest::Method::Put);
        assert!(add.path.ends_with("/reactions/blob:77/@me"));
        assert_eq!(remove.method, crate::rest::Method::Delete);
        assert!(remove.path.ends_with("/reactions/blob:88/@me"));
        assert!(crate::rest::toggle_reaction(m, "blob").is_none());
        assert!(crate::rest::toggle_reaction(m, "blob:99").is_none());
    }

    #[test]
    fn reaction_add_saturates_at_u32_max() {
        let mut s = store_with_reaction(u32::MAX);
        s.apply_dispatch("MESSAGE_REACTION_ADD", &reaction_event("x"))
            .unwrap();
        let r = &s.messages(GENERAL)[0].reactions[0];
        assert_eq!(r.count, u32::MAX);
        assert!(r.me);
    }

    #[test]
    fn reaction_add_respects_cap() {
        let mut s = ready();
        s.open_channel(GENERAL);
        create(&mut s, 1, GENERAL);
        for i in 0..20 {
            s.apply_dispatch("MESSAGE_REACTION_ADD", &reaction_event(&i.to_string()))
                .unwrap();
        }
        // A second user may still add an existing key at the cap.
        event(
            &mut s,
            "MESSAGE_REACTION_ADD",
            json!({
                "user_id":5,"channel_id":GENERAL,"message_id":1,"emoji":{"name":"0"}
            }),
        );
        let change = s
            .apply_dispatch("MESSAGE_REACTION_ADD", &reaction_event("extra"))
            .unwrap();
        let reactions = &s.messages(GENERAL)[0].reactions;
        assert_eq!(reactions.len(), 20);
        assert_eq!(reactions[0].count, 2);
        assert_eq!(reactions[19].emoji, "19");
        assert_eq!(change, None);
    }

    #[test]
    fn reaction_remove_drops_zero_count_without_underflow() {
        let mut s = store_with_reaction(0);
        s.apply_dispatch("MESSAGE_REACTION_REMOVE", &reaction_event("x"))
            .unwrap();
        assert!(s.messages(GENERAL)[0].reactions.is_empty());
    }

    #[test]
    fn channel_and_guild_events() {
        let mut s = ready();
        let c = r#"{"id":"300000000000000009","type":0,"guild_id":"200000000000000001","name":"new","position":-1}"#;
        assert_eq!(
            s.apply_dispatch("CHANNEL_CREATE", &raw(c)).unwrap(),
            Some(Change::Channels(G1))
        );
        assert_eq!(s.guilds()[0].channels[0].id, 300000000000000009);
        let u = r#"{"id":"300000000000000009","type":0,"guild_id":"200000000000000001","name":"renamed","position":9}"#;
        s.apply_dispatch("CHANNEL_UPDATE", &raw(u)).unwrap();
        let g = &s.guilds()[0];
        assert_eq!(g.channels.len(), 4);
        assert_eq!(g.channels[3].name, "renamed");
        s.apply_dispatch("CHANNEL_DELETE", &raw(u)).unwrap();
        assert_eq!(s.guilds()[0].channels.len(), 3);

        let dm = r#"{"id":"400000000000000002","type":3,"name":"Cave Club","recipients":[{"id":"9","username":"x"}]}"#;
        assert_eq!(
            s.apply_dispatch("CHANNEL_CREATE", &raw(dm)).unwrap(),
            Some(Change::Channels(0))
        );
        assert_eq!(s.dms().len(), 2);

        let ng = r#"{"id":"200000000000000003","name":"Gamma","icon":null,"channels":[{"id":"7","type":0,"name":"a","position":0}],"members":[]}"#;
        assert_eq!(
            s.apply_dispatch("GUILD_CREATE", &raw(ng)).unwrap(),
            Some(Change::Guilds)
        );
        assert_eq!(s.guilds().len(), 3);
        let gd = r#"{"id":"200000000000000003","unavailable":false}"#;
        s.apply_dispatch("GUILD_DELETE", &raw(gd)).unwrap();
        assert_eq!(s.guilds().len(), 2);
    }

    #[test]
    fn typing_settings_and_unknown_events() {
        let mut s = ready();
        let t = r#"{"channel_id":"5","user_id":"6","timestamp":1}"#;
        assert_eq!(
            s.apply_dispatch("TYPING_START", &raw(t)).unwrap(),
            Some(Change::Typing {
                channel: 5,
                user: 6
            })
        );
        let gs = r#"{"guild_id":"200000000000000001","muted":true,"channel_overrides":[]}"#;
        s.apply_dispatch("USER_GUILD_SETTINGS_UPDATE", &raw(gs))
            .unwrap();
        assert!(s.settings().guild(Some(G1)).unwrap().mute.muted);
        assert_eq!(s.settings().guilds.len(), 2);
        assert_eq!(
            s.apply_dispatch("PRESENCE_UPDATE", &raw("{}")).unwrap(),
            None
        );
    }

    #[test]
    fn history_is_stored_oldest_first_and_capped() {
        let mut s = ready();
        s.open_channel(GENERAL);
        let json = format!(
            "[{}]",
            (1..=70u64)
                .rev()
                .map(|i| msg(i, GENERAL, "h"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let msgs = parse_messages(json.as_bytes(), ME).unwrap();
        assert_eq!(msgs[0].id, 70);
        s.insert_history(GENERAL, msgs);
        let m = s.messages(GENERAL);
        assert_eq!(m.len(), 50);
        assert_eq!(m[0].id, 21);
        assert_eq!(m[49].id, 70);
    }

    /// REST page with ids `from..=to`, newest first.
    fn page(from: u64, to: u64) -> Vec<Message> {
        let json = format!(
            "[{}]",
            (from..=to)
                .rev()
                .map(|i| msg(i, GENERAL, "h"))
                .collect::<Vec<_>>()
                .join(",")
        );
        parse_messages(json.as_bytes(), ME).unwrap()
    }

    #[test]
    fn three_visible_histories_survive_switching_the_middle_chat() {
        let mut s = ready();
        s.set_viewed([Some(61), Some(62), Some(63)]);
        for id in [61, 62, 63] {
            s.open_channel(id);
            let rows = |first, last| {
                let mut rows = page(first, last);
                for row in &mut rows {
                    row.channel_id = id;
                }
                rows
            };
            s.insert_history(id, rows(1000, 1049));
            assert_eq!(s.prepend_history(id, rows(950, 999)), 50);
        }
        s.set_viewed([Some(61), Some(64), Some(63)]);
        s.open_channel(64);
        assert_eq!(s.messages(61).len(), 100);
        assert_eq!(s.messages(63).len(), 100);
        assert!(s.messages(62).is_empty());
    }

    /// Dos chats en paralelo: los dos crecen hacia atrás, ninguno se
    /// recorta al abrir otro, y al cerrar el segundo se suelta entero.
    #[test]
    fn two_viewed_channels_keep_their_history() {
        let mut s = ready();
        let (a, b) = (GENERAL, 5);
        s.set_viewed([Some(a), Some(b), None]);
        s.open_channel(a);
        s.insert_history(a, page(1000, 1049));
        s.open_channel(b);
        assert_eq!(s.prepend_history(a, page(950, 999)), 50);
        assert_eq!(s.insert_before(a, 950, page(930, 949)), 20);
        // Cambiar de canal en el otro lado: `a` sigue entera.
        for other in [61, 62, 63, 64] {
            s.set_viewed([Some(a), Some(other), None]);
            s.open_channel(other);
        }
        assert_eq!(s.messages(a).len(), 120);
        assert!(s.cache.len() <= CACHED_CHANNELS);
        s.close_channel(a);
        assert!(s.messages(a).is_empty());
        assert!(s.cache.iter().all(|c| c.id != a));
        assert_eq!(s.viewed, [None; 3]);
    }

    #[test]
    fn prepend_history_grows_active_to_200() {
        let mut s = ready();
        s.open_channel(GENERAL);
        s.insert_history(GENERAL, page(1000, 1049));
        // Overlap with the cached page: 1000..=1004 are duplicates.
        assert_eq!(s.prepend_history(GENERAL, page(955, 1004)), 45);
        assert_eq!(s.messages(GENERAL).len(), 95);
        assert_eq!(s.prepend_history(GENERAL, page(905, 954)), 50);
        assert_eq!(s.prepend_history(GENERAL, page(855, 904)), 50);
        // Only 5 fit under the 200 cap; the newest of the batch are kept.
        assert_eq!(s.prepend_history(GENERAL, page(805, 854)), 5);
        let m = s.messages(GENERAL);
        assert_eq!(m.len(), ACTIVE_CACHE);
        assert_eq!(m[0].id, 850);
        assert_eq!(m[199].id, 1049);
        assert!(m.windows(2).all(|w| w[0].id < w[1].id));
        assert_eq!(s.prepend_history(GENERAL, page(700, 749)), 0);
        assert_eq!(s.prepend_history(42, page(1, 5)), 0);
    }

    #[test]
    fn switching_channel_trims_previous_to_50() {
        let mut s = ready();
        s.open_channel(GENERAL);
        s.insert_history(GENERAL, page(1000, 1049));
        s.prepend_history(GENERAL, page(900, 999));
        assert_eq!(s.messages(GENERAL).len(), 150);
        s.open_channel(300000000000000002);
        let m = s.messages(GENERAL);
        assert_eq!(m.len(), CACHE_PER_CHANNEL);
        assert_eq!(m[0].id, 1000);
        assert_eq!(m[49].id, 1049);
        // Reopening is a cache hit and keeps the newest 50.
        assert_eq!(s.open_channel(GENERAL), OpenResult::Cached);
        assert_eq!(s.messages(GENERAL).len(), CACHE_PER_CHANNEL);
    }

    fn store_from(ready: Value) -> Store {
        let mut s = Store::new();
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        s
    }

    fn event(s: &mut Store, kind: &str, data: Value) -> Option<Change> {
        s.apply_dispatch(kind, &to_raw_value(&data).unwrap())
            .unwrap()
    }

    fn base_ready(extra: Value) -> Value {
        let mut ready = json!({
            "user": {"id": 1, "username": "me"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "channels": [
                {"id": 5, "type": 0, "last_message_id": "50"},
                {"id": 6, "type": 0, "last_message_id": "60"}
            ]}],
            "private_channels": [
                {"id": 7, "type": 1, "last_message_id": "70", "recipients": [{"id": 2, "username": "ana"}]},
                {"id": 8, "type": 1, "last_message_id": "80", "recipients": [{"id": 3, "username": "bea"}]}
            ]
        });
        for (k, v) in extra.as_object().unwrap() {
            ready[k] = v.clone();
        }
        ready
    }

    fn post(
        s: &mut Store,
        id: u64,
        channel: u64,
        author: u64,
        guild: Option<u64>,
    ) -> Option<Change> {
        event(
            s,
            "MESSAGE_CREATE",
            json!({"id": id, "channel_id": channel, "guild_id": guild,
                   "author": {"id": author, "username": "x"}, "content": "hi"}),
        )
    }

    #[test]
    fn self_dnd_from_ready() {
        let mut s = store_from(base_ready(json!({
            "sessions": [{"session_id": "other", "status": "online"},
                         {"session_id": "all", "status": "dnd"}],
            "user_settings": {"status": "idle"}
        })));
        assert_eq!(s.my_status(), "dnd");
        let call = event(
            &mut s,
            "CALL_CREATE",
            json!({"channel_id": 7, "ringing": ["1"]}),
        );
        // The UI still needs the incoming call to offer Accept / Decline silently.
        assert!(matches!(call, Some(Change::Call { rings: true, .. })));
        assert_eq!(s.voice().call(7).unwrap().ringing, [1]);

        let fallback = base_ready(json!({
            "sessions": [{"status": "unknown"}], "user_settings": {"status": "dnd"}
        }));
        assert_eq!(store_from(fallback).my_status(), "dnd");
        let devices = base_ready(json!({
            "sessions": [{"session_id": "other", "status": "online"},
                         {"session_id": "s", "status": "dnd"}]
        }));
        assert_eq!(store_from(devices).my_status(), "dnd");
        s.apply_ready(&to_raw_value(&base_ready(json!({}))).unwrap())
            .unwrap();
        assert_eq!(s.my_status(), "online");
    }

    #[test]
    fn self_status_updates() {
        let mut s = store_from(base_ready(json!({"sessions": [{"status": "idle"}]})));
        assert_eq!(s.my_status(), "idle");
        event(
            &mut s,
            "SESSIONS_REPLACE",
            json!([
                {"session_id": "s", "status": "online"}, {"session_id": "all", "status": "dnd"}
            ]),
        );
        assert_eq!(s.my_status(), "dnd");
        event(
            &mut s,
            "PRESENCE_UPDATE",
            json!({"user": {"id": 2}, "status": "online"}),
        );
        event(
            &mut s,
            "SESSIONS_REPLACE",
            json!([null, {"status": "unknown"}]),
        );
        assert_eq!(s.my_status(), "dnd");
        event(
            &mut s,
            "PRESENCE_UPDATE",
            json!({"user": {"id": "1"}, "status": "invisible"}),
        );
        assert_eq!(s.my_status(), "invisible");
        event(&mut s, "SESSIONS_REPLACE", json!([{"status": "online"}]));
        assert_eq!(s.my_status(), "online");
    }

    #[test]
    fn folders_from_ready_and_updates() {
        use crate::folders::tests::blob;
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(blob());
        let mut s = store_from(base_ready(json!({"user_settings_proto": b64})));
        assert_eq!(s.folders().len(), 2);
        assert_eq!(s.folders()[0].id, Some(42));
        // Otro dispositivo borra las carpetas: solo entonces se rehace.
        let update = |proto: &[u8]| {
            let b64 = base64::engine::general_purpose::STANDARD.encode(proto);
            json!({"settings": {"type": 1, "proto": b64}, "partial": true})
        };
        let same = event(&mut s, "USER_SETTINGS_PROTO_UPDATE", update(&blob()));
        assert_eq!(same, None);
        let gone = event(&mut s, "USER_SETTINGS_PROTO_UPDATE", update(&[0x72, 0]));
        assert_eq!(gone, Some(Change::Guilds));
        assert!(s.folders().is_empty());
        // Sin proto, las del JSON.
        let s = store_from(base_ready(json!({"user_settings": {"guild_folders": [
            {"id": 5, "guild_ids": ["20"]}]}})));
        assert_eq!(s.folders()[0].id, Some(5));
    }

    #[test]
    fn own_profile_and_custom_status() {
        use crate::presence::{CustomStatus, Status as P, with_status};
        use base64::Engine;
        let custom = CustomStatus {
            text: "Compilando".into(),
            emoji: "🦀".into(),
            ..Default::default()
        };
        let blob = with_status(&[], P::Idle, Some(&custom)).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&blob);
        // READY without sessions: the proto gives status and custom status.
        let mut s = store_from(base_ready(json!({"user_settings_proto": b64})));
        assert_eq!(s.my_status(), "idle");
        assert_eq!(s.my_custom_status(), Some(&custom));
        // Another device changes it.
        let cleared = with_status(&blob, P::Dnd, None).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&cleared);
        let change = event(
            &mut s,
            "USER_SETTINGS_PROTO_UPDATE",
            json!({"settings": {"type": 1, "proto": b64}, "partial": false}),
        );
        assert_eq!(change, Some(Change::Me));
        assert_eq!(s.my_status(), "dnd");
        assert_eq!(s.my_custom_status(), None);
        // Other settings types and other users are ignored.
        let other = event(
            &mut s,
            "USER_SETTINGS_PROTO_UPDATE",
            json!({"settings": {"type": 2, "proto": ""}, "partial": true}),
        );
        assert_eq!(other, None);
        let me = s.me().id;
        let renamed = event(
            &mut s,
            "USER_UPDATE",
            json!({"id": me.to_string(), "username": "yo", "global_name": "Nuevo", "avatar": "abc"}),
        );
        assert_eq!(renamed, Some(Change::Me));
        assert_eq!(s.me().display_name(), "Nuevo");
        let stranger = event(
            &mut s,
            "USER_UPDATE",
            json!({"id": "999", "username": "otro"}),
        );
        assert_eq!(stranger, None);
        assert!(s.update_me(br#"{"id":"1","username":"yo","global_name":"Otro"}"#));
        assert_eq!(s.me().display_name(), "Otro");
        s.set_my_presence(P::Invisible, None);
        assert_eq!(s.my_status(), "invisible");
        assert_eq!(s.my_custom_status(), None);
    }

    #[test]
    fn read_state_from_ready_and_unread() {
        let s = store_from(base_ready(json!({"read_state": {"entries": [
            {"id": "5", "last_message_id": "50", "mention_count": 0},
            {"id": "6", "last_message_id": "40", "mention_count": 2},
            {"id": "7", "last_message_id": 0},
            {"id": "9", "read_state_type": 1, "last_message_id": "1"},
            {"bad": true}
        ], "partial": false, "version": 3}})));
        assert!(!s.unread(5));
        assert!(s.unread(6));
        assert_eq!(s.mention_count(6), 2);
        assert!(s.unread(7));
        // No read state: counts as read.
        assert!(!s.unread(8));
        assert_eq!(s.guild_unread(9, 0), (true, 2));
        assert_eq!(s.dms_unread(), (true, 0));
        // A plain array is accepted too.
        let s = store_from(base_ready(
            json!({"read_state": [{"id": 5, "last_message_id": 1}]}),
        ));
        assert!(s.unread(5));
    }

    #[test]
    fn read_state_capped_at_2000_counting_invalid() {
        let mut entries = vec![json!({"bad": true}); 100];
        entries.extend((1..=2100u64).map(|id| json!({"id": id, "last_message_id": 0})));
        let s = store_from(base_ready(json!({"read_state": entries})));
        assert_eq!(s.read.len(), MAX_READ_STATES - 100);
    }

    #[test]
    fn unread_follows_messages_ack_and_own_messages() {
        let mut s = store_from(base_ready(json!({"read_state": [
            {"id": 5, "last_message_id": "50"}
        ]})));
        assert!(!s.unread(5));
        assert_eq!(post(&mut s, 51, 5, 2, Some(9)), Some(Change::Channels(9)));
        assert!(s.unread(5));
        // A channel without a read state becomes unread from its new messages.
        post(&mut s, 61, 6, 2, Some(9));
        assert!(s.unread(6));
        // A mention and every DM message count.
        event(
            &mut s,
            "MESSAGE_CREATE",
            json!({"id": 52, "channel_id": 5, "guild_id": 9,
                   "author": {"id": 2, "username": "x"}, "mentions": [{"id": 1}]}),
        );
        assert_eq!(s.mention_count(5), 1);
        post(&mut s, 71, 7, 2, None);
        post(&mut s, 72, 7, 2, None);
        assert_eq!(s.mention_count(7), 2);
        // MESSAGE_ACK from another client.
        assert_eq!(
            event(
                &mut s,
                "MESSAGE_ACK",
                json!({"channel_id": 5, "message_id": 52})
            ),
            Some(Change::Channels(9))
        );
        assert!(!s.unread(5));
        assert_eq!(s.mention_count(5), 0);
        // Our own message marks the channel read.
        post(&mut s, 73, 7, 1, None);
        assert!(!s.unread(7));
        assert_eq!(s.mention_count(7), 0);
    }

    #[test]
    fn ack_only_when_unread_and_once_per_3_s() {
        let mut s = store_from(base_ready(json!({"read_state": [
            {"id": 5, "last_message_id": "50"},
            {"id": 6, "last_message_id": "10"}
        ]})));
        let t0 = Instant::now();
        assert_eq!(s.plan_ack(5, t0), Ack::No);
        assert_eq!(s.plan_ack(6, t0), Ack::Now(60));
        // Read only once Discord accepts the ack.
        assert!(s.unread(6));
        s.mark_read(6, 60);
        assert!(!s.unread(6));
        assert_eq!(s.plan_ack(6, t0), Ack::No);
        post(&mut s, 61, 6, 2, Some(9));
        assert_eq!(
            s.plan_ack(6, t0 + Duration::from_secs(1)),
            Ack::Later(Duration::from_secs(2))
        );
        assert!(s.unread(6));
        // Another channel has its own window.
        post(&mut s, 51, 5, 2, Some(9));
        assert_eq!(s.plan_ack(5, t0 + Duration::from_secs(1)), Ack::Now(51));
        assert_eq!(s.plan_ack(6, t0 + ACK_INTERVAL), Ack::Now(61));
        // A failed ack leaves the channel unread and frees the slot.
        s.ack_failed(6);
        assert!(s.unread(6));
        assert_eq!(s.plan_ack(6, t0 + ACK_INTERVAL), Ack::Now(61));
    }

    #[test]
    fn muted_channels_light_no_guild_dot() {
        let mut s = store_from(base_ready(json!({
            "read_state": [{"id": 5, "last_message_id": "50"}],
            "user_guild_settings": [{"guild_id": 9, "channel_overrides": [
                {"channel_id": 5, "muted": true}
            ]}]
        })));
        post(&mut s, 51, 5, 2, Some(9));
        assert!(s.unread(5));
        assert_eq!(s.guild_unread(9, 0), (false, 0));
        // A mention in a muted channel still counts.
        event(
            &mut s,
            "MESSAGE_CREATE",
            json!({"id": 52, "channel_id": 5, "guild_id": 9,
                   "author": {"id": 2, "username": "x"}, "mentions": [{"id": 1}]}),
        );
        assert_eq!(s.guild_unread(9, 0), (false, 1));
        // An expired mute does not hide the dot.
        let mut s = store_from(base_ready(json!({
            "read_state": [{"id": 5, "last_message_id": "50"}],
            "user_guild_settings": [{"guild_id": 9, "muted": true,
                "mute_config": {"end_time": "2020-01-01T00:00:00Z"}}]
        })));
        post(&mut s, 51, 5, 2, Some(9));
        assert_eq!(s.guild_unread(9, 1_800_000_000_000), (true, 0));
        assert_eq!(s.guild_unread(9, 0), (false, 0));
    }

    #[test]
    fn channel_update_without_overwrites_keeps_them() {
        let mut s = store_from(json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "owner_id": 4,
                "roles": [{"id": 9, "permissions": "1024"}],
                "members": [{"user_id": 1, "roles": []}],
                "channels": [{"id": 5, "type": 0, "permission_overwrites": [
                    {"id": 9, "type": 0, "allow": "0", "deny": "1024"}
                ]}, {"id": 6, "type": 0, "permission_overwrites": []}]}]
        }));
        assert!(!s.channel_visible(5));
        s.deny(6);
        for id in [5, 6] {
            event(
                &mut s,
                "CHANNEL_UPDATE",
                json!({"id": id, "type": 0, "guild_id": 9, "name": "renamed"}),
            );
        }
        assert!(!s.channel_visible(5));
        assert!(!s.channel_visible(6));
        // Explicit rules still replace the old ones.
        event(
            &mut s,
            "CHANNEL_UPDATE",
            json!({"id": 5, "type": 0, "guild_id": 9, "permission_overwrites": []}),
        );
        assert!(s.channel_visible(5));
    }

    #[test]
    fn second_ready_keeps_reopened_channel_live() {
        let mut s = store_from(base_ready(json!({})));
        s.open_channel(5);
        post(&mut s, 51, 5, 2, Some(9));
        assert_eq!(s.messages(5).len(), 1);
        let epoch = s.epoch();
        s.apply_ready(&to_raw_value(&base_ready(json!({}))).unwrap())
            .unwrap();
        assert!(s.epoch() > epoch);
        // READY empties the cache: the UI opens the channel again.
        assert!(s.messages(5).is_empty());
        assert_eq!(s.open_channel(5), OpenResult::NeedsHistory);
        assert_eq!(post(&mut s, 52, 5, 2, Some(9)), Some(Change::Messages(5)));
        assert_eq!(s.messages(5).len(), 1);
    }

    #[test]
    fn bulk_delete_removes_ids_and_caps_at_100() {
        let mut s = store_from(base_ready(json!({})));
        s.open_channel(5);
        for id in 1..=50 {
            post(&mut s, id, 5, 2, Some(9));
        }
        let ids: Vec<_> = (1..=150u64).map(|i| json!((i + 3).to_string())).collect();
        let mut ids = ids;
        ids.insert(0, json!("1"));
        assert_eq!(
            event(
                &mut s,
                "MESSAGE_DELETE_BULK",
                json!({"ids": ids, "channel_id": "5", "guild_id": "9"})
            ),
            Some(Change::Messages(5))
        );
        let left: Vec<u64> = s.messages(5).iter().map(|m| m.id).collect();
        assert_eq!(left, [2, 3]);
        assert_eq!(
            event(
                &mut s,
                "MESSAGE_DELETE_BULK",
                json!({"ids": ["2"], "channel_id": "6"})
            ),
            None
        );
    }

    #[test]
    fn deleted_while_loading_is_not_restored_and_foreign_history_dropped() {
        let mut s = store_from(base_ready(json!({})));
        s.open_channel(5);
        event(&mut s, "MESSAGE_DELETE", json!({"id": 3, "channel_id": 5}));
        let page = |ids: &[(u64, u64)]| {
            let list: Vec<Value> = ids
                .iter()
                .rev()
                .map(|(id, ch)| json!({"id": id, "channel_id": ch, "author": {"id": 2, "username": "x"}}))
                .collect();
            parse_messages(Value::from(list).to_string().as_bytes(), 1).unwrap()
        };
        s.insert_history(5, page(&[(1, 5), (2, 99), (3, 5), (4, 5)]));
        let ids: Vec<u64> = s.messages(5).iter().map(|m| m.id).collect();
        assert_eq!(ids, [1, 4]);
        assert_eq!(s.prepend_history(5, page(&[(0, 99)])), 0);
    }

    #[test]
    fn history_page_capped_at_100_while_parsing() {
        let list: Vec<Value> = (0..150)
            .map(|id| json!({"id": id, "channel_id": 5, "author": {"id": 2, "username": "x"}}))
            .collect();
        let mut list = list;
        list[0] = json!({"broken": true});
        let msgs = parse_messages(Value::from(list).to_string().as_bytes(), 1).unwrap();
        assert_eq!(msgs.len(), 99);
    }

    #[test]
    fn dms_move_up_on_new_messages() {
        let mut s = store_from(base_ready(json!({})));
        assert_eq!(s.dms()[0].id, 8);
        post(&mut s, 90, 7, 2, None);
        assert_eq!(s.dms()[0].id, 7);
    }

    #[test]
    fn ready_collections_are_capped() {
        let guilds: Vec<Value> = (1..=250u64).map(|id| json!({"id": id})).collect();
        let mut dms: Vec<Value> = vec![json!({"bad": 1}); 10];
        dms.extend((1..=1100u64).map(|id| json!({"id": id + 10_000, "type": 1, "name": "x"})));
        let users: Vec<Value> = (1..=6000u64)
            .map(|id| json!({"id": id, "username": "u"}))
            .collect();
        let s = store_from(json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": guilds, "private_channels": dms, "users": users
        }));
        assert_eq!(s.guilds().len(), MAX_GUILDS);
        assert_eq!(s.dms().len(), MAX_DMS - 10);
        let mut s = s;
        assert_eq!(event(&mut s, "GUILD_CREATE", json!({"id": 999})), None);
        assert_eq!(s.guilds().len(), MAX_GUILDS);
    }

    #[test]
    fn hidden_channel_loses_cache_and_denied_channel_is_hidden() {
        let mut s = store_from(json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "owner_id": 4,
                "roles": [{"id": 9, "permissions": "1024"}, {"id": 3, "permissions": "0"}],
                "members": [{"user_id": 1, "roles": []}],
                "channels": [{"id": 5, "type": 0, "permission_overwrites": [
                    {"id": 3, "type": 0, "allow": "0", "deny": "1024"}
                ]}, {"id": 6, "type": 0, "permission_overwrites": []}]}]
        }));
        assert!(s.channel_visible(5));
        s.open_channel(5);
        post(&mut s, 51, 5, 2, Some(9));
        assert_eq!(s.messages(5).len(), 1);
        // We get role 3, which denies VIEW_CHANNEL on #5.
        event(
            &mut s,
            "GUILD_MEMBER_UPDATE",
            json!({"guild_id": 9, "user": {"id": 1}, "roles": ["3"]}),
        );
        assert!(!s.channel_visible(5));
        assert!(s.messages(5).is_empty());
        // A 403 hides a channel and drops its messages.
        s.open_channel(6);
        post(&mut s, 61, 6, 2, Some(9));
        s.deny(6);
        assert!(!s.channel_visible(6));
        assert!(s.messages(6).is_empty());
    }

    #[test]
    fn left_guild_drops_its_settings_and_unreadable_settings_are_flagged() {
        let mut s = store_from(base_ready(json!({"user_guild_settings": [
            {"guild_id": 9, "muted": true}, {"guild_id": null}
        ]})));
        assert!(!s.settings().unreadable);
        event(
            &mut s,
            "GUILD_DELETE",
            json!({"id": 9, "unavailable": true}),
        );
        assert!(s.settings().guild(Some(9)).is_some());
        event(&mut s, "GUILD_DELETE", json!({"id": 9}));
        assert!(s.settings().guild(Some(9)).is_none());
        let s = store_from(base_ready(json!({"user_guild_settings": {"oops": 1}})));
        assert!(s.settings().unreadable);
    }

    #[test]
    fn incoming_message_is_kept_once() {
        let mut s = store_from(base_ready(json!({})));
        post(&mut s, 51, 5, 2, Some(9));
        let (m, guild) = s.take_incoming().unwrap();
        assert_eq!((m.id, m.channel_id, guild), (51, 5, Some(9)));
        assert!(s.take_incoming().is_none());
        assert_eq!(s.channel_ref(5).map(|c| c.guild), Some(Some(9)));
        assert_eq!(s.channel_ref(7).map(|c| c.guild), Some(None));
        assert!(s.channel_ref(99).is_none());
    }

    #[test]
    fn rejected_channels_never_leave_overwrites() {
        let channels: Vec<_> = (1..=500).map(|id| json!({"id":id,"type":0})).collect();
        let mut s = store_from(base_ready(json!({"guilds":[{"id":9,"channels":channels}]})));
        for id in [501, 502, 500] {
            event(
                &mut s,
                "CHANNEL_UPDATE",
                json!({"id":id,"type":0,"guild_id":9,"permission_overwrites":[]}),
            );
        }
        let g = &s.guilds()[0];
        assert_eq!(g.overwrites.len(), 1);
        assert!(g.overwrites.contains_key(&500));
    }

    #[test]
    fn old_acks_preserve_later_mentions_even_outside_the_cache() {
        let mut s = store_from(base_ready(json!({})));
        post(&mut s, 71, 7, 2, None);
        assert_eq!(s.plan_ack(7, Instant::now()), Ack::Now(71));
        post(&mut s, 72, 7, 2, None);
        post(&mut s, 73, 7, 2, None);
        s.mark_read(7, 71);
        assert_eq!(s.mention_count(7), 2);
        event(
            &mut s,
            "MESSAGE_ACK",
            json!({"channel_id":7,"message_id":72,"mention_count":0}),
        );
        assert_eq!(s.mention_count(7), 1);
        s.mark_read(7, 73);
        event(
            &mut s,
            "MESSAGE_ACK",
            json!({"channel_id":7,"message_id":71,"mention_count":2}),
        );
        assert!(!s.unread(7));
        assert_eq!(s.mention_count(7), 0);
    }

    #[test]
    fn malformed_settings_inside_valid_envelope_fail_closed() {
        for bad in [
            json!({"guild_id":9,"muted":"bad"}),
            json!({"guild_id":9,"channel_overrides":[{"channel_id":"oops","muted":true}]}),
            json!({"guild_id":9,"message_notifications":"bad"}),
        ] {
            let s = store_from(base_ready(json!({"user_guild_settings":{"entries":[bad]}})));
            assert!(s.settings().unreadable);
        }
    }

    #[test]
    fn invalid_update_and_reidentify_keep_last_valid_mute() {
        let mut s = store_from(base_ready(json!({"user_guild_settings":[
            {"guild_id":9,"channel_overrides":[{"channel_id":5,"muted":true}]}
        ]})));
        let bad = json!({"guild_id":9,"channel_overrides":[{"channel_id":5,"muted":"?"}]});
        event(&mut s, "USER_GUILD_SETTINGS_UPDATE", bad.clone());
        assert!(
            s.settings()
                .guild(Some(9))
                .unwrap()
                .channel(5)
                .unwrap()
                .mute
                .muted
        );
        s.apply_ready(&to_raw_value(&base_ready(json!({"user_guild_settings":[bad]}))).unwrap())
            .unwrap();
        assert!(
            s.settings()
                .guild(Some(9))
                .unwrap()
                .channel(5)
                .unwrap()
                .mute
                .muted
        );
        assert!(s.settings().unreadable);
    }

    #[test]
    fn guild_update_refreshes_identity_and_clears_only_explicit_null_icon() {
        let mut s = ready();
        assert_eq!(
            event(
                &mut s,
                "GUILD_UPDATE",
                json!({"id":G1,"properties":{"name":"Nuevo"}})
            ),
            Some(Change::Guilds)
        );
        assert_eq!(s.guilds()[0].name, "Nuevo");
        assert_eq!(s.guilds()[0].icon.as_deref(), Some("abc123"));
        event(&mut s, "GUILD_UPDATE", json!({"id":G1,"icon":null}));
        assert_eq!(s.guilds()[0].name, "Nuevo");
        assert!(s.guilds()[0].icon.is_none());
        event(
            &mut s,
            "GUILD_UPDATE",
            json!({"id":G1,"name":"Otro","properties":{"icon":"abc"}}),
        );
        assert_eq!(s.guilds()[0].name, "Otro");
        assert_eq!(s.guilds()[0].icon.as_deref(), Some("abc"));
    }

    #[test]
    fn removing_reactions_by_id_then_all_is_idempotent() {
        let mut s = store_with_reaction(2);
        for id in [71, 72] {
            event(
                &mut s,
                "MESSAGE_REACTION_ADD",
                json!({"channel_id":GENERAL,"message_id":1,"user_id":5,"emoji":{"name":"same","id":id}}),
            );
        }
        let clear = json!({"channel_id":GENERAL,"message_id":1,"emoji":{"name":null,"id":"71"}});
        assert_eq!(
            event(&mut s, "MESSAGE_REACTION_REMOVE_EMOJI", clear.clone()),
            Some(Change::Messages(GENERAL))
        );
        assert_eq!(event(&mut s, "MESSAGE_REACTION_REMOVE_EMOJI", clear), None);
        let keys: Vec<_> = s.messages(GENERAL)[0]
            .reactions
            .iter()
            .map(|r| r.emoji.as_str())
            .collect();
        assert_eq!(keys, ["x", "same:72"]);
        let all = json!({"channel_id":GENERAL,"message_id":1});
        assert_eq!(
            event(&mut s, "MESSAGE_REACTION_REMOVE_ALL", all.clone()),
            Some(Change::Messages(GENERAL))
        );
        assert_eq!(event(&mut s, "MESSAGE_REACTION_REMOVE_ALL", all), None);
        assert!(s.messages(GENERAL)[0].reactions.is_empty());
    }

    #[test]
    fn own_reaction_echoes_do_not_double_count_or_remove_others() {
        let mut s = store_with_reaction(2);
        for kind in ["MESSAGE_REACTION_ADD", "MESSAGE_REACTION_REMOVE"] {
            for _ in 0..2 {
                s.apply_dispatch(kind, &reaction_event("x")).unwrap();
            }
            let r = &s.messages(GENERAL)[0].reactions[0];
            assert_eq!(r.count, if r.me { 3 } else { 2 });
        }
    }
    #[test]
    fn member_list_follows_the_watched_channel() {
        let ready = json!({
            "user": {"id": 1, "username": "me"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "roles": [
                {"id": "9", "permissions": "0", "name": "@everyone", "color": 0, "position": 0},
                {"id": "20", "permissions": "0", "name": "Mods", "color": 255, "position": 2, "hoist": true},
                {"id": "21", "permissions": "0", "name": "Rojo", "color": 16711680, "position": 1}
            ], "channels": [{"id": 5, "type": 0}]}]
        });
        let mut s = store_from(ready);
        assert_eq!(
            s.role_meta(9, 20).map(|m| (m.name.as_str(), m.hoist)),
            Some(("Mods", true))
        );
        let update = json!({"guild_id": "9", "id": "everyone", "ops": [{"op": "SYNC", "range": [0, 99], "items": [
            {"group": {"id": "20", "count": 1}},
            {"member": {"user": {"id": "4", "username": "ana"}, "roles": ["21", "20"],
                        "presence": {"status": "online", "activities": []}}}
        ]}]});
        // Sin suscripción no se guarda nada.
        assert_eq!(
            event(&mut s, "GUILD_MEMBER_LIST_UPDATE", update.clone()),
            None
        );
        assert!(s.watch_members(9, 5));
        assert!(!s.watch_members(9, 5));
        assert_eq!(
            event(&mut s, "GUILD_MEMBER_LIST_UPDATE", update),
            Some(Change::Members)
        );
        let list = s.member_list().unwrap();
        let crate::member_list::Row::Member(m) = &list.rows[1] else {
            panic!("expected a member")
        };
        // El rol más alto con color: Mods (posición 2).
        assert_eq!(m.color, Some(255));
        // Un READY nuevo mantiene la suscripción, vacía hasta su SYNC.
        let (fresh, _) =
            Store::prepare_ready(&to_raw_value(&base_ready(json!({}))).unwrap()).unwrap();
        s.replace_ready(fresh);
        assert_eq!(
            s.member_list().map(|l| (l.guild, l.channel, l.rows.len())),
            Some((9, 5, 0))
        );
        s.unwatch_members();
        assert!(s.member_list().is_none());
    }

    #[test]
    fn peer_presences_from_supplemental_and_updates() {
        let mut s = store_from(base_ready(json!({})));
        let sup = json!({"guilds": [], "merged_presences": {"friends": [
            {"user_id": "2", "status": "idle", "activities": [{"type": 0, "name": "Tetris"}]}
        ]}});
        event(&mut s, "READY_SUPPLEMENTAL", sup);
        let seen = |s: &Store, id| s.peer(id).map(|p| (p.status, p.line.to_string()));
        assert_eq!(seen(&s, 2), Some(("idle", "Jugando a Tetris".into())));
        assert!(s.peer(2).unwrap().rich.is_some());
        let upd = json!({"user": {"id": "3"}, "status": "offline", "activities": []});
        assert_eq!(
            event(&mut s, "PRESENCE_UPDATE", upd.clone()),
            Some(Change::Members)
        );
        assert_eq!(event(&mut s, "PRESENCE_UPDATE", upd), None);
        assert_eq!(seen(&s, 3), Some(("offline", String::new())));
        // Las de servidor no se guardan (llegan por la lista).
        let g = json!({"user": {"id": "4"}, "guild_id": "9", "status": "online"});
        assert_eq!(event(&mut s, "PRESENCE_UPDATE", g), None);
        assert_eq!(seen(&s, 4), None);
        // La nuestra sigue cambiando nuestro estado.
        let me = json!({"user": {"id": "1"}, "status": "dnd"});
        assert_eq!(event(&mut s, "PRESENCE_UPDATE", me), Some(Change::Me));
        assert_eq!(s.my_status(), "dnd");
        // Los MD guardan a sus participantes.
        assert_eq!(s.dm(7).unwrap().recipients()[0].username, "ana");
    }
}
