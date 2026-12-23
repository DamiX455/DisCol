//! Who is in which voice channel or private call.
//!
//! Only what the UI shows is kept: user, display profile, channel, mute/deaf
//! and whether the camera or a Go Live is on.
//! Other users' voice `session_id` is never stored. Ours lives in the app's
//! voice task only.

use crate::gateway::protocol::MAX_MEMBER_IDS;
use crate::lru::ByteLru;
use crate::model::{Lenient, Sf, User, bounded_ids, optional_hash, optional_name, snowflake};
use compact_str::CompactString;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Voice states kept per guild; the rest are ignored.
pub const MAX_GUILD_VOICE: usize = 1000;
/// One shared budget for all guilds, including members who left voice.
const MAX_VOICE_MEMBERS: usize = 2000;
const MAX_QUEUED_MEMBERS: usize = 500;
const MEMBER_INTERVAL: Duration = Duration::from_secs(2);
const MEMBER_RETRY: Duration = Duration::from_secs(5 * 60);
/// Voice states (and ringing users) kept per private call.
pub const MAX_CALL_VOICE: usize = 25;
/// Private calls tracked at once.
pub const MAX_CALLS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceState {
    pub user: u64,
    pub channel: u64,
    /// Muted by themselves or by a moderator.
    pub mute: bool,
    /// Deafened by themselves or by a moderator.
    pub deaf: bool,
    /// Camera on (`self_video`).
    pub video: bool,
    /// Sharing the screen with Go Live (`self_stream`).
    pub stream: bool,
}

#[derive(Debug, PartialEq, Deserialize)]
struct VoiceMember {
    user: User,
    #[serde(default, deserialize_with = "optional_name")]
    nick: Option<CompactString>,
    /// Hash del avatar propio del servidor.
    #[serde(default, deserialize_with = "optional_hash")]
    avatar: Option<CompactString>,
}

/// Cómo se ve alguien en un servidor: apodo y hash de su avatar propio.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MemberLook {
    #[serde(default, deserialize_with = "optional_name")]
    pub nick: Option<CompactString>,
    #[serde(default, deserialize_with = "optional_hash")]
    pub avatar: Option<CompactString>,
}

impl MemberLook {
    /// El apodo, si se ve algo de él.
    pub fn name(&self) -> Option<&str> {
        self.nick.as_deref().filter(|n| crate::text::visible(n))
    }

    /// Referencia al avatar propio de `guild`
    /// ([`crate::cdn::member_image_ref`]).
    pub fn avatar_ref(&self, guild: u64) -> Option<CompactString> {
        let hash = self.avatar.as_deref().filter(|h| !h.is_empty())?;
        Some(crate::cdn::member_image_ref(guild, hash))
    }
}

#[derive(Deserialize)]
pub(crate) struct MembersChunk {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub guild_id: u64,
    #[serde(default, deserialize_with = "optional_name")]
    nonce: Option<CompactString>,
    #[serde(
        default,
        deserialize_with = "bounded_ids::<_, VoiceMember, MAX_MEMBER_IDS>"
    )]
    members: Vec<VoiceMember>,
    #[serde(default, deserialize_with = "bounded_ids::<_, Sf, MAX_MEMBER_IDS>")]
    not_found: Vec<Sf>,
}

impl VoiceMember {
    fn look(&self) -> MemberLook {
        MemberLook {
            nick: self.nick.clone(),
            avatar: self.avatar.clone(),
        }
    }
}

type MemberKey = (u64, u64); // (guild, user)

#[derive(Debug)]
struct MemberBatch {
    sent: Instant,
    // A reply flips the flag, but the ID still counts towards the cooldown.
    awaiting_reply: HashMap<u64, bool>,
}

#[derive(Debug, Default)]
struct MemberRequests {
    queued: BTreeSet<MemberKey>,
    // The two-second interval bounds each guild to 150 batches in five minutes.
    recent: HashMap<u64, Vec<MemberBatch>>,
}

impl MemberRequests {
    /// Only the first answer to a sent request may fill the cache. A
    /// VOICE_STATE_UPDATE with a profile also counts as an answer.
    fn resolve(&mut self, (guild, user): MemberKey) -> bool {
        let Some(batches) = self.recent.get_mut(&guild) else {
            return false;
        };
        batches
            .iter_mut()
            .rev()
            .find_map(|b| b.awaiting_reply.get_mut(&user))
            .is_some_and(std::mem::take)
    }

    fn take(&mut self, now: Instant) -> Vec<(u64, Vec<u64>)> {
        self.recent.retain(|_, batches| {
            batches.retain(|b| now.duration_since(b.sent) < MEMBER_RETRY);
            !batches.is_empty()
        });
        let mut batches = BTreeMap::<u64, Vec<u64>>::new();
        self.queued.retain(|&(guild, user)| {
            if let Some(recent) = self.recent.get(&guild) {
                if recent
                    .iter()
                    .rev()
                    .any(|b| b.awaiting_reply.contains_key(&user))
                {
                    return false;
                }
                if recent
                    .last()
                    .is_some_and(|b| now.duration_since(b.sent) < MEMBER_INTERVAL)
                {
                    return true;
                }
            }
            let batch = batches.entry(guild).or_default();
            if batch.len() == MAX_MEMBER_IDS {
                return true;
            }
            batch.push(user);
            false
        });
        for (&guild, users) in &batches {
            self.recent.entry(guild).or_default().push(MemberBatch {
                sent: now,
                awaiting_reply: users.iter().map(|&id| (id, true)).collect(),
            });
        }
        batches.into_iter().collect()
    }
}

#[derive(Deserialize)]
pub(crate) struct RawVoiceState {
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub guild_id: Option<u64>,
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub channel_id: Option<u64>,
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub user_id: u64,
    #[serde(default)]
    member: Option<Lenient<VoiceMember>>,
    #[serde(default)]
    self_mute: bool,
    #[serde(default)]
    self_deaf: bool,
    #[serde(default)]
    mute: bool,
    #[serde(default)]
    deaf: bool,
    #[serde(default)]
    self_video: bool,
    #[serde(default)]
    self_stream: bool,
}

impl RawVoiceState {
    fn state(&self, channel: u64) -> VoiceState {
        VoiceState {
            user: self.user_id,
            channel,
            mute: self.self_mute || self.mute,
            deaf: self.self_deaf || self.deaf,
            video: self.self_video,
            stream: self.self_stream,
        }
    }
}

/// The `voice_states` of a guild object (GUILD_CREATE, READY,
/// READY_SUPPLEMENTAL). Invalid entries are skipped.
#[derive(Deserialize)]
pub(crate) struct GuildVoice {
    #[serde(default, deserialize_with = "snowflake::option::deserialize")]
    pub id: Option<u64>,
    // An omitted field is not an empty voice snapshot.
    #[serde(deserialize_with = "bounded_ids::<_, RawVoiceState, MAX_GUILD_VOICE>")]
    pub voice_states: Vec<RawVoiceState>,
}

#[derive(Deserialize)]
pub(crate) struct RawCall {
    #[serde(deserialize_with = "snowflake::deserialize")]
    pub channel_id: u64,
    #[serde(default, deserialize_with = "bounded_ids::<_, Sf, MAX_CALL_VOICE>")]
    ringing: Vec<Sf>,
    #[serde(
        default,
        deserialize_with = "bounded_ids::<_, RawVoiceState, MAX_CALL_VOICE>"
    )]
    voice_states: Vec<RawVoiceState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub channel: u64,
    /// Users being rung right now.
    pub ringing: Vec<u64>,
    pub states: Vec<VoiceState>,
    /// It was ringing for us at the last update (to ring only once).
    ringing_me: bool,
}

impl Call {
    fn is_empty(&self) -> bool {
        self.states.is_empty() && self.ringing.is_empty()
    }
}

/// A voice change for the UI: the channels whose member list changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub from: Option<u64>,
    pub to: Option<u64>,
}

#[derive(Debug)]
pub struct VoiceStates {
    guilds: HashMap<u64, Vec<VoiceState>>,
    calls: Vec<Call>,
    // Reading a name refreshes its LRU position even during in_channel iteration.
    // Negative replies (not_found) share the same budget as profiles.
    members: Mutex<ByteLru<MemberKey, Option<VoiceMember>>>,
    requests: MemberRequests,
}

impl Default for VoiceStates {
    fn default() -> Self {
        Self {
            guilds: HashMap::new(),
            calls: Vec::new(),
            members: Mutex::new(ByteLru::new(MAX_VOICE_MEMBERS)),
            requests: MemberRequests::default(),
        }
    }
}

impl VoiceStates {
    // The LRU is disposable. Never traverse possibly inconsistent links
    // after a panic, even when the next operation is a shared read.
    fn members_mut(&mut self) -> &mut ByteLru<MemberKey, Option<VoiceMember>> {
        if self.members.is_poisoned() {
            self.members = Mutex::new(ByteLru::new(MAX_VOICE_MEMBERS));
        }
        self.members
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn clear(&mut self) {
        self.guilds.clear();
        self.calls.clear();
        self.members_mut().clear();
        self.requests = MemberRequests::default();
    }

    fn observe_member(&mut self, guild: u64, raw: RawVoiceState, active: bool) {
        let key = (guild, raw.user_id);
        if let Some(member) = raw.member.and_then(|m| m.0)
            && member.user.id == raw.user_id
        {
            self.members_mut().insert(key, Some(member), 1);
            self.requests.queued.remove(&key);
            self.requests.resolve(key);
        } else if !active {
            self.requests.queued.remove(&key);
        } else if self.requests.queued.len() < MAX_QUEUED_MEMBERS
            && !self.members_mut().contains(&key)
        {
            self.requests.queued.insert(key);
        }
    }

    pub(crate) fn take_member_requests(&mut self, now: Instant) -> Vec<(u64, Vec<u64>)> {
        self.requests.take(now)
    }

    pub(crate) fn apply_members_chunk(&mut self, chunk: MembersChunk) -> bool {
        if chunk
            .nonce
            .is_some_and(|nonce| nonce.starts_with("search-"))
        {
            return false;
        }
        let found = chunk.members.into_iter().map(|m| (m.user.id, Some(m)));
        let missing = chunk.not_found.into_iter().map(|Sf(id)| (id, None));
        let mut changed = false;
        for (user, member) in found.chain(missing) {
            let key = (chunk.guild_id, user);
            if self.requests.resolve(key) {
                self.requests.queued.remove(&key);
                changed |= member.is_some();
                self.members_mut().insert(key, member, 1);
            }
        }
        changed
    }

    pub(crate) fn user_display(
        &self,
        guild: u64,
        user: u64,
    ) -> Option<(CompactString, Option<CompactString>)> {
        let mut members = self.members.lock().ok()?;
        let member = members.get(&(guild, user))?.as_ref()?;
        let look = member.look();
        let name = look.name().unwrap_or_else(|| member.user.display_name());
        let avatar = look
            .avatar_ref(guild)
            .or_else(|| member.user.avatar.clone());
        Some((name.into(), avatar))
    }

    /// Apodo y avatar propios de `user` en `guild`, si se conocen.
    pub(crate) fn look(&self, guild: u64, user: u64) -> Option<MemberLook> {
        let mut members = self.members.lock().ok()?;
        Some(members.get(&(guild, user))?.as_ref()?.look())
    }

    /// El perfil de servidor que llega con un mensaje. `true` si cambia el
    /// que ya se conocía.
    pub(crate) fn observe_author(&mut self, guild: u64, user: &User, look: MemberLook) -> bool {
        let key = (guild, user.id);
        self.requests.queued.remove(&key);
        self.requests.resolve(key);
        let member = VoiceMember {
            user: user.clone(),
            nick: look.nick,
            avatar: look.avatar,
        };
        let old = match self.members_mut().get(&key) {
            Some(Some(old)) if *old == member => return false,
            Some(Some(old)) => Some(old.look() != member.look()),
            _ => None,
        };
        self.members_mut().insert(key, Some(member), 1);
        old.unwrap_or(false)
    }

    /// GUILD_MEMBER_UPDATE: solo toca a quien ya se conoce.
    pub(crate) fn update_member(
        &mut self,
        guild: u64,
        user: u64,
        nick: Option<Option<CompactString>>,
        avatar: Option<Option<CompactString>>,
    ) -> bool {
        let key = (guild, user);
        let Some(Some(old)) = self.members_mut().get(&key) else {
            return false;
        };
        let member = VoiceMember {
            user: old.user.clone(),
            nick: nick.unwrap_or_else(|| old.nick.clone()),
            avatar: avatar.unwrap_or_else(|| old.avatar.clone()),
        };
        if *old == member {
            return false;
        }
        self.members_mut().insert(key, Some(member), 1)
    }

    /// Pide (op 8, con los límites de siempre) los perfiles de servidor que
    /// falten: los autores del historial llegan sin apodo.
    pub(crate) fn want_members(&mut self, guild: u64, users: impl Iterator<Item = u64>) {
        for user in users {
            let key = (guild, user);
            if self.requests.queued.len() >= MAX_QUEUED_MEMBERS {
                return;
            }
            if !self.members_mut().contains(&key) {
                self.requests.queued.insert(key);
            }
        }
    }

    /// Everyone known to be in a voice channel or private call.
    pub fn states(&self) -> impl Iterator<Item = &VoiceState> {
        self.guilds
            .values()
            .flatten()
            .chain(self.calls.iter().flat_map(|c| &c.states))
    }

    /// Users in this voice channel or private call.
    pub fn in_channel(&self, channel: u64) -> impl Iterator<Item = &VoiceState> {
        self.states().filter(move |s| s.channel == channel)
    }

    pub fn call(&self, channel: u64) -> Option<&Call> {
        self.calls.iter().find(|c| c.channel == channel)
    }

    /// Number of states kept for a guild.
    pub fn guild_len(&self, guild: u64) -> usize {
        self.guilds.get(&guild).map_or(0, Vec::len)
    }

    pub(crate) fn set_guild(&mut self, guild: u64, raw: Vec<RawVoiceState>) {
        self.requests.queued.retain(|&(id, _)| id != guild);
        let mut list = Vec::new();
        for r in raw.into_iter().take(MAX_GUILD_VOICE) {
            let active = r.channel_id.is_some();
            if let Some(channel) = r.channel_id {
                list.push(r.state(channel));
            }
            self.observe_member(guild, r, active);
        }
        if list.is_empty() {
            self.guilds.remove(&guild);
        } else {
            self.guilds.insert(guild, list);
        }
    }

    pub(crate) fn remove_guild(&mut self, guild: u64) {
        self.guilds.remove(&guild);
        self.requests.queued.retain(|&(id, _)| id != guild);
        self.requests.recent.remove(&guild);
        self.members_mut().retain(|&(id, _)| id != guild);
    }

    /// VOICE_STATE_UPDATE. `guild` is `None` for private calls. A state
    /// is only kept for a known guild (`known_guild`) or a known DM
    /// (`known_dm`).
    pub(crate) fn update(
        &mut self,
        raw: RawVoiceState,
        known_guild: bool,
        known_dm: impl Fn(u64) -> bool,
    ) -> Option<Moved> {
        let new = raw.channel_id.map(|c| raw.state(c));
        let from = match raw.guild_id {
            Some(guild) => {
                let list = self.guilds.entry(guild).or_default();
                let from = take_user(list, raw.user_id);
                let active = new.filter(|_| known_guild && list.len() < MAX_GUILD_VOICE);
                if let Some(state) = active {
                    list.push(state);
                }
                if list.is_empty() {
                    self.guilds.remove(&guild);
                }
                if known_guild {
                    self.observe_member(guild, raw, active.is_some());
                }
                from
            }
            None => {
                let from = self
                    .calls
                    .iter_mut()
                    .find_map(|c| take_user(&mut c.states, raw.user_id));
                if let Some(state) = new
                    && known_dm(state.channel)
                    && let Some(call) = self.call_entry(state.channel)
                    && call.states.len() < MAX_CALL_VOICE
                {
                    call.states.push(state);
                }
                self.calls.retain(|c| !c.is_empty());
                from
            }
        };
        let to = new.map(|s| s.channel);
        (from.is_some() || to.is_some()).then_some(Moved { from, to })
    }

    fn call_entry(&mut self, channel: u64) -> Option<&mut Call> {
        let pos = match self.calls.iter().position(|c| c.channel == channel) {
            Some(pos) => pos,
            None if self.calls.len() < MAX_CALLS => {
                self.calls.push(Call {
                    channel,
                    ringing: Vec::new(),
                    states: Vec::new(),
                    ringing_me: false,
                });
                self.calls.len() - 1
            }
            None => return None,
        };
        self.calls.get_mut(pos)
    }

    /// CALL_CREATE replaces the call; CALL_UPDATE only changes who rings.
    /// Returns `(rings, caller)`: `rings` only when it starts ringing for
    /// `me`. A call with nobody in it and nobody ringing is dropped.
    pub(crate) fn upsert_call(
        &mut self,
        raw: RawCall,
        create: bool,
        me: u64,
    ) -> Option<(bool, Option<u64>)> {
        let call = self.call_entry(raw.channel_id)?;
        call.ringing = raw.ringing.into_iter().map(|s| s.0).collect();
        if create {
            call.states = raw
                .voice_states
                .iter()
                .map(|r| r.state(r.channel_id.unwrap_or(raw.channel_id)))
                .filter(|s| s.channel == raw.channel_id)
                .collect();
        }
        let now = call.ringing.contains(&me) && !call.states.iter().any(|s| s.user == me);
        let rings = now && !call.ringing_me;
        call.ringing_me = now;
        let caller = call.states.iter().map(|s| s.user).find(|&u| u != me);
        self.calls.retain(|c| !c.is_empty());
        Some((rings, caller))
    }

    pub(crate) fn delete_call(&mut self, channel: u64) -> bool {
        let before = self.calls.len();
        self.calls.retain(|c| c.channel != channel);
        before != self.calls.len()
    }

    /// READY_SUPPLEMENTAL / READY guild entries.
    pub(crate) fn set_guilds_from(&mut self, guilds: &[&RawValue], known: impl Fn(u64) -> bool) {
        for raw in guilds {
            if let Ok(g) = serde_json::from_str::<GuildVoice>(raw.get())
                && let Some(id) = g.id
                && known(id)
            {
                self.set_guild(id, g.voice_states);
            }
        }
    }
}

fn take_user(list: &mut Vec<VoiceState>, user: u64) -> Option<u64> {
    let pos = list.iter().position(|s| s.user == user)?;
    Some(list.swap_remove(pos).channel)
}

#[cfg(test)]
mod tests {
    use crate::store::{Change, Store};
    use serde_json::{Value, json, value::to_raw_value};
    use std::time::{Duration, Instant};

    const ME: u64 = 1;
    const GUILD: u64 = 9;
    const VOICE: u64 = 5;
    const OTHER: u64 = 6;
    const DM: u64 = 7;

    #[test]
    fn poisoned_member_cache_does_not_break_voice_or_ready() {
        let mut voice = super::VoiceStates::default();
        let _ = std::panic::catch_unwind(|| {
            let _guard = voice.members.lock().unwrap();
            panic!("poison");
        });
        assert_eq!(voice.user_display(GUILD, 2), None);
        voice.set_guild(
            GUILD,
            vec![
                serde_json::from_value(json!({
                    "user_id":2, "channel_id":VOICE
                }))
                .unwrap(),
            ],
        );
        assert_eq!(voice.guild_len(GUILD), 1);
        voice.remove_guild(GUILD);
        voice.clear();
    }

    fn store() -> Store {
        store_with_dms(0)
    }

    /// Plus `extra` DMs with ids 10_000, 10_001…
    fn store_with_dms(extra: u64) -> Store {
        let mut dms =
            vec![json!({"id": DM, "type": 1, "recipients": [{"id": 2, "username": "ana"}]})];
        dms.extend((0..extra).map(|i| json!({"id": 10_000 + i, "type": 1, "recipients": []})));
        let ready = json!({
            "user": {"id": ME, "username": "me"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": GUILD, "channels": [
                {"id": VOICE, "type": 2}, {"id": OTHER, "type": 2}
            ]}],
            "private_channels": dms
        });
        let mut s = Store::new();
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        s
    }

    fn event(s: &mut Store, kind: &str, data: Value) -> Option<Change> {
        s.apply_dispatch(kind, &to_raw_value(&data).unwrap())
            .unwrap()
    }

    fn users(s: &Store, channel: u64) -> Vec<(u64, bool, bool)> {
        let mut v: Vec<_> = s
            .voice()
            .in_channel(channel)
            .map(|v| (v.user, v.mute, v.deaf))
            .collect();
        v.sort_unstable();
        v
    }

    fn state(guild: Option<u64>, channel: Option<u64>, user: u64) -> Value {
        json!({
            "guild_id": guild.map(|g| g.to_string()),
            "channel_id": channel.map(|c| c.to_string()),
            "user_id": user.to_string(),
            "session_id": "secret-session", "self_mute": false, "self_deaf": false,
            "mute": false, "deaf": false
        })
    }

    fn join(s: &mut Store, user: u64) {
        event(
            s,
            "VOICE_STATE_UPDATE",
            state(Some(GUILD), Some(VOICE), user),
        );
    }

    #[test]
    fn missing_voice_profiles_queued() {
        let mut s = Store::new();
        let ready = json!({
            "user": {"id": ME, "username": "me"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": GUILD, "voice_states": [
                {"channel_id": VOICE, "user_id": "2"},
                {"channel_id": VOICE, "user_id": 3, "member": {"user": {"id": 3, "username": "bea"}}},
                {"channel_id": VOICE, "user_id": 4, "member": {"user": {"id": 99, "username": "wrong"}}}
            ]}]
        });
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        for user in [3, 4, 5, 6, 7] {
            event(
                &mut s,
                "VOICE_STATE_UPDATE",
                state(Some(GUILD), Some(OTHER), user),
            );
        }
        event(&mut s, "VOICE_STATE_UPDATE", state(Some(GUILD), None, 6));
        let mut profile = state(Some(GUILD), Some(OTHER), 7);
        profile["member"] = json!({"user": {"id": 7, "username": "here"}});
        event(&mut s, "VOICE_STATE_UPDATE", profile);
        event(
            &mut s,
            "VOICE_STATE_UPDATE",
            state(Some(88), Some(OTHER), 8),
        );
        event(&mut s, "VOICE_STATE_UPDATE", state(None, Some(DM), 9));
        assert_eq!(
            s.take_member_requests(Instant::now()),
            [(GUILD, vec![2, 4, 5])]
        );
    }

    #[test]
    fn member_requests_batched_and_rate_limited() {
        let mut s = store();
        let states: Vec<_> = (10..=110)
            .map(|user| state(None, Some(VOICE), user))
            .collect();
        event(
            &mut s,
            "READY_SUPPLEMENTAL",
            json!({"guilds": [{"id": GUILD, "voice_states": states}]}),
        );
        event(
            &mut s,
            "GUILD_CREATE",
            json!({"id": 11, "voice_states": [state(None, Some(OTHER), 10)]}),
        );
        let now = Instant::now();
        assert_eq!(
            s.take_member_requests(now),
            [(GUILD, (10..110).collect()), (11, vec![10])]
        );
        join(&mut s, 10);
        assert!(
            s.take_member_requests(now + Duration::from_millis(1999))
                .is_empty()
        );
        assert_eq!(
            s.take_member_requests(now + Duration::from_secs(2)),
            [(GUILD, vec![110])]
        );
        join(&mut s, 10);
        assert!(
            s.take_member_requests(now + Duration::from_secs(299))
                .is_empty()
        );
        join(&mut s, 10);
        assert_eq!(
            s.take_member_requests(now + Duration::from_secs(300)),
            [(GUILD, vec![10])]
        );
    }

    #[test]
    fn busy_guild_does_not_exhaust_another_guilds_requests() {
        let mut s = store();
        let mut now = Instant::now();
        // More unique requests than the profile LRU holds, all within five minutes.
        for start in [10, 510, 1010, 1510] {
            let states: Vec<_> = (start..start + 500)
                .map(|user| json!({"user_id": user, "channel_id": VOICE}))
                .collect();
            event(
                &mut s,
                "GUILD_CREATE",
                json!({"id": GUILD, "voice_states": states}),
            );
            for _ in 0..5 {
                assert_eq!(s.take_member_requests(now)[0].1.len(), 100);
                now += Duration::from_secs(2);
            }
        }
        join(&mut s, 10);
        event(
            &mut s,
            "GUILD_CREATE",
            json!({"id": 11, "voice_states": [state(None, Some(OTHER), 10)]}),
        );
        assert_eq!(s.take_member_requests(now), [(11, vec![10])]);
    }

    #[test]
    fn member_queue_is_bounded_and_reset() {
        let mut s = store();
        let states: Vec<_> = (10..610)
            .map(|user| state(None, Some(VOICE), user))
            .collect();
        event(
            &mut s,
            "GUILD_CREATE",
            json!({"id": GUILD, "voice_states": states}),
        );
        let now = Instant::now();
        let count: usize = (0..6)
            .flat_map(|i| s.take_member_requests(now + Duration::from_secs(i * 2)))
            .map(|(_, ids)| ids.len())
            .sum();
        assert_eq!(count, 500);
        join(&mut s, 999);
        event(&mut s, "GUILD_DELETE", json!({"id": GUILD}));
        assert!(
            s.take_member_requests(now + Duration::from_secs(12))
                .is_empty()
        );
        let late = json!({"guild_id": GUILD, "members": [{"user": {"id": 10, "username": "old"}}]});
        assert_eq!(event(&mut s, "GUILD_MEMBERS_CHUNK", late), None);
        assert_eq!(s.user_display(GUILD, 10), None);
    }

    #[test]
    fn members_chunk_fills_profiles() {
        let mut s = store();
        join(&mut s, 2);
        join(&mut s, 3);
        assert_eq!(
            s.take_member_requests(Instant::now()),
            [(GUILD, vec![2, 3])]
        );
        let chunk = json!({"guild_id": "9", "members": [
            {"user": {"id": "2", "username": "ana", "avatar": "abc"}, "nick": "Ani"},
            {"user": {"id": 3}},
            {"user": {"id": 3, "username": "bea", "global_name": "Bea"}}
        ]});
        assert_eq!(
            event(&mut s, "GUILD_MEMBERS_CHUNK", chunk),
            Some(Change::Channels(GUILD))
        );
        assert_eq!(
            s.user_display(GUILD, 2),
            Some(("Ani".into(), Some("abc".into())))
        );
        assert_eq!(s.user_display(GUILD, 3), Some(("Bea".into(), None)));
        assert_eq!(users(&s, VOICE), [(2, false, false), (3, false, false)]);
    }

    #[test]
    fn unsolicited_members_ignored() {
        let mut s = store();
        join(&mut s, 2);
        let member = json!({"user": {"id": 2, "username": "two"}});
        let chunk = json!({"guild_id": GUILD, "members": [member, {"user": {"id": 3, "username": "extra"}}]});
        // Being queued is not enough, and a request only covers one guild.
        assert_eq!(event(&mut s, "GUILD_MEMBERS_CHUNK", chunk.clone()), None);
        s.take_member_requests(Instant::now());
        event(&mut s, "GUILD_CREATE", json!({"id": 11}));
        assert_eq!(
            event(
                &mut s,
                "GUILD_MEMBERS_CHUNK",
                json!({"guild_id": 11, "members": [member]})
            ),
            None
        );
        assert_eq!(s.user_display(11, 2), None);
        let mut large = vec![json!({"user": {"id": 3, "username": "extra"}}); 100];
        large.push(member);
        event(
            &mut s,
            "GUILD_MEMBERS_CHUNK",
            json!({"guild_id": GUILD, "members": large}),
        );
        assert_eq!(s.user_display(GUILD, 2), None);
        event(&mut s, "GUILD_MEMBERS_CHUNK", chunk);
        assert_eq!(s.user_display(GUILD, 2).unwrap().0, "two");
        assert_eq!(s.user_display(GUILD, 3), None);
        let replay =
            json!({"guild_id": GUILD, "members": [{"user": {"id": 2, "username": "replay"}}]});
        assert_eq!(event(&mut s, "GUILD_MEMBERS_CHUNK", replay), None);
        assert_eq!(s.user_display(GUILD, 2).unwrap().0, "two");
    }

    #[test]
    fn late_chunk_cannot_replace_voice_profile_or_cross_ready() {
        let mut s = store();
        let now = Instant::now();
        join(&mut s, 2);
        join(&mut s, 3);
        assert_eq!(s.take_member_requests(now), [(GUILD, vec![2, 3])]);
        let mut fresh = state(Some(GUILD), Some(OTHER), 2);
        fresh["member"] = json!({"user": {"id": 2, "username": "fresh"}});
        event(&mut s, "VOICE_STATE_UPDATE", fresh);
        let late = |user| json!({"guild_id": GUILD, "members": [{"user": {"id": user, "username": "old"}}]});
        assert_eq!(event(&mut s, "GUILD_MEMBERS_CHUNK", late(2)), None);
        assert_eq!(s.user_display(GUILD, 2).unwrap().0, "fresh");

        join(&mut s, 4);
        let ready = json!({"user": {"id": ME, "username": "me"}, "session_id": "new",
                           "resume_gateway_url": "wss://x.invalid", "guilds": [{"id": GUILD}]});
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        assert_eq!(event(&mut s, "GUILD_MEMBERS_CHUNK", late(3)), None);
        assert_eq!(s.user_display(GUILD, 3), None);
        join(&mut s, 3);
        assert_eq!(s.take_member_requests(now), [(GUILD, vec![3])]);
    }

    #[test]
    fn not_found_not_requeued() {
        let mut s = store();
        let now = Instant::now();
        join(&mut s, 2);
        assert_eq!(s.take_member_requests(now), [(GUILD, vec![2])]);
        let chunk = json!({"guild_id": GUILD, "members": [], "not_found": ["2", 3]});
        assert_eq!(event(&mut s, "GUILD_MEMBERS_CHUNK", chunk), None);
        join(&mut s, 2);
        join(&mut s, 3);
        assert_eq!(
            s.take_member_requests(now + Duration::from_secs(301)),
            [(GUILD, vec![3])]
        );
        assert_eq!(s.user_display(GUILD, 2), None);
    }

    #[test]
    fn voice_member_user_cached() {
        let mut s = store();
        let mut update = state(Some(GUILD), Some(VOICE), 2);
        update["member"] = json!({
            "nick": "Ani",
            "user": {"id": "2", "username": "ana", "global_name": "Ana", "avatar": "abc"}
        });
        event(&mut s, "VOICE_STATE_UPDATE", update.clone());
        assert_eq!(
            s.user_display(GUILD, 2),
            Some(("Ani".into(), Some("abc".into())))
        );

        // A move without a member (or with somebody else's id) keeps the profile.
        event(
            &mut s,
            "VOICE_STATE_UPDATE",
            state(Some(GUILD), Some(OTHER), 2),
        );
        update["member"]["user"]["id"] = json!("3");
        update["member"]["nick"] = json!("Wrong user");
        event(&mut s, "VOICE_STATE_UPDATE", update.clone());
        assert_eq!(s.user_display(GUILD, 3), None);
        assert_eq!(s.user_display(GUILD, 2).unwrap().0, "Ani");

        update["member"]["user"]["id"] = json!(2);
        update["member"]["nick"] = Value::Null;
        update.as_object_mut().unwrap().remove("guild_id");
        event(
            &mut s,
            "GUILD_CREATE",
            json!({"id": 10, "voice_states": [
                update,
                {"channel_id": 8, "user_id": 3, "member": {"user": {"id": 3, "username": "bea"}}}
            ]}),
        );
        assert_eq!(
            s.user_display(10, 2),
            Some(("Ana".into(), Some("abc".into())))
        );
        assert_eq!(s.user_display(10, 3), Some(("bea".into(), None)));
        assert_eq!(s.user_display(GUILD, 2).unwrap().0, "Ani");
        event(&mut s, "GUILD_DELETE", json!({"id": 10}));
        assert_eq!(s.user_display(10, 2), None);
        assert_eq!(s.user_display(GUILD, 2).unwrap().0, "Ani");
    }

    #[test]
    fn voice_member_refresh_and_ready_reset() {
        let mut s = store();
        let mut update = state(Some(GUILD), Some(VOICE), 2);
        update["member"] = json!({"user": {"id": 2, "username": "ana"}, "nick": "a".repeat(150)});
        event(&mut s, "VOICE_STATE_UPDATE", update.clone());
        assert_eq!(s.user_display(GUILD, 2).unwrap().0.len(), 100);
        update["member"] =
            json!({"user": {"id": "2", "username": "ana", "avatar": "new"}, "nick": null});
        event(&mut s, "VOICE_STATE_UPDATE", update.clone());
        assert_eq!(
            s.user_display(GUILD, 2),
            Some(("ana".into(), Some("new".into())))
        );

        // Bad profile data must not discard a valid voice state.
        update["channel_id"] = json!(OTHER);
        update["member"] = json!({"user": {"id": 2}});
        event(&mut s, "VOICE_STATE_UPDATE", update);
        assert_eq!(users(&s, OTHER), [(2, false, false)]);
        assert_eq!(s.user_display(GUILD, 2).unwrap().0, "ana");
        let ready = json!({"user": {"id": 1, "username": "me"}, "session_id": "s",
                           "resume_gateway_url": "wss://x.invalid", "guilds": [{"id": GUILD}]});
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        assert_eq!(s.user_display(GUILD, 2), None);
    }

    #[test]
    fn voice_members_evict_least_recently_used_across_guilds() {
        let mut s = store();
        for guild in [GUILD, 10] {
            let states: Vec<_> = (1..=1000)
                .map(|id| {
                    json!({"channel_id": VOICE, "user_id": id,
                                 "member": {"user": {"id": id, "username": "u"}}})
                })
                .collect();
            event(
                &mut s,
                "GUILD_CREATE",
                json!({"id": guild, "voice_states": states}),
            );
        }
        assert!(s.user_display(GUILD, 1).is_some());
        event(
            &mut s,
            "GUILD_CREATE",
            json!({"id": 11, "voice_states": [{
                "channel_id": 12, "user_id": 7, "member": {"user": {"id": 7, "username": "new"}}
            }]}),
        );
        assert!(s.user_display(GUILD, 1).is_some());
        assert_eq!(s.user_display(GUILD, 2), None);
        assert!(s.user_display(10, 2).is_some());
        assert!(s.user_display(11, 7).is_some());
    }

    #[test]
    fn voice_state_tracking() {
        let mut s = store();
        let change = event(
            &mut s,
            "VOICE_STATE_UPDATE",
            state(Some(GUILD), Some(VOICE), 2),
        );
        assert_eq!(
            change,
            Some(Change::Voice {
                from: None,
                to: Some(VOICE)
            })
        );
        let mut muted = state(Some(GUILD), Some(VOICE), 3);
        muted["self_mute"] = json!(true);
        muted["deaf"] = json!(true);
        event(&mut s, "VOICE_STATE_UPDATE", muted);
        assert_eq!(users(&s, VOICE), [(2, false, false), (3, true, true)]);

        // Moving to another channel leaves the first one.
        let change = event(
            &mut s,
            "VOICE_STATE_UPDATE",
            state(Some(GUILD), Some(OTHER), 2),
        );
        assert_eq!(
            change,
            Some(Change::Voice {
                from: Some(VOICE),
                to: Some(OTHER)
            })
        );
        assert_eq!(users(&s, VOICE), [(3, true, true)]);
        assert_eq!(users(&s, OTHER), [(2, false, false)]);

        // GUILD_CREATE replaces the guild's list.
        event(
            &mut s,
            "GUILD_CREATE",
            json!({"id": GUILD, "channels": [{"id": VOICE, "type": 2}],
                   "voice_states": [{"channel_id": VOICE, "user_id": 4, "session_id": "x"}]}),
        );
        assert_eq!(users(&s, VOICE), [(4, false, false)]);
        assert!(users(&s, OTHER).is_empty());

        // Unknown guilds are not tracked.
        event(&mut s, "VOICE_STATE_UPDATE", state(Some(77), Some(78), 2));
        assert!(users(&s, 78).is_empty());
    }

    #[test]
    fn leave_clears_state() {
        let mut s = store();
        event(
            &mut s,
            "VOICE_STATE_UPDATE",
            state(Some(GUILD), Some(VOICE), ME),
        );
        event(&mut s, "VOICE_STATE_UPDATE", state(None, Some(DM), 2));
        let change = event(&mut s, "VOICE_STATE_UPDATE", state(Some(GUILD), None, ME));
        assert_eq!(
            change,
            Some(Change::Voice {
                from: Some(VOICE),
                to: None
            })
        );
        assert!(users(&s, VOICE).is_empty());
        assert_eq!(s.voice().guild_len(GUILD), 0);
        event(&mut s, "VOICE_STATE_UPDATE", state(None, None, 2));
        assert!(users(&s, DM).is_empty());
        // Leaving when not in voice changes nothing.
        assert_eq!(
            event(&mut s, "VOICE_STATE_UPDATE", state(Some(GUILD), None, 3)),
            None
        );
        // GUILD_DELETE drops the guild's states.
        event(
            &mut s,
            "VOICE_STATE_UPDATE",
            state(Some(GUILD), Some(VOICE), 2),
        );
        event(&mut s, "GUILD_DELETE", json!({"id": GUILD}));
        assert!(users(&s, VOICE).is_empty());
        // CALL_DELETE drops the call.
        event(&mut s, "VOICE_STATE_UPDATE", state(None, Some(DM), 2));
        event(&mut s, "CALL_DELETE", json!({"channel_id": DM}));
        assert!(s.voice().call(DM).is_none());
        assert!(users(&s, DM).is_empty());
    }

    #[test]
    fn voice_states_capped() {
        let mut s = store_with_dms(super::MAX_CALLS as u64 + 10);
        let many: Vec<Value> = (0..1500)
            .map(|u| json!({"channel_id": VOICE, "user_id": 1000 + u}))
            .collect();
        event(
            &mut s,
            "GUILD_CREATE",
            json!({"id": GUILD, "channels": [{"id": VOICE, "type": 2}], "voice_states": many}),
        );
        assert_eq!(s.voice().guild_len(GUILD), super::MAX_GUILD_VOICE);
        event(
            &mut s,
            "VOICE_STATE_UPDATE",
            state(Some(GUILD), Some(VOICE), 99_999),
        );
        assert_eq!(s.voice().guild_len(GUILD), super::MAX_GUILD_VOICE);
        assert!(!users(&s, VOICE).iter().any(|u| u.0 == 99_999));

        for u in 0..40 {
            event(&mut s, "VOICE_STATE_UPDATE", state(None, Some(DM), 100 + u));
        }
        assert_eq!(users(&s, DM).len(), super::MAX_CALL_VOICE);
        let ring: Vec<String> = (0..40).map(|u| (100 + u).to_string()).collect();
        event(
            &mut s,
            "CALL_UPDATE",
            json!({"channel_id": DM, "ringing": ring}),
        );
        assert_eq!(
            s.voice().call(DM).unwrap().ringing.len(),
            super::MAX_CALL_VOICE
        );
        for c in 0..(super::MAX_CALLS as u64 + 10) {
            event(
                &mut s,
                "CALL_CREATE",
                json!({"channel_id": 10_000 + c, "ringing": ["2"]}),
            );
        }
        assert!(s.voice().call(10_000).is_some());
        assert!(s.voice().call(10_000 + super::MAX_CALLS as u64).is_none());
    }

    #[test]
    fn empty_calls_are_dropped_and_ring_once() {
        let mut s = store();
        let ring = json!({"channel_id": DM, "ringing": [ME.to_string()],
                          "voice_states": [{"channel_id": DM, "user_id": "2"}]});
        let rang = |c: Option<Change>| matches!(c, Some(Change::Call { rings: true, .. }));
        assert!(rang(event(&mut s, "CALL_CREATE", ring.clone())));
        // The same ringing again does not ring twice.
        assert!(!rang(event(&mut s, "CALL_UPDATE", ring.clone())));
        // Stop ringing, then ring again: a new ring.
        event(
            &mut s,
            "CALL_UPDATE",
            json!({"channel_id": DM, "ringing": []}),
        );
        assert!(rang(event(&mut s, "CALL_UPDATE", ring)));
        // Nobody left and nobody ringing: the call is gone.
        event(
            &mut s,
            "CALL_UPDATE",
            json!({"channel_id": DM, "ringing": []}),
        );
        event(&mut s, "VOICE_STATE_UPDATE", state(None, None, 2));
        assert!(s.voice().call(DM).is_none());
        // Channels that are not known DMs never create calls.
        event(&mut s, "VOICE_STATE_UPDATE", state(None, Some(555), 2));
        assert!(s.voice().call(555).is_none());
        assert_eq!(
            event(
                &mut s,
                "CALL_CREATE",
                json!({"channel_id": 556, "ringing": [ME.to_string()]})
            ),
            None
        );
        assert!(s.voice().call(556).is_none());
    }

    #[test]
    fn call_create_tracked() {
        let mut s = store();
        let change = event(
            &mut s,
            "CALL_CREATE",
            json!({"channel_id": DM, "message_id": "1", "region": "x",
                   "ringing": [ME.to_string()],
                   "voice_states": [{"channel_id": DM, "user_id": "2", "session_id": "x"}]}),
        );
        assert_eq!(
            change,
            Some(Change::Call {
                channel: DM,
                rings: true,
                caller: Some(2)
            })
        );
        assert_eq!(users(&s, DM), [(2, false, false)]);
        assert_eq!(s.voice().call(DM).unwrap().ringing, [ME]);

        // Stop ringing: no longer incoming.
        let change = event(
            &mut s,
            "CALL_UPDATE",
            json!({"channel_id": DM, "ringing": []}),
        );
        assert_eq!(
            change,
            Some(Change::Call {
                channel: DM,
                rings: false,
                caller: Some(2)
            })
        );
        assert_eq!(
            event(&mut s, "CALL_DELETE", json!({"channel_id": DM})),
            Some(Change::Call {
                channel: DM,
                rings: false,
                caller: None
            })
        );
        // A new READY forgets every call.
        event(&mut s, "CALL_CREATE", json!({"channel_id": DM}));
        let s2 = {
            let mut s2 = s;
            let ready = json!({"user": {"id": ME, "username": "me"},
                               "session_id": "s", "resume_gateway_url": "wss://x.invalid"});
            s2.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
            s2
        };
        assert!(s2.voice().call(DM).is_none());
    }

    /// Camera and Go Live come with the voice state: a change is a change
    /// of the channel's member list.
    #[test]
    fn camera_and_go_live_flags() {
        let mut s = store();
        let state = |video: bool, stream: bool| {
            json!({"guild_id": GUILD, "channel_id": VOICE, "user_id": 3,
                "self_video": video, "self_stream": stream})
        };
        event(&mut s, "VOICE_STATE_UPDATE", state(false, false));
        let flags = |s: &Store| {
            let v = s.voice().in_channel(VOICE).next().unwrap();
            (v.video, v.stream)
        };
        assert_eq!(flags(&s), (false, false));
        let change = event(&mut s, "VOICE_STATE_UPDATE", state(true, true));
        assert!(matches!(change, Some(Change::Voice { .. })), "{change:?}");
        assert_eq!(flags(&s), (true, true));
    }
}
