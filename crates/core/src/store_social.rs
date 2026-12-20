//! Parte social de la Store: relaciones, participantes de los grupos, no
//! leídos para la bandeja y la página de historial alrededor de un mensaje.

use super::*;
use crate::model::group_name;
use crate::relationships::{RecipientEvent, RecipientUser, Relations};

/// Un canal con mensajes sin leer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unread {
    pub channel: u64,
    pub last: u64,
    pub mentions: u32,
}

/// El MD de uno a uno con `user`.
fn is_dm_with(c: &Channel, user: u64) -> bool {
    c.kind == ChannelKind::Dm && c.recipients().first().is_some_and(|u| u.id == user)
}

impl Store {
    pub fn relations(&self) -> &Relations {
        &self.relations
    }

    pub fn is_blocked(&self, user: u64) -> bool {
        self.relations.is_blocked(user)
    }

    /// Eventos de amigos y de participantes de un grupo.
    pub(super) fn social_dispatch(
        &mut self,
        kind: &str,
        data: &RawValue,
    ) -> Result<Option<Change>, StoreError> {
        Ok(match kind {
            "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" | "RELATIONSHIP_REMOVE" => {
                let Some(user) = self.relations.apply(kind, data) else {
                    return Ok(None);
                };
                self.rename_dm(user);
                Some(Change::Relations)
            }
            "CHANNEL_RECIPIENT_ADD" | "CHANNEL_RECIPIENT_REMOVE" => {
                let e: RecipientEvent = parse(data)?;
                let Some(&i) = self.dm_index.get(&e.channel_id) else {
                    return Ok(None);
                };
                let c = &mut Arc::make_mut(&mut self.dms)[i];
                let id = e.user.id();
                let unnamed = c.name == group_name(c.recipients());
                let Some(dm) = &mut c.dm else {
                    return Ok(None);
                };
                dm.recipients.retain(|u| u.id != id);
                if kind == "CHANNEL_RECIPIENT_ADD"
                    && let RecipientUser::Full(u) = e.user
                {
                    dm.recipients.push(u);
                }
                // Sin nombre propio se llama como sus participantes.
                if unnamed {
                    c.name = group_name(&dm.recipients);
                }
                Some(Change::Channels(0))
            }
            _ => None,
        })
    }

    /// El MD con `user` lleva su apodo de amigo, si lo tiene.
    fn rename_dm(&mut self, user: u64) {
        if let Some(i) = self.dms.iter().position(|c| is_dm_with(c, user)) {
            let name = self.dm_name(&self.dms[i]);
            if let Some(name) = name.filter(|n| *n != self.dms[i].name) {
                Arc::make_mut(&mut self.dms)[i].name = name;
            }
        }
    }

    /// Nombre de un MD de uno a uno. `None`: no lo es, o no se sabe de quién.
    pub(super) fn dm_name(&self, c: &Channel) -> Option<CompactString> {
        let u = c
            .recipients()
            .first()
            .filter(|_| c.kind == ChannelKind::Dm)?;
        let nick = self.relations.get(u.id).and_then(|r| r.nick());
        Some(nick.unwrap_or_else(|| u.display_name()).into())
    }

    /// READY: los MD de los amigos con apodo.
    pub(super) fn name_dms(&mut self) {
        let nicked: Vec<u64> = self
            .relations
            .all()
            .iter()
            .filter(|r| r.nick().is_some())
            .map(|r| r.id)
            .collect();
        for user in nicked {
            self.rename_dm(user);
        }
    }

    /// El MD abierto con esta persona.
    pub fn dm_with(&self, user: u64) -> Option<u64> {
        self.dms.iter().find(|c| is_dm_with(c, user)).map(|c| c.id)
    }

    /// Canales con mensajes nuevos, del más reciente al más antiguo, sin los
    /// silenciados (salvo que nos mencionen) ni los que no se pueden leer.
    pub fn unread_channels(&self, now_ms: u64, max: usize) -> Vec<Unread> {
        let mut out = Vec::new();
        let mut add = |guild: Option<&Guild>, id: u64, last: Option<u64>| {
            if !self.read.contains_key(&id) || !self.channel_visible(id) {
                return;
            }
            let mentions = self.mention_count(id);
            if mentions == 0 {
                let gs = self.settings.guild(guild.map(|g| g.id));
                if !self.unread_at(id, last) || notify_rules::channel_rules(gs, guild, id, now_ms).0
                {
                    return;
                }
            }
            let cached = self.messages(id).last().map(|m| m.id);
            if let Some(last) = last.max(cached) {
                out.push(Unread {
                    channel: id,
                    last,
                    mentions,
                });
            }
        };
        for c in self.dms.iter() {
            add(None, c.id, c.last_message_id);
        }
        for g in &self.guilds {
            for c in &g.channels {
                if matches!(c.kind, ChannelKind::Text | ChannelKind::Announcement) {
                    add(Some(g), c.id, c.last_message_id);
                }
            }
            for t in g.threads.iter().filter(|t| !t.archived) {
                add(Some(g), t.id, t.last_message_id);
            }
        }
        out.sort_unstable_by_key(|u| std::cmp::Reverse(u.last));
        out.truncate(max);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json, value::to_raw_value};

    fn store() -> Store {
        let mut s = Store::new();
        let ready = json!({
            "user": {"id": 1, "username": "yo"},
            "session_id": "s", "resume_gateway_url": "wss://x.invalid",
            "users": [
                {"id": 2, "username": "ana", "global_name": "Ana"},
                {"id": 3, "username": "bea"}
            ],
            "relationships": [
                {"id": "2", "type": 1, "nickname": "Anita"},
                {"id": "3", "type": 2}
            ],
            "guilds": [{"id": 9, "channels": [
                {"id": 50, "type": 0, "last_message_id": "900"},
                {"id": 51, "type": 0, "last_message_id": "950"},
                {"id": 52, "type": 2, "last_message_id": "990"}
            ]}],
            "private_channels": [
                {"id": 7, "type": 1, "last_message_id": "70", "recipient_ids": ["2"]},
                {"id": 8, "type": 3, "last_message_id": "980", "recipient_ids": ["2", "3"],
                 "owner_id": "1", "icon": "c0ffee"}
            ],
            "read_state": [
                {"id": 50, "last_message_id": "800"},
                {"id": 51, "last_message_id": "950"},
                {"id": 52, "last_message_id": "1"},
                {"id": 7, "last_message_id": "70"},
                {"id": 8, "last_message_id": "100", "mention_count": 3}
            ]
        });
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        s
    }

    fn event(s: &mut Store, kind: &str, data: Value) -> Option<Change> {
        s.apply_dispatch(kind, &to_raw_value(&data).unwrap())
            .unwrap()
    }

    #[test]
    fn friend_nick_names_the_dm() {
        let mut s = store();
        assert_eq!(s.dm(7).unwrap().name, "Anita");
        assert_eq!((s.dm_with(2), s.dm_with(3)), (Some(7), None));
        let nick = json!({"id": "2", "type": 1, "nickname": null});
        assert_eq!(
            event(&mut s, "RELATIONSHIP_UPDATE", nick),
            Some(Change::Relations)
        );
        assert_eq!(s.dm(7).unwrap().name, "Ana");
        // Un CHANNEL_CREATE del mismo MD no se lleva el apodo.
        let nick = json!({"id": "2", "type": 1, "nickname": "A."});
        event(&mut s, "RELATIONSHIP_UPDATE", nick);
        let dm = json!({"id": 7, "type": 1, "recipients": [{"id": 2, "username": "ana"}]});
        event(&mut s, "CHANNEL_CREATE", dm);
        assert_eq!(s.dm(7).unwrap().name, "A.");
    }

    #[test]
    fn groups_keep_owner_icon_and_people() {
        let mut s = store();
        let g = s.dm(8).unwrap();
        assert_eq!(g.name, "Ana, bea");
        assert_eq!((g.group_owner(), g.group_icon()), (Some(1), Some("c0ffee")));
        assert_eq!(s.dm(7).unwrap().group_owner(), None);
        let carla = json!({"channel_id": "8", "user": {"id": "4", "username": "carla"}});
        event(&mut s, "CHANNEL_RECIPIENT_ADD", carla.clone());
        assert_eq!(s.dm(8).unwrap().name, "Ana, bea, carla");
        let ana = json!({"channel_id": "8", "user": {"id": "2"}});
        event(&mut s, "CHANNEL_RECIPIENT_REMOVE", ana);
        assert_eq!(s.dm(8).unwrap().name, "bea, carla");
        // Con nombre propio, entrar o salir no lo cambia.
        let named = json!({"id": 8, "type": 3, "name": "Equipo", "owner_id": "3",
            "recipients": [{"id": 3, "username": "bea"}]});
        event(&mut s, "CHANNEL_UPDATE", named);
        event(&mut s, "CHANNEL_RECIPIENT_ADD", carla);
        let g = s.dm(8).unwrap();
        assert_eq!((g.name.as_str(), g.group_owner()), ("Equipo", Some(3)));
        assert_eq!((g.recipients().len(), g.group_icon()), (2, None));
        let other = json!({"channel_id": "404", "user": {"id": "4", "username": "c"}});
        assert_eq!(event(&mut s, "CHANNEL_RECIPIENT_ADD", other), None);
    }

    #[test]
    fn blocked_people_raise_no_notice() {
        let s = store();
        assert!(s.is_blocked(3) && !s.is_blocked(2));
        let cx = NotifyContext {
            me: 1,
            focused: None,
            guild: None,
            guild_default: None,
            now_ms: 0,
        };
        let msg = |author: u64| {
            let m = json!([{"id": 999, "channel_id": 8, "content": "x",
                "author": {"id": author, "username": "x"}}]);
            let mut list = parse_messages(m.to_string().as_bytes(), 1).unwrap();
            list.remove(0)
        };
        assert!(s.should_notify(&msg(2), cx));
        assert!(!s.should_notify(&msg(3), cx));
    }

    #[test]
    fn unread_list_is_newest_first_without_read_or_muted() {
        let mut s = store();
        let ids = |s: &Store| -> Vec<(u64, u32)> {
            s.unread_channels(0, 10)
                .iter()
                .map(|u| (u.channel, u.mentions))
                .collect()
        };
        assert_eq!(ids(&s), [(8, 3), (50, 0)]);
        assert_eq!(s.unread_channels(0, 1).len(), 1);
        let muted = json!({"guild_id": "9", "muted": true, "channel_overrides": []});
        event(&mut s, "USER_GUILD_SETTINGS_UPDATE", muted);
        assert_eq!(ids(&s), [(8, 3)]);
        s.mark_read(8, 980);
        assert!(ids(&s).is_empty());
    }
}
