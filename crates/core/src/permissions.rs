//! Discord channel visibility for the signed-in user.

use crate::model::{Channel, ChannelKind, Guild};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

/// Todos los permisos, sin pasar por las reglas de los canales.
pub const ADMINISTRATOR: u64 = 1 << 3;
pub const VIEW_CHANNEL: u64 = 1 << 10;
/// Crear invitaciones.
pub const CREATE_INSTANT_INVITE: u64 = 1;
/// Crear, editar y borrar canales.
pub const MANAGE_CHANNELS: u64 = 1 << 4;
/// Cambiar el nombre y el icono del servidor.
pub const MANAGE_GUILD: u64 = 1 << 5;
/// Moderación, registro de auditoría, apodos y roles.
pub const KICK_MEMBERS: u64 = 1 << 1;
pub const BAN_MEMBERS: u64 = 1 << 2;
pub const VIEW_AUDIT_LOG: u64 = 1 << 7;
pub const CHANGE_NICKNAME: u64 = 1 << 26;
pub const MANAGE_NICKNAMES: u64 = 1 << 27;
pub const MANAGE_ROLES: u64 = 1 << 28;
/// Aislar temporalmente.
pub const MODERATE_MEMBERS: u64 = 1 << 40;
/// Escribir en un canal (en un foro: publicar).
pub const SEND_MESSAGES: u64 = 1 << 11;
/// Hilos: gestionar los ajenos, crearlos y escribir en ellos.
pub const MANAGE_THREADS: u64 = 1 << 34;
pub const CREATE_PUBLIC_THREADS: u64 = 1 << 35;
pub const CREATE_PRIVATE_THREADS: u64 = 1 << 36;
pub const SEND_MESSAGES_IN_THREADS: u64 = 1 << 38;
/// Dueño o administrador: todo permitido.
const ALL: u64 = u64::MAX;

/// Use the current user's id and the roles stored for that user in `guild`.
/// Without a role snapshot, keep potentially accessible channels visible.
/// A category with children is shown if any child is visible. An empty
/// category uses its own overwrites. Children never inherit category rules.
pub fn can_view(guild: &Guild, channel: &Channel, me: u64) -> bool {
    let Some(visible) = visibility_check(guild, me) else {
        return true;
    };
    if channel.kind == ChannelKind::Category {
        let mut children = guild
            .channels
            .iter()
            .filter(|c| c.parent_id == Some(channel.id));
        if let Some(first) = children.next() {
            return visible(first) || children.any(visible);
        }
    }
    visible(channel)
}

/// Add this guild's denials to the store index. Aggregate children once so
/// categories never need to rescan the channel list.
pub(crate) fn cache_hidden(
    guild: &Guild,
    me: u64,
    hidden: &mut HashSet<u64>,
    denied: &HashSet<u64>,
) {
    cache_permission_denials(guild, me, hidden);
    // A 403 or an explicit removal applies even without a role snapshot.
    for thread in &guild.threads {
        if hidden.contains(&thread.parent_id)
            || denied.contains(&thread.parent_id)
            || guild.private_membership.get(&thread.id) == Some(&false)
        {
            hidden.insert(thread.id);
        }
    }
}

fn cache_permission_denials(guild: &Guild, me: u64, hidden: &mut HashSet<u64>) {
    let Some(visible) = visibility_check(guild, me) else {
        return;
    };
    // A capped channel list can omit a parent and its permission overwrites.
    if !guild.threads.is_empty() {
        let known: HashSet<_> = guild.channels.iter().map(|c| c.id).collect();
        for thread in &guild.threads {
            if !known.contains(&thread.parent_id) {
                hidden.insert(thread.id);
            }
        }
    }
    let mut categories = HashMap::<u64, bool>::new();
    for channel in &guild.channels {
        if channel.kind == ChannelKind::Category {
            continue;
        }
        let show = visible(channel);
        if let Some(parent) = channel.parent_id {
            *categories.entry(parent).or_default() |= show;
        }
        if !show {
            hidden.insert(channel.id);
        }
    }
    for category in guild
        .channels
        .iter()
        .filter(|c| c.kind == ChannelKind::Category)
    {
        if !categories
            .get(&category.id)
            .copied()
            .unwrap_or_else(|| visible(category))
        {
            hidden.insert(category.id);
        }
    }
}

/// Resolve the base once per guild. None means all channels remain visible.
fn visibility_check(guild: &Guild, me: u64) -> Option<impl Fn(&Channel) -> bool> {
    if guild.owner_id? == me {
        return None;
    }
    let roles = guild.my_roles.as_ref()?;
    let mut base = *guild.roles.get(&guild.id)?;
    for id in roles {
        base |= guild.roles.get(id)?;
    }
    if base & ADMINISTRATOR != 0 {
        return None;
    }
    let roles: HashSet<_> = roles.iter().copied().collect();
    Some(move |c: &Channel| {
        if c.kind.is_private() {
            return true;
        }
        let id = if c.kind == ChannelKind::Thread {
            let Some(parent) = c
                .parent_id
                .filter(|&id| guild.channels.iter().any(|p| p.id == id))
            else {
                return false;
            };
            parent
        } else {
            c.id
        };
        let Some(rules) = guild
            .overwrites
            .get(&id)
            .and_then(|rules| rules.0.as_deref())
        else {
            return true;
        };
        // Aggregate first so the order in the payload never decides a conflict.
        let mut everyone = (0, 0);
        let mut assigned = (0, 0);
        let mut member = (0, 0);
        for rule in rules {
            let target = match rule.kind {
                0 if rule.id == guild.id => &mut everyone,
                0 if roles.contains(&rule.id) => &mut assigned,
                1 if rule.id == me => &mut member,
                0 | 1 => continue,
                _ => return true,
            };
            target.0 |= rule.deny;
            target.1 |= rule.allow;
        }
        let mut permissions = base;
        for (deny, allow) in [everyone, assigned, member] {
            permissions = (permissions & !deny) | allow;
        }
        permissions & VIEW_CHANNEL != 0
    })
}

/// Permisos del usuario en el servidor, sin los de cada canal. `None` si
/// no se conocen sus roles (la interfaz es conservadora y no ofrece las
/// acciones que los necesitan). Dueño o administrador: todos.
pub fn guild_permissions(guild: &Guild, me: u64) -> Option<u64> {
    if guild.owner_id == Some(me) {
        return Some(ALL);
    }
    let roles = guild.my_roles.as_ref()?;
    let mut base = *guild.roles.get(&guild.id)?;
    for id in roles {
        base |= guild.roles.get(id)?;
    }
    Some(if base & ADMINISTRATOR != 0 { ALL } else { base })
}

/// Permisos del usuario en `channel` (o categoría): los del servidor con
/// las reglas del canal aplicadas (@everyone, roles y miembro, en ese
/// orden). `None` si algo no se conoce o las reglas no se pudieron leer.
pub fn channel_permissions(guild: &Guild, channel: u64, me: u64) -> Option<u64> {
    let base = guild_permissions(guild, me)?;
    if base == ALL {
        return Some(ALL);
    }
    let Some(rules) = guild.overwrites.get(&channel) else {
        return Some(base);
    };
    let rules = rules.0.as_deref()?;
    let roles: HashSet<_> = guild.my_roles.as_deref()?.iter().copied().collect();
    let mut everyone = (0, 0);
    let mut assigned = (0, 0);
    let mut member = (0, 0);
    for rule in rules {
        let target = match rule.kind {
            0 if rule.id == guild.id => &mut everyone,
            0 if roles.contains(&rule.id) => &mut assigned,
            1 if rule.id == me => &mut member,
            0 | 1 => continue,
            _ => return None,
        };
        target.0 |= rule.deny;
        target.1 |= rule.allow;
    }
    let mut permissions = base;
    for (deny, allow) in [everyone, assigned, member] {
        permissions = (permissions & !deny) | allow;
    }
    Some(permissions)
}

/// `needed` permitido en todo el servidor.
pub fn has_guild(guild: &Guild, me: u64, needed: u64) -> bool {
    guild_permissions(guild, me).is_some_and(|p| p & needed == needed)
}

/// `needed` permitido en el canal (con `VIEW_CHANNEL`: sin verlo no hay
/// nada que hacer en él).
pub fn has_channel(guild: &Guild, channel: u64, me: u64, needed: u64) -> bool {
    let needed = needed | VIEW_CHANNEL;
    channel_permissions(guild, channel, me).is_some_and(|p| p & needed == needed)
}

/// Lugar de alguien (o de un rol) en la jerarquía del servidor: el dueño
/// por encima de todos; después, el rol más alto. A igual posición manda
/// el más antiguo (id menor), y @everyone siempre queda al final.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    Everyone,
    Role(i32, Reverse<u64>),
    Owner,
}

/// Lugar de un rol. `None` si no existe.
pub fn role_rank(guild: &Guild, role: u64) -> Option<Rank> {
    let meta = guild.role_meta.get(&role)?;
    Some(if role == guild.id {
        Rank::Everyone
    } else {
        Rank::Role(meta.position, Reverse(role))
    })
}

/// Lugar de un miembro según sus roles. `None` si no se sabe quién es el
/// dueño o alguno de los roles es desconocido: nadie actúa a ciegas.
pub fn member_rank(guild: &Guild, user: u64, roles: &[u64]) -> Option<Rank> {
    if guild.owner_id? == user {
        return Some(Rank::Owner);
    }
    roles.iter().try_fold(Rank::Everyone, |top, &role| {
        Some(top.max(role_rank(guild, role)?))
    })
}

/// Lugar del usuario de la cuenta.
pub fn my_rank(guild: &Guild, me: u64) -> Option<Rank> {
    if guild.owner_id? == me {
        return Some(Rank::Owner);
    }
    member_rank(guild, me, guild.my_roles.as_deref()?)
}

/// El usuario está por encima de `target`. Nunca sobre uno mismo, sobre el
/// dueño ni sobre alguien de su mismo rango; ser administrador no cambia
/// la jerarquía.
pub fn outranks(guild: &Guild, me: u64, target: u64, target_roles: &[u64]) -> bool {
    me != target
        && my_rank(guild, me)
            .zip(member_rank(guild, target, target_roles))
            .is_some_and(|(mine, theirs)| mine > theirs)
}

/// Expulsar, banear o aislar (`needed`) a alguien: el permiso y estar por
/// encima. A un administrador no se le puede aislar.
pub fn can_moderate(
    guild: &Guild,
    me: u64,
    needed: u64,
    target: u64,
    target_roles: &[u64],
) -> bool {
    has_guild(guild, me, needed)
        && outranks(guild, me, target, target_roles)
        && (needed & MODERATE_MEMBERS == 0 || !is_admin(guild, target_roles))
}

/// Alguno de los roles (o @everyone) es de administrador.
fn is_admin(guild: &Guild, roles: &[u64]) -> bool {
    roles
        .iter()
        .chain([&guild.id])
        .filter_map(|r| guild.roles.get(r))
        .any(|p| p & ADMINISTRATOR != 0)
}

/// Editar, mover o borrar un rol: gestionar roles y que el rol quede por
/// debajo del más alto del usuario (el dueño, todos).
pub fn can_manage_role(guild: &Guild, me: u64, role: u64) -> bool {
    has_guild(guild, me, MANAGE_ROLES)
        && my_rank(guild, me)
            .zip(role_rank(guild, role))
            .is_some_and(|(mine, theirs)| mine > theirs)
}

/// Dar o quitar un rol a alguien: además, ni @everyone ni los que gestiona
/// una integración (bots, mejoras del servidor).
pub fn can_assign_role(guild: &Guild, me: u64, role: u64) -> bool {
    role != guild.id
        && guild.role_meta.get(&role).is_some_and(|m| !m.managed)
        && can_manage_role(guild, me, role)
}

/// Permisos que el usuario puede dar o quitar a un rol: los que tiene él
/// (dueño y administrador, todos).
pub fn grantable(guild: &Guild, me: u64) -> u64 {
    guild_permissions(guild, me).unwrap_or(0)
}

/// El dueño del servidor es el usuario (si se sabe).
pub fn is_owner(guild: &Guild, me: u64) -> bool {
    guild.owner_id == Some(me)
}

/// Se sabe quién es el dueño y no es el usuario: puede salir.
pub fn can_leave(guild: &Guild, me: u64) -> bool {
    guild.owner_id.is_some_and(|o| o != me)
}

#[cfg(test)]
mod tests {
    use crate::store::{Change, Store};
    use serde_json::{Value, json, value::to_raw_value};

    fn ready() -> Value {
        json!({
            "user": {"id":"1", "username":"ana"},
            "session_id":"s", "resume_gateway_url":"wss://x.invalid",
            "guilds":[{
                "id":"2", "properties":{"owner_id":"9"},
                "roles":[
                    {"id":"2", "permissions":"1024"},
                    {"id":"3", "permissions":"0"},
                    {"id":"4", "permissions":"0"},
                    {"id":"5", "permissions":"8"}
                ],
                "channels":[{"id":"10", "type":0, "permission_overwrites":[
                    {"id":"2", "type":0, "allow":"0", "deny":"1024"}
                ]}]
            }],
            "merged_members":[[{"user_id":"1", "roles":[]}]]
        })
    }

    fn load(payload: &Value) -> Store {
        let mut store = Store::new();
        store.apply_ready(&to_raw_value(payload).unwrap()).unwrap();
        store
    }

    fn dispatch(store: &mut Store, event: &str, data: Value) -> Option<Change> {
        store
            .apply_dispatch(event, &to_raw_value(&data).unwrap())
            .unwrap()
    }

    #[test]
    fn everyone_deny_hides() {
        let mut data = ready();
        assert!(!load(&data).channel_visible(10));
        data["guilds"][0]["channels"][0]["permission_overwrites"] = json!([]);
        assert!(load(&data).channel_visible(10));
    }

    #[test]
    fn role_allow_overrides_everyone_deny() {
        let mut data = ready();
        data["guilds"][0]["channels"][0]["permission_overwrites"] = json!([
            {"id":"3", "type":0, "allow":"1024", "deny":"0"},
            {"id":"4", "type":0, "allow":"0", "deny":"1024"},
            {"id":"2", "type":0, "allow":"0", "deny":"1024"}
        ]);
        data["merged_members"][0][0]["roles"] = json!(["4"]);
        assert!(!load(&data).channel_visible(10));
        data["merged_members"][0][0]["roles"] = json!(["3", "4"]);
        assert!(load(&data).channel_visible(10));
    }

    #[test]
    fn member_deny_beats_role_allow() {
        let mut data = ready();
        data["merged_members"][0][0]["roles"] = json!(["3"]);
        data["guilds"][0]["channels"][0]["permission_overwrites"] = json!([
            {"id":"1", "type":1, "allow":"0", "deny":"1024"},
            {"id":"3", "type":0, "allow":"1024", "deny":"0"}
        ]);
        assert!(!load(&data).channel_visible(10));
        data["guilds"][0]["channels"][0]["permission_overwrites"][0]["id"] = json!("8");
        assert!(load(&data).channel_visible(10));
    }

    #[test]
    fn admin_sees_all() {
        let mut data = ready();
        data["merged_members"][0][0]["roles"] = json!(["5"]);
        assert!(load(&data).channel_visible(10));
        data["guilds"][0]["roles"][3]["permissions"] = json!("0");
        assert!(!load(&data).channel_visible(10));
    }

    #[test]
    fn owner_sees_all() {
        let mut data = ready();
        data["guilds"][0]["properties"]["owner_id"] = json!("1");
        assert!(load(&data).channel_visible(10));
        data["guilds"][0]["properties"]["owner_id"] = json!("9");
        assert!(!load(&data).channel_visible(10));
    }

    #[test]
    fn unknown_member_roles_visible() {
        let mut data = ready();
        data.as_object_mut().unwrap().remove("merged_members");
        let mut store = load(&data);
        assert!(store.channel_visible(10));
        assert_eq!(
            dispatch(
                &mut store,
                "GUILD_MEMBER_UPDATE",
                json!({"guild_id":"2","user":{"id":"8"},"roles":[]})
            ),
            None
        );
        assert!(store.channel_visible(10));
        assert_eq!(
            dispatch(
                &mut store,
                "GUILD_MEMBER_UPDATE",
                json!({"guild_id":"2","user":{"id":"1"},"roles":[]})
            ),
            Some(Change::Channels(2))
        );
        assert!(!store.channel_visible(10));
    }

    #[test]
    fn dm_always_visible() {
        let mut data = ready();
        data["private_channels"] = json!([{"id":"11","type":1}, {"id":"12","type":3}]);
        let store = load(&data);
        assert_eq!(store.dms().len(), 2);
        assert!(store.channel_visible(11));
        assert!(store.channel_visible(12));
        assert!(!store.channel_visible(10));
    }

    #[test]
    fn merged_members_keep_guild_indexes_and_match_only_me() {
        let mut data = ready();
        let mut guild = data["guilds"][0].take();
        guild["roles"][0]["permissions"] = json!("0");
        guild["roles"][1]["permissions"] = json!("9223372036854776832");
        guild["channels"][0]["permission_overwrites"] = json!([]);
        data["guilds"] = json!([{"id":"bad"}, guild]);
        data["merged_members"] = json!([
            [{"user_id":"1","roles":["3"]}],
            [null, {"user_id":"8","roles":["3"]}, {"user_id":"1","roles":[]}]
        ]);
        let mut store = load(&data);
        assert!(!store.channel_visible(10));
        dispatch(
            &mut store,
            "GUILD_MEMBER_UPDATE",
            json!({"guild_id":2,"user":{"id":1},"roles":[3]}),
        );
        assert!(store.channel_visible(10));
    }

    #[test]
    fn missing_overwrites_does_not_inherit_category() {
        let mut data = ready();
        data["guilds"][0]["channels"][0]["type"] = json!(4);
        data["guilds"][0]["channels"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":11,"type":0,"parent_id":10}));
        let mut store = load(&data);
        assert!(store.channel_visible(11));
        assert!(store.channel_visible(10));
        let guild = &store.guilds()[0];
        for channel in &guild.channels {
            assert!(super::can_view(guild, channel, store.me().id));
        }

        // Even without a base grant, missing and explicitly empty lists differ.
        dispatch(
            &mut store,
            "GUILD_ROLE_UPDATE",
            json!({
                "guild_id":2, "role":{"id":2,"permissions":0}
            }),
        );
        assert!(store.channel_visible(11));
        dispatch(
            &mut store,
            "CHANNEL_UPDATE",
            json!({
                "id":11,"guild_id":2,"type":0,"parent_id":10,"permission_overwrites":[]
            }),
        );
        assert!(!store.channel_visible(11));
        assert!(!store.channel_visible(10));
        dispatch(
            &mut store,
            "CHANNEL_UPDATE",
            json!({
                "id":11,"guild_id":2,"type":0,"parent_id":10
            }),
        );
        // An update without the field keeps the rules it already had.
        assert!(!store.channel_visible(11));
        assert!(!store.channel_visible(10));
    }

    #[test]
    fn unknown_thread_parent_is_hidden_only_with_a_role_snapshot() {
        let mut data = ready();
        data["guilds"][0]["threads"] = json!([{"id":12,"type":11,"parent_id":11}]);
        let mut store = load(&data);
        assert!(!store.channel_visible(12));
        assert!(store.visible_threads_of(11).next().is_none());
        dispatch(
            &mut store,
            "CHANNEL_CREATE",
            json!({"guild_id":2,"id":11,"type":0,"permission_overwrites":[]}),
        );
        assert!(store.channel_visible(12));

        data.as_object_mut().unwrap().remove("merged_members");
        assert!(load(&data).channel_visible(12));
    }

    #[test]
    fn thread_and_category_follow_channel_permissions() {
        let mut data = ready();
        data["guilds"][0]["channels"][0]["type"] = json!(4);
        data["guilds"][0]["channels"].as_array_mut().unwrap().push(
            json!({"id":11,"type":0,"parent_id":10,"permission_overwrites":[
                {"id":2,"type":0,"allow":0,"deny":1024}
            ]}),
        );
        data["guilds"][0]["threads"] = json!([{"id":12,"type":11,"parent_id":11}]);
        let mut store = load(&data);
        for id in [10, 11, 12] {
            assert!(!store.channel_visible(id));
        }
        dispatch(
            &mut store,
            "CHANNEL_UPDATE",
            json!({
                "guild_id":2,"id":11,"type":0,"parent_id":10,"permission_overwrites":[]
            }),
        );
        for id in [10, 11, 12] {
            assert!(store.channel_visible(id));
        }
        dispatch(
            &mut store,
            "CHANNEL_DELETE",
            json!({"guild_id":2,"id":11,"type":0}),
        );
        assert!(store.channel_visible(12));
        assert!(!store.channel_visible(10));
    }

    #[test]
    fn visibility_tracks_category_children_and_guild_replacement() {
        let mut data = ready();
        data["guilds"][0]["channels"][0]["type"] = json!(4);
        data["guilds"].as_array_mut().unwrap().push(json!({
            "id":6,"owner_id":9,"roles":[{"id":6,"permissions":0}],
            "members":[{"user_id":1,"roles":[]}],
            "channels":[{"id":60,"type":0,"permission_overwrites":[]}]
        }));
        let mut store = load(&data);
        assert!(!store.channel_visible(10));
        assert!(!store.channel_visible(60));
        dispatch(
            &mut store,
            "CHANNEL_CREATE",
            json!({
                "guild_id":2,"id":11,"type":0,"parent_id":10,"permission_overwrites":[]
            }),
        );
        dispatch(
            &mut store,
            "CHANNEL_CREATE",
            json!({
                "guild_id":2,"id":12,"type":0,"parent_id":10,"permission_overwrites":[
                    {"id":2,"type":0,"allow":0,"deny":1024}
                ]
            }),
        );
        assert!(store.channel_visible(10));
        assert!(!store.channel_visible(12));
        dispatch(
            &mut store,
            "CHANNEL_DELETE",
            json!({"guild_id":2,"id":11,"type":0}),
        );
        assert!(!store.channel_visible(10));
        dispatch(&mut store, "GUILD_CREATE", json!({"id":2,"channels":[]}));
        assert!(store.channel_visible(10));
        assert!(store.channel_visible(12));
        assert!(!store.channel_visible(60));
        data["guilds"].as_array_mut().unwrap().pop();
        store.apply_ready(&to_raw_value(&data).unwrap()).unwrap();
        assert!(!store.channel_visible(10));
        assert!(store.channel_visible(60));
        dispatch(&mut store, "GUILD_DELETE", json!({"id":2}));
        assert!(store.channel_visible(10));
    }

    #[test]
    fn guild_role_and_member_events_refresh_visibility() {
        let mut data = ready();
        let mut guild = data["guilds"][0].take();
        data["guilds"] = json!([]);
        let mut store = load(&data);
        guild["owner_id"] = json!("9");
        guild["members"] = json!([{"user":{"id":"1"},"roles":["3"]}]);
        dispatch(&mut store, "GUILD_CREATE", guild);
        assert!(!store.channel_visible(10));
        dispatch(
            &mut store,
            "GUILD_ROLE_UPDATE",
            json!({"guild_id":"2","role":{"id":"3","permissions":"8"}}),
        );
        assert!(store.channel_visible(10));
        dispatch(
            &mut store,
            "GUILD_ROLE_DELETE",
            json!({"guild_id":"2","role_id":"3"}),
        );
        assert!(!store.channel_visible(10));
        dispatch(&mut store, "GUILD_UPDATE", json!({"id":"2","owner_id":"1"}));
        assert!(store.channel_visible(10));
        dispatch(&mut store, "GUILD_UPDATE", json!({"id":"2","owner_id":"9"}));
        assert!(!store.channel_visible(10));
    }

    #[test]
    fn incomplete_permissions_keep_channels_visible() {
        let mut data = ready();
        assert!(!load(&data).channel_visible(10));
        for invalid in [
            json!("bad"),
            json!([null]),
            json!([{"id":2,"permissions":"18446744073709551616"}]),
        ] {
            let mut broken = data.clone();
            broken["guilds"][0]["roles"] = invalid.clone();
            assert!(load(&broken).channel_visible(10));
            broken = data.clone();
            broken["guilds"][0]["channels"][0]["permission_overwrites"] = invalid;
            let store = load(&broken);
            assert_eq!(store.guilds()[0].channels.len(), 1);
            assert!(store.channel_visible(10));
        }
        data["merged_members"][0][0]["roles"] = json!(["404"]);
        assert!(load(&data).channel_visible(10));
        data["merged_members"][0][0]["roles"] = json!(["bad"]);
        assert!(load(&data).channel_visible(10));
    }

    #[test]
    fn invalid_threads_do_not_discard_guild_channels() {
        let mut data = ready();
        data["guilds"][0]["threads"] = json!("bad");
        let store = load(&data);
        assert_eq!(store.guilds().len(), 1);
        assert!(!store.channel_visible(10));
    }

    #[test]
    fn null_updates_invalidate_stale_denials() {
        for (kind, event) in [
            ("GUILD_UPDATE", json!({"id":2,"roles":null})),
            (
                "GUILD_UPDATE",
                json!({"id":2,"properties":{"owner_id":null}}),
            ),
            (
                "CHANNEL_UPDATE",
                json!({"id":10,"guild_id":2,"type":0,"permission_overwrites":null}),
            ),
        ] {
            let mut store = load(&ready());
            assert!(!store.channel_visible(10));
            dispatch(&mut store, kind, event);
            assert!(store.channel_visible(10), "{kind}");
        }
    }

    #[test]
    fn permission_lists_have_hard_limits() {
        let mut data = ready();
        let roles: Vec<_> = (2..=251)
            .map(|id| json!({"id":id, "permissions":"1024"}))
            .collect();
        let rules: Vec<_> = (2..=101)
            .map(|id| json!({"id":id,"type":0,"allow":"0","deny":"1024"}))
            .collect();
        data["guilds"][0]["roles"] = json!(roles);
        data["guilds"][0]["channels"][0]["permission_overwrites"] = json!(rules);
        assert!(!load(&data).channel_visible(10));
        data["guilds"][0]["roles"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":252, "permissions":"0"}));
        assert!(load(&data).channel_visible(10));
        data["guilds"][0]["roles"] = json!(roles);
        data["guilds"][0]["channels"][0]["permission_overwrites"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":102,"type":0,"allow":"0","deny":"0"}));
        assert!(load(&data).channel_visible(10));
    }

    #[test]
    fn management_permissions_follow_roles_and_overwrites() {
        use super::{
            CREATE_INSTANT_INVITE, MANAGE_CHANNELS, MANAGE_GUILD, can_leave, channel_permissions,
            guild_permissions, has_channel, has_guild, is_owner,
        };
        let mut data = ready();
        // Rol 3: gestionar canales; el canal 10 lo quita a @everyone y
        // un canal 11 lo quita al rol 3.
        data["guilds"][0]["roles"][0]["permissions"] = json!("1025");
        data["guilds"][0]["roles"][1]["permissions"] = json!("16");
        data["guilds"][0]["channels"] = json!([
            {"id":"10", "type":0, "permission_overwrites":[]},
            {"id":"11", "type":4, "permission_overwrites":[
                {"id":"3", "type":0, "allow":"0", "deny":"16"}
            ]},
            {"id":"12", "type":0, "permission_overwrites":[
                {"id":"1", "type":1, "allow":"32", "deny":"1"}
            ]}
        ]);
        data["merged_members"][0][0]["roles"] = json!(["3"]);
        let s = load(&data);
        let g = &s.guilds()[0];
        assert_eq!(guild_permissions(g, 1), Some(1025 | 16));
        assert!(has_guild(g, 1, MANAGE_CHANNELS));
        assert!(!has_guild(g, 1, MANAGE_GUILD));
        assert!(has_channel(
            g,
            10,
            1,
            MANAGE_CHANNELS | CREATE_INSTANT_INVITE
        ));
        assert!(!has_channel(g, 11, 1, MANAGE_CHANNELS));
        // Regla del propio miembro: sin invitar, con gestionar servidor.
        assert_eq!(channel_permissions(g, 12, 1), Some((1025 | 16 | 32) & !1));
        assert!(!has_channel(g, 12, 1, CREATE_INSTANT_INVITE));
        assert!(can_leave(g, 1));
        assert!(!is_owner(g, 1));

        // Administrador: todo, también donde las reglas lo quitan.
        data["merged_members"][0][0]["roles"] = json!(["5"]);
        let s = load(&data);
        let g = &s.guilds()[0];
        assert!(has_guild(g, 1, MANAGE_GUILD));
        assert!(has_channel(g, 11, 1, MANAGE_CHANNELS));

        // Dueño: todo y no puede salir.
        data["guilds"][0]["properties"]["owner_id"] = json!("1");
        let s = load(&data);
        let g = &s.guilds()[0];
        assert!(has_guild(g, 1, MANAGE_GUILD | MANAGE_CHANNELS));
        assert!(is_owner(g, 1));
        assert!(!can_leave(g, 1));
    }

    /// Yo (1) con los roles dados; dueño 9. Roles: 3 moderador (pos 5, con
    /// expulsar, aislar y roles), 4 medio (pos 3), 5 administrador (pos 4),
    /// 6 igual que el 3 en posición (más nuevo), 7 de un bot (pos 1).
    fn ranked(my_roles: &Value) -> Store {
        let mut data = ready();
        data["guilds"][0]["roles"] = json!([
            {"id":"2", "permissions":"1024", "position":0},
            {"id":"3", "permissions": (super::KICK_MEMBERS | super::MODERATE_MEMBERS
                | super::MANAGE_ROLES).to_string(), "position":5},
            {"id":"4", "permissions":"0", "position":3},
            {"id":"5", "permissions":"8", "position":4},
            {"id":"6", "permissions":"0", "position":5},
            {"id":"7", "permissions":"0", "position":1, "managed":true}
        ]);
        data["merged_members"][0][0]["roles"] = my_roles.clone();
        load(&data)
    }

    #[test]
    fn hierarchy_decides_who_can_act_on_whom() {
        use super::{BAN_MEMBERS, KICK_MEMBERS, MODERATE_MEMBERS, can_moderate, outranks};
        let s = ranked(&json!(["3"]));
        let g = &s.guilds()[0];
        // Por debajo: sin roles, medio y, a igual posición, el más nuevo.
        for roles in [&[][..], &[4], &[7], &[6]] {
            assert!(can_moderate(g, 1, KICK_MEMBERS, 8, roles), "{roles:?}");
        }
        // Mismo rol, uno mismo, el dueño y un rol desconocido: no.
        assert!(!can_moderate(g, 1, KICK_MEMBERS, 8, &[3]));
        assert!(!can_moderate(g, 1, KICK_MEMBERS, 1, &[]));
        assert!(!can_moderate(g, 1, KICK_MEMBERS, 9, &[]));
        assert!(!can_moderate(g, 1, KICK_MEMBERS, 8, &[404]));
        // Sin el permiso, la jerarquía no basta.
        assert!(outranks(g, 1, 8, &[4]));
        assert!(!can_moderate(g, 1, BAN_MEMBERS, 8, &[4]));
        // Un administrador por debajo se puede expulsar, pero no aislar.
        assert!(can_moderate(g, 1, KICK_MEMBERS, 8, &[5]));
        assert!(!can_moderate(g, 1, MODERATE_MEMBERS, 8, &[5]));
        assert!(can_moderate(g, 1, MODERATE_MEMBERS, 8, &[4]));

        // A igual posición, el más nuevo no actúa sobre el más antiguo.
        let s = ranked(&json!(["6", "5"]));
        assert!(!can_moderate(&s.guilds()[0], 1, KICK_MEMBERS, 8, &[3]));
        // Administrador: tiene el permiso, pero sigue la jerarquía.
        let s = ranked(&json!(["5"]));
        let g = &s.guilds()[0];
        assert!(can_moderate(g, 1, BAN_MEMBERS, 8, &[4]));
        assert!(!can_moderate(g, 1, BAN_MEMBERS, 8, &[3]));
        assert!(!can_moderate(g, 1, BAN_MEMBERS, 9, &[]));
        // Con los roles propios sin conocer, nada.
        let mut data = ready();
        data.as_object_mut().unwrap().remove("merged_members");
        let s = load(&data);
        assert!(!outranks(&s.guilds()[0], 1, 8, &[]));
    }

    #[test]
    fn only_lower_roles_are_managed_and_bot_roles_never_assigned() {
        use super::{
            BAN_MEMBERS, KICK_MEMBERS, can_assign_role, can_manage_role, can_moderate, grantable,
        };
        let s = ranked(&json!(["3"]));
        let g = &s.guilds()[0];
        let managed: Vec<u64> = (2..=8).filter(|&r| can_manage_role(g, 1, r)).collect();
        assert_eq!(managed, [2, 4, 5, 6, 7]);
        let assigned: Vec<u64> = (2..=8).filter(|&r| can_assign_role(g, 1, r)).collect();
        assert_eq!(assigned, [4, 5, 6]);
        assert_ne!(grantable(g, 1) & KICK_MEMBERS, 0);
        assert_eq!(grantable(g, 1) & BAN_MEMBERS, 0);
        // Rol más alto sin «gestionar roles»: ninguno.
        let s = ranked(&json!(["6"]));
        assert!((2..=8).all(|r| !can_manage_role(&s.guilds()[0], 1, r)));

        // El dueño, todos y sobre cualquiera.
        let mut data = ready();
        data["guilds"][0]["properties"]["owner_id"] = json!("1");
        let s = load(&data);
        let g = &s.guilds()[0];
        assert!((2..=5).all(|r| can_manage_role(g, 1, r)));
        assert!(can_moderate(g, 1, BAN_MEMBERS, 8, &[5]));
        assert_eq!(grantable(g, 1), u64::MAX);
    }

    #[test]
    fn unknown_roles_allow_nothing() {
        use super::{MANAGE_CHANNELS, can_leave, guild_permissions, has_channel, has_guild};
        let mut data = ready();
        data.as_object_mut().unwrap().remove("merged_members");
        let s = load(&data);
        let g = &s.guilds()[0];
        assert_eq!(guild_permissions(g, 1), None);
        assert!(!has_guild(g, 1, MANAGE_CHANNELS));
        assert!(!has_channel(g, 10, 1, 0));
        // El dueño sí se conoce: se puede salir.
        assert!(can_leave(g, 1));
        // Sin dueño conocido tampoco se ofrece salir.
        data["guilds"][0]["properties"] = json!({});
        let s = load(&data);
        assert!(!can_leave(&s.guilds()[0], 1));
    }
}
