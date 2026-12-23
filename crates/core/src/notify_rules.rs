//! Decides whether an incoming message should raise a notification.

use crate::model::{
    Guild, GuildSettings, Message, NOTIFY_ALL, NOTIFY_MENTIONS, NOTIFY_NOTHING, Settings,
};

/// What `should_notify` needs besides the message and the settings.
#[derive(Debug, Clone, Copy, Default)]
pub struct NotifyContext {
    pub me: u64,
    /// The channel visible while the window has focus.
    pub focused: Option<u64>,
    /// `None` for DMs and group DMs.
    pub guild: Option<u64>,
    /// The guild's `default_message_notifications`, when known.
    pub guild_default: Option<u8>,
    /// Unix ms, to tell expired mutes apart.
    pub now_ms: u64,
}

/// Discord's rules: the channel override (unless it inherits) wins over the
/// guild level; a guild that inherits uses the guild default, and without
/// one, only mentions. DMs notify always. A muted guild or channel still lets
/// unsuppressed mentions through; an expired mute does not count. Unreadable
/// settings notify nothing.
pub fn should_notify(msg: &Message, settings: &Settings, cx: NotifyContext) -> bool {
    should_notify_in(msg, settings, cx, None)
}

/// Prefer the nearest explicit level. Mutes are cumulative and may expire
/// independently. Discord has at most two ancestors: parent and category.
pub(crate) fn channel_rules(
    gs: Option<&GuildSettings>,
    guild: Option<&Guild>,
    id: u64,
    now_ms: u64,
) -> (bool, Option<u8>) {
    let Some(gs) = gs else { return (false, None) };
    let mut muted = gs.mute.active(now_ms);
    let mut level = None;
    if !gs.channel_overrides.is_empty() {
        let mut current = id;
        for _ in 0..3 {
            if let Some(rule) = gs.channel(current) {
                muted |= rule.mute.active(now_ms);
                level = level.or(rule.level);
            }
            let Some(g) = guild else { break };
            let parent = g
                .threads
                .iter()
                .find(|t| t.id == current)
                .map(|t| t.parent_id)
                .or_else(|| g.channels.iter().find(|c| c.id == current)?.parent_id);
            let Some(parent) = parent else { break };
            current = parent;
        }
    }
    (muted, level.or(gs.level))
}

pub(crate) fn should_notify_in(
    msg: &Message,
    settings: &Settings,
    cx: NotifyContext,
    guild: Option<&Guild>,
) -> bool {
    if msg.author.id == cx.me || cx.focused == Some(msg.channel_id) || settings.unreadable {
        return false;
    }
    let gs = settings.guild(cx.guild);
    let mentions = msg.mentions;
    let mentioned = mentions.user
        || (mentions.role && !gs.is_some_and(|g| g.suppress_roles))
        || (mentions.everyone && !gs.is_some_and(|g| g.suppress_everyone));
    let (muted, level) = channel_rules(gs, guild, msg.channel_id, cx.now_ms);
    let level = if cx.guild.is_none() {
        NOTIFY_ALL
    } else {
        level
            .or_else(|| guild.and_then(|g| g.default_notifications))
            .or(cx.guild_default)
            .unwrap_or(NOTIFY_MENTIONS)
    };
    match level {
        NOTIFY_ALL => !muted || mentioned,
        NOTIFY_NOTHING => false,
        _ => mentioned,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ChannelOverride, GuildSettings, MessageMentions, Mute, User};
    use crate::store::Store;
    use serde_json::{Value, json, value::to_raw_value};

    const ME: u64 = 1;

    fn msg(channel: u64, author: u64, mention: bool) -> Message {
        Message {
            id: 1,
            channel_id: channel,
            author: User {
                id: author,
                ..Default::default()
            },
            content: "x".into(),
            timestamp: "".into(),
            edited: false,
            referenced_id: None,
            mentions: MessageMentions {
                user: mention,
                ..Default::default()
            },
            reactions: Default::default(),
            attachments: Default::default(),
            embeds: Default::default(),
            kind: 0,
            extra: None,
        }
    }

    const NOW: u64 = 1_800_000_000_000;

    fn muted(on: bool) -> Mute {
        Mute {
            muted: on,
            end_ms: None,
        }
    }

    fn settings(g: Option<u64>, mute: bool, ov: Vec<(u64, bool)>) -> Settings {
        Settings {
            guilds: vec![GuildSettings {
                guild_id: g,
                mute: muted(mute),
                channel_overrides: ov
                    .into_iter()
                    .map(|(channel_id, m)| ChannelOverride {
                        channel_id,
                        mute: muted(m),
                        level: None,
                    })
                    .collect(),
                ..Default::default()
            }],
            unreadable: false,
        }
    }

    fn should(m: &Message, s: &Settings, focused: Option<u64>, guild: Option<u64>) -> bool {
        should_notify(
            m,
            s,
            NotifyContext {
                me: ME,
                focused,
                guild,
                guild_default: None,
                now_ms: NOW,
            },
        )
    }

    fn ready(preferences: Value) -> Store {
        let mut store = Store::new();
        let ready = json!({
            "user": {"id": ME, "username": "me"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": "9", "channels": [{"id": "5", "type": 0}]}, {"id": "10"}],
            "merged_members": [[{"user_id": ME, "roles": ["7"]}], [{"user_id": ME, "roles": ["8"]}]],
            "user_guild_settings": {"entries": [preferences]}
        });
        store.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        store.open_channel(5);
        store
    }

    fn dispatch(store: &mut Store, kind: &str, data: Value) {
        store
            .apply_dispatch(kind, &to_raw_value(&data).unwrap())
            .unwrap();
    }

    fn incoming(store: &mut Store, mut data: Value) {
        // Cada CREATE de la prueba representa un mensaje distinto.
        data["id"] = json!(store.messages(5).last().map_or(42, |m| m.id + 1));
        data["guild_id"] = json!("9");
        data["channel_id"] = json!("5");
        data["author"] = json!({"id": "2", "username": "ana"});
        dispatch(store, "MESSAGE_CREATE", data);
    }

    fn notifies(store: &Store) -> bool {
        should(
            store.messages(5).last().unwrap(),
            store.settings(),
            None,
            Some(9),
        )
    }

    #[test]
    fn suppress_everyone_skips_everyone() {
        let mut s = ready(json!({"guild_id": "9", "suppress_everyone": true}));
        incoming(&mut s, json!({"mention_everyone": true}));
        assert!(s.messages(5)[0].mentions_me());
        assert!(!notifies(&s));
    }

    #[test]
    fn suppress_everyone_keeps_direct_mention() {
        let mut s = ready(json!({
            "guild_id": 9, "muted": true, "suppress_everyone": true, "suppress_roles": true
        }));
        incoming(
            &mut s,
            json!({"mention_everyone": true, "mention_roles": ["7"], "mentions": [{"id": ME}]}),
        );
        assert!(notifies(&s));
        dispatch(
            &mut s,
            "MESSAGE_UPDATE",
            json!({"id": 42, "channel_id": 5, "mentions": [], "mention_everyone": true}),
        );
        let mentions = s.messages(5)[0].mentions;
        assert!(!mentions.user && mentions.role && mentions.everyone);
        assert!(!notifies(&s));
    }

    #[test]
    fn suppress_roles_skips_role_mention() {
        let mut s = ready(json!({"guild_id": 9, "suppress_everyone": true}));
        incoming(&mut s, json!({"mention_roles": ["7"]}));
        assert!(notifies(&s));
        dispatch(
            &mut s,
            "USER_GUILD_SETTINGS_UPDATE",
            json!({"guild_id": "9", "suppress_roles": true}),
        );
        assert!(s.messages(5)[0].mentions_me());
        assert!(!notifies(&s));
    }

    #[test]
    fn everyone_notifies_without_suppress() {
        let mut s = ready(json!({"guild_id": 9, "suppress_roles": true}));
        incoming(&mut s, json!({"mention_everyone": true}));
        assert!(notifies(&s));
        dispatch(
            &mut s,
            "MESSAGE_UPDATE",
            json!({"id": 42, "channel_id": 5, "mentions": []}),
        );
        assert!(notifies(&s));
        dispatch(
            &mut s,
            "USER_GUILD_SETTINGS_UPDATE",
            json!({"guild_id": 9, "suppress_everyone": true}),
        );
        assert!(!notifies(&s));
    }

    #[test]
    fn role_mention_with_own_role() {
        let mut s = ready(json!({"guild_id": 9}));
        incoming(&mut s, json!({"mention_roles": ["8"]}));
        assert!(!notifies(&s));
        incoming(&mut s, json!({"mention_roles": [8, "7"]}));
        assert!(notifies(&s));
        dispatch(
            &mut s,
            "MESSAGE_UPDATE",
            json!({"id": 43, "channel_id": 5, "mention_roles": []}),
        );
        assert!(!s.messages(5)[1].mentions_me());
        dispatch(
            &mut s,
            "GUILD_MEMBER_UPDATE",
            json!({"guild_id": 9, "user_id": ME, "roles": null}),
        );
        incoming(&mut s, json!({"mention_roles": ["7"]}));
        assert!(!notifies(&s));
    }

    #[test]
    fn own_message_never() {
        assert!(!should(&msg(5, ME, true), &Settings::default(), None, None));
    }

    #[test]
    fn focused_channel_never() {
        assert!(!should(
            &msg(5, 2, true),
            &Settings::default(),
            Some(5),
            None
        ));
    }

    #[test]
    fn dm_notifies() {
        assert!(should(
            &msg(5, 2, false),
            &Settings::default(),
            Some(6),
            None
        ));
    }

    #[test]
    fn dm_muted_only_mentions() {
        let s = settings(None, false, vec![(5, true)]);
        assert!(!should(&msg(5, 2, false), &s, None, None));
        assert!(should(&msg(5, 2, true), &s, None, None));
    }

    #[test]
    fn guild_unmuted_only_mentions() {
        let s = Settings::default();
        assert!(!should(&msg(5, 2, false), &s, None, Some(9)));
        assert!(should(&msg(5, 2, true), &s, None, Some(9)));
    }

    #[test]
    fn guild_muted_only_mentions() {
        let s = settings(Some(9), true, vec![]);
        assert!(!should(&msg(5, 2, false), &s, None, Some(9)));
        assert!(should(&msg(5, 2, true), &s, None, Some(9)));
    }

    #[test]
    fn channel_override_wins() {
        // An unmuted override without a level inherits the muted guild.
        let s = settings(Some(9), true, vec![(5, false)]);
        assert!(!should(&msg(5, 2, false), &s, None, Some(9)));
        let s = settings(Some(9), false, vec![(5, true)]);
        assert!(!should(&msg(5, 2, false), &s, None, Some(9)));
        assert!(should(&msg(5, 2, true), &s, None, Some(9)));
    }

    #[test]
    fn other_guild_settings_do_not_apply() {
        // Guild 8 is muted with a channel override; a message in guild 9
        // follows the defaults (mentions only), not guild 8's settings.
        let s = settings(Some(8), true, vec![(5, false)]);
        assert!(!should(&msg(5, 2, false), &s, None, Some(9)));
        assert!(should(&msg(5, 2, true), &s, None, Some(9)));
        // DM settings (`guild_id: None`) do not leak into a guild either.
        let s = settings(None, false, vec![(5, false)]);
        assert!(!should(&msg(5, 2, false), &s, None, Some(9)));
    }

    fn levels(guild: Option<u8>, channel: Option<u8>) -> Settings {
        let mut s = settings(Some(9), false, vec![(5, false)]);
        s.guilds[0].level = guild;
        s.guilds[0].channel_overrides[0].level = channel;
        s
    }

    fn should_with_default(s: &Settings, default: Option<u8>) -> bool {
        should_notify(
            &msg(5, 2, false),
            s,
            NotifyContext {
                me: ME,
                guild: Some(9),
                guild_default: default,
                now_ms: NOW,
                ..Default::default()
            },
        )
    }

    #[test]
    fn channel_nothing_beats_guild_all() {
        let s = levels(Some(NOTIFY_ALL), Some(NOTIFY_NOTHING));
        assert!(!should(&msg(5, 2, false), &s, None, Some(9)));
        assert!(!should(&msg(5, 2, true), &s, None, Some(9)));
    }

    #[test]
    fn channel_all_beats_guild_mentions() {
        let s = levels(Some(NOTIFY_MENTIONS), Some(NOTIFY_ALL));
        assert!(should(&msg(5, 2, false), &s, None, Some(9)));
    }

    #[test]
    fn expired_mute_notifies() {
        let mut s = levels(Some(NOTIFY_ALL), None);
        s.guilds[0].mute = Mute {
            muted: true,
            end_ms: Some(NOW + 1),
        };
        assert!(!should(&msg(5, 2, false), &s, None, Some(9)));
        s.guilds[0].mute.end_ms = Some(NOW);
        assert!(should(&msg(5, 2, false), &s, None, Some(9)));
        // Same for a channel mute.
        let mut s = levels(Some(NOTIFY_ALL), None);
        s.guilds[0].channel_overrides[0].mute = Mute {
            muted: true,
            end_ms: Some(NOW - 1),
        };
        assert!(should(&msg(5, 2, false), &s, None, Some(9)));
    }

    #[test]
    fn inheriting_guild_uses_guild_default() {
        let s = levels(None, None);
        assert!(should_with_default(&s, Some(NOTIFY_ALL)));
        assert!(!should_with_default(&s, Some(NOTIFY_MENTIONS)));
        // No default known: only mentions.
        assert!(!should_with_default(&s, None));
        // An explicit guild level wins over the default.
        let s = levels(Some(NOTIFY_MENTIONS), None);
        assert!(!should_with_default(&s, Some(NOTIFY_ALL)));
    }

    #[test]
    fn unreadable_settings_notify_nothing() {
        let s = Settings {
            unreadable: true,
            ..Default::default()
        };
        assert!(!should(&msg(5, 2, true), &s, None, None));
    }

    #[test]
    fn parsed_settings_levels_and_mute_end() {
        let mut s = ready(json!({
            "guild_id": "9", "message_notifications": 0, "muted": true,
            "mute_config": {"end_time": "2020-01-01T00:00:00.000000+00:00"},
            "channel_overrides": [
                {"channel_id": "5", "message_notifications": 2},
                {"channel_id": "6", "message_notifications": 3, "muted": true,
                 "mute_config": {"end_time": null}},
                {"bad": true}
            ]
        }));
        let g = s.settings().guild(Some(9)).unwrap();
        assert_eq!(g.level, Some(NOTIFY_ALL));
        assert_eq!(g.mute.end_ms, Some(1_577_836_800_000));
        assert_eq!(g.channel_overrides.len(), 2);
        assert_eq!(g.channel(5).unwrap().level, Some(NOTIFY_NOTHING));
        let six = g.channel(6).unwrap();
        assert_eq!((six.level, six.mute.end_ms), (None, None));
        assert!(six.mute.active(NOW));
        incoming(&mut s, json!({"content": "x"}));
        assert!(!notifies(&s));
    }
}
