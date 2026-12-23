//! Lista de miembros de un canal de servidor, como la del cliente web:
//! Discord la manda por tramos (GUILD_MEMBER_LIST_UPDATE) tras suscribirse
//! al canal con op 37 (`channels: {id: [[0, 99], …]}`). Solo se guarda la
//! lista del canal abierto: al cambiar de canal o de servidor se tira.
//!
//! Forma real (leída el 2026-12-18 con una cuenta de usuario): `id`,
//! `guild_id`, `member_count`, `online_count`, `groups: [{id, count}]` y
//! `ops: [{op: SYNC|INSERT|UPDATE|DELETE|INVALIDATE, range|index,
//! items|item}]`; cada elemento es `{group: {id, count}}` o
//! `{member: {user, nick, roles, presence: {status, activities}}}`.

use compact_str::CompactString;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::model::snowflake;
use crate::model::{MAX_ROLES, PermissionList, Sf, User};
use crate::rich::{Presence, RawActivity, Riches, clip, platforms, riches};
use crate::store::capped;

/// Filas guardadas como mucho (grupos incluidos). Discord manda tramos de
/// 100; más allá de esto la lista se corta.
pub const MAX_ROWS: usize = 1000;
/// Tramos pedidos a la vez (el cliente web pide como mucho tres).
pub const MAX_RANGES: usize = 3;
/// Tamaño de cada tramo.
pub const RANGE: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Online,
    Offline,
    Role(u64),
}

impl Group {
    fn parse(id: &str) -> Option<Self> {
        match id {
            "online" => Some(Self::Online),
            "offline" => Some(Self::Offline),
            _ => id.parse().ok().map(Self::Role),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListMember {
    pub id: u64,
    /// Apodo, nombre global o nombre de usuario.
    pub name: CompactString,
    pub username: CompactString,
    /// Hash del avatar o referencia al propio del servidor
    /// ([`crate::cdn::member_image_ref`]).
    pub avatar: Option<CompactString>,
    /// "online" | "idle" | "dnd" | "offline"
    pub status: &'static str,
    /// Estado personalizado o actividad, en una línea ("" si no hay).
    pub activity: CompactString,
    /// Juego, música o directo con su detalle, para la tarjeta.
    pub rich: Riches,
    /// Aparatos desde los que está (`rich::DESKTOP`…).
    pub platform: u8,
    /// Color del rol más alto con color (0xRRGGBB), si tiene.
    pub color: Option<u32>,
    pub bot: bool,
    /// Solo mientras la fila esté en memoria. Ningún rol y roles desconocidos difieren.
    pub roles: Option<std::sync::Arc<[u64]>>,
}

impl crate::model::Guild {
    /// La cuenta propia puede quedar fuera del tramo visible.
    pub fn my_role_ids(&self) -> Option<&[u64]> {
        self.my_roles.as_deref()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Group {
        group: Group,
        count: u32,
    },
    Member(Box<ListMember>),
    /// Fila que Discord aún no mandó (o invalidó).
    Loading,
}

/// La lista de un canal: filas en el orden de Discord.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemberList {
    pub guild: u64,
    pub channel: u64,
    /// Id de la lista de Discord ("everyone" o un hash de permisos).
    id: Option<CompactString>,
    pub rows: Vec<Row>,
    pub member_count: u32,
    pub online_count: u32,
    /// Sube con cada cambio aplicado.
    pub version: u64,
}

// ------------------------------------------------------------- formato

#[derive(Deserialize)]
struct Update<'a> {
    #[serde(deserialize_with = "snowflake::deserialize")]
    guild_id: u64,
    #[serde(default)]
    id: Option<CompactString>,
    #[serde(default)]
    member_count: Option<u32>,
    #[serde(default)]
    online_count: Option<u32>,
    #[serde(default, deserialize_with = "capped::<_, _, MAX_ROWS>")]
    groups: Vec<RawGroup>,
    #[serde(default, borrow, deserialize_with = "capped::<_, _, { MAX_ROWS + 1 }>")]
    ops: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct RawGroup {
    id: CompactString,
    #[serde(default)]
    count: u32,
}

#[derive(Deserialize)]
struct RawOp<'a> {
    op: CompactString,
    #[serde(default)]
    range: Option<[u32; 2]>,
    #[serde(default)]
    index: Option<u32>,
    #[serde(default, borrow, deserialize_with = "capped::<_, _, MAX_ROWS>")]
    items: Vec<&'a RawValue>,
    #[serde(default, borrow)]
    item: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct RawItem {
    #[serde(default)]
    group: Option<RawGroup>,
    #[serde(default)]
    member: Option<RawMember>,
}

#[derive(Deserialize)]
struct RawMember {
    user: MemberUser,
    #[serde(default, deserialize_with = "crate::model::optional_name")]
    nick: Option<CompactString>,
    /// Avatar propio de este servidor.
    #[serde(default, deserialize_with = "crate::model::optional_hash")]
    avatar: Option<CompactString>,
    #[serde(default)]
    roles: Option<PermissionList<Sf, MAX_ROLES>>,
    #[serde(default)]
    presence: Option<RawPresence>,
}

#[derive(Deserialize)]
struct MemberUser {
    #[serde(flatten)]
    user: User,
    #[serde(default)]
    bot: bool,
}

#[derive(Deserialize)]
pub(crate) struct RawPresence {
    #[serde(default)]
    status: Option<CompactString>,
    #[serde(default, deserialize_with = "capped::<_, _, 64>")]
    activities: Vec<RawActivity>,
    #[serde(default)]
    client_status: serde_json::Value,
}

/// "online" | "idle" | "dnd" | "offline" (invisible y desconocido cuentan
/// como desconectado, como en Discord).
pub fn status_name(s: Option<&str>) -> &'static str {
    match s {
        Some("online") => "online",
        Some("idle") => "idle",
        Some("dnd") => "dnd",
        _ => "offline",
    }
}

/// Una línea para la actividad: el estado personalizado si lo hay; si
/// no, la primera actividad («Jugando a …», «Escuchando …»).
fn activity_line(acts: &[RawActivity]) -> CompactString {
    if let Some(c) = acts.iter().find(|a| a.kind == 4) {
        let emoji = c
            .emoji
            .as_ref()
            .filter(|e| e.id.as_ref().is_none_or(serde_json::Value::is_null))
            .and_then(|e| e.name.as_deref())
            .unwrap_or("");
        let text = c.state.as_deref().unwrap_or("");
        let line = match (emoji.is_empty(), text.is_empty()) {
            (false, false) => format!("{emoji} {text}"),
            (false, true) => emoji.to_owned(),
            (true, _) => text.to_owned(),
        };
        if !line.trim().is_empty() {
            return clip(&line);
        }
    }
    main_activity(acts)
        .map(|a| headline(a.kind, a.name.as_deref().unwrap_or("")))
        .unwrap_or_default()
}

/// La primera actividad que no es el estado personalizado.
fn main_activity(acts: &[RawActivity]) -> Option<&RawActivity> {
    acts.iter().find(|a| a.kind != 4 && a.name.is_some())
}

/// «Jugando a …», «Escuchando …».
pub fn headline(kind: u8, name: &str) -> CompactString {
    clip(&match kind {
        0 => tf!("Jugando a {}", name),
        1 => tf!("En directo: {}", name),
        2 => tf!("Escuchando {}", name),
        3 => tf!("Viendo {}", name),
        5 => tf!("Compitiendo en {}", name),
        _ => name.to_owned(),
    })
}

/// Estado, actividades y aparatos de una presencia (PRESENCE_UPDATE o de la
/// lista).
pub(crate) fn presence_of(p: Option<&RawPresence>) -> Presence {
    match p {
        Some(p) => Presence {
            status: status_name(p.status.as_deref()),
            platform: platforms(&p.client_status),
            line: activity_line(&p.activities),
            rich: riches(&p.activities),
        },
        None => Presence {
            status: "offline",
            platform: 0,
            line: CompactString::default(),
            rich: None,
        },
    }
}

fn parse_item(raw: &RawValue, guild: u64, color_of: &dyn Fn(&[u64]) -> Option<u32>) -> Row {
    let Ok(item) = serde_json::from_str::<RawItem>(raw.get()) else {
        return Row::Loading;
    };
    if let Some(g) = item.group {
        return match Group::parse(&g.id) {
            Some(group) => Row::Group {
                group,
                count: g.count,
            },
            None => Row::Loading,
        };
    }
    let Some(m) = item.member else {
        return Row::Loading;
    };
    let bot = m.user.bot;
    let user = m.user.user;
    let roles = m
        .roles
        .and_then(|list| list.0)
        .filter(|ids| ids.iter().all(|id| id.0 != 0))
        .map(|ids| ids.iter().map(|id| id.0).collect::<std::sync::Arc<[_]>>());
    let p = presence_of(m.presence.as_ref());
    let name = m
        .nick
        .filter(|n| crate::text::visible(n))
        .unwrap_or_else(|| CompactString::from(user.display_name()));
    Row::Member(Box::new(ListMember {
        id: user.id,
        name,
        username: user.username,
        avatar: m
            .avatar
            .filter(|h| !h.is_empty())
            .map(|h| crate::cdn::member_image_ref(guild, &h))
            .or(user.avatar),
        status: p.status,
        activity: p.line,
        rich: p.rich,
        platform: p.platform,
        color: color_of(roles.as_deref().unwrap_or_default()),
        roles,
        bot,
    }))
}

impl MemberList {
    pub fn new(guild: u64, channel: u64) -> Self {
        Self {
            guild,
            channel,
            ..Self::default()
        }
    }

    fn set(&mut self, index: usize, row: Row) {
        if index >= MAX_ROWS {
            return;
        }
        if index >= self.rows.len() {
            self.rows.resize(index + 1, Row::Loading);
        }
        self.rows[index] = row;
    }

    /// Aplica un GUILD_MEMBER_LIST_UPDATE. `color_of` da el color de un
    /// miembro según sus roles. `false`: no era de esta lista o no cambió.
    pub fn apply(&mut self, data: &RawValue, color_of: &dyn Fn(&[u64]) -> Option<u32>) -> bool {
        let Ok(u) = serde_json::from_str::<Update>(data.get()) else {
            return false;
        };
        // Un lote parcial de INSERT/DELETE desplazaría los índices siguientes.
        if u.guild_id != self.guild || u.ops.len() > MAX_ROWS {
            return false;
        }
        let guild = self.guild;
        let ops: Vec<RawOp> = u
            .ops
            .iter()
            .filter_map(|o| serde_json::from_str(o.get()).ok())
            .collect();
        let has_sync = ops.iter().any(|o| o.op == "SYNC");
        match (&self.id, &u.id) {
            (Some(mine), Some(theirs)) if mine != theirs => {
                // Otra lista del mismo servidor (otro canal con otros
                // permisos): solo un SYNC nuevo la sustituye.
                if !has_sync {
                    return false;
                }
                self.rows.clear();
                self.id = u.id.clone();
            }
            (None, Some(_)) => self.id = u.id.clone(),
            _ => {}
        }
        if let Some(c) = u.member_count {
            self.member_count = c;
        }
        if let Some(c) = u.online_count {
            self.online_count = c;
        }
        for op in ops {
            match op.op.as_str() {
                "SYNC" => {
                    let Some([start, end]) = op.range else {
                        continue;
                    };
                    let range = start as usize..=(end as usize).min(MAX_ROWS - 1);
                    for (i, index) in range.enumerate() {
                        if let Some(raw) = op.items.get(i) {
                            self.set(index, parse_item(raw, guild, color_of));
                        } else if let Some(row) = self.rows.get_mut(index) {
                            *row = Row::Loading;
                        } else {
                            break;
                        }
                    }
                }
                "INSERT" => {
                    let (Some(i), Some(item)) = (op.index, op.item) else {
                        continue;
                    };
                    let i = i as usize;
                    if i >= MAX_ROWS {
                        continue;
                    }
                    if i > self.rows.len() {
                        self.rows.resize(i, Row::Loading);
                    }
                    self.rows.insert(i, parse_item(item, guild, color_of));
                    self.rows.truncate(MAX_ROWS);
                }
                "UPDATE" => {
                    if let (Some(i), Some(item)) = (op.index, op.item) {
                        self.set(i as usize, parse_item(item, guild, color_of));
                    }
                }
                "DELETE" => {
                    if let Some(i) = op.index.map(|i| i as usize)
                        && i < self.rows.len()
                    {
                        self.rows.remove(i);
                    }
                }
                "INVALIDATE" => {
                    if let Some([a, b]) = op.range {
                        let end = (b as usize).saturating_add(1).min(self.rows.len());
                        for r in self.rows.iter_mut().take(end).skip(a as usize) {
                            *r = Row::Loading;
                        }
                    }
                }
                _ => {}
            }
        }
        // Las filas de los grupos: cada grupo con miembros ocupa su
        // cabecera y sus miembros. Lo que sobre por detrás ya no existe.
        let total: u32 = u
            .groups
            .iter()
            .filter(|g| g.count > 0)
            .map(|g| g.count.saturating_add(1))
            .fold(0, u32::saturating_add);
        if !u.groups.is_empty() {
            self.rows.truncate((total as usize).min(MAX_ROWS));
        }
        while matches!(self.rows.last(), Some(Row::Loading)) {
            self.rows.pop();
        }
        self.version = self.version.wrapping_add(1);
        true
    }
}

/// Tramos a pedir para ver la fila `index`: siempre el primero (como el
/// cliente web), el de `index` y, pasada su mitad, el siguiente, sin
/// repetir, como mucho
/// [`MAX_RANGES`] y sin pasar de [`MAX_ROWS`].
pub fn ranges_for(index: u32) -> Vec<[u32; 2]> {
    let mut out = vec![[0, RANGE - 1]];
    if index as usize >= MAX_ROWS {
        return out;
    }
    let k = index / RANGE;
    let next = if index % RANGE >= RANGE / 2 { k + 1 } else { k };
    for n in [k, next] {
        let r = [n * RANGE, n * RANGE + RANGE - 1];
        if n > 0 && (r[0] as usize) < MAX_ROWS && !out.contains(&r) && out.len() < MAX_RANGES {
            out.push(r);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw(v: serde_json::Value) -> Box<RawValue> {
        serde_json::value::to_raw_value(&v).unwrap()
    }

    fn member(id: u64, name: &str, status: &str) -> serde_json::Value {
        json!({"member": {
            "user": {"id": id.to_string(), "username": name, "global_name": null, "avatar": null},
            "nick": null, "roles": ["9"],
            "presence": {"status": status, "activities": [], "user": {"id": id.to_string()}}
        }})
    }

    fn no_color(_: &[u64]) -> Option<u32> {
        None
    }

    fn names(l: &MemberList) -> Vec<String> {
        l.rows
            .iter()
            .map(|r| match r {
                Row::Group { group, count } => format!("{group:?}:{count}"),
                Row::Member(m) => m.name.to_string(),
                Row::Loading => "…".into(),
            })
            .collect()
    }

    fn sync() -> Box<RawValue> {
        raw(json!({
            "guild_id": "1", "id": "everyone", "member_count": 5, "online_count": 2,
            "groups": [{"id": "9", "count": 1}, {"id": "online", "count": 1}],
            "ops": [{"op": "SYNC", "range": [0, 99], "items": [
                {"group": {"id": "9", "count": 1}},
                member(10, "ana", "online"),
                {"group": {"id": "online", "count": 1}},
                member(11, "bea", "idle"),
            ]}]
        }))
    }

    #[test]
    fn sync_builds_groups_and_members() {
        let mut l = MemberList::new(1, 2);
        let color = |roles: &[u64]| roles.contains(&9).then_some(0xff0000);
        assert!(l.apply(&sync(), &color));
        assert_eq!(names(&l), ["Role(9):1", "ana", "Online:1", "bea"]);
        let Row::Member(m) = &l.rows[3] else { panic!() };
        assert_eq!((m.status, m.color), ("idle", Some(0xff0000)));
        assert_eq!(m.roles.as_deref(), Some([9u64].as_slice()));
        assert_eq!((l.member_count, l.online_count), (5, 2));
        // Otro servidor: se ignora.
        let other = raw(json!({"guild_id": "7", "ops": []}));
        assert!(!l.apply(&other, &no_color));
    }

    #[test]
    fn insert_update_delete_invalidate() {
        let mut l = MemberList::new(1, 2);
        l.apply(&sync(), &no_color);
        let ops = raw(json!({
            "guild_id": "1", "id": "everyone",
            "groups": [{"id": "9", "count": 1}, {"id": "online", "count": 2}],
            "ops": [
                {"op": "INSERT", "index": 3, "item": member(12, "cris", "dnd")},
                {"op": "UPDATE", "index": 1, "item": member(10, "ana2", "online")},
            ]
        }));
        assert!(l.apply(&ops, &no_color));
        assert_eq!(names(&l), ["Role(9):1", "ana2", "Online:1", "cris", "bea"]);
        let ops = raw(json!({
            "guild_id": "1", "id": "everyone",
            "groups": [{"id": "9", "count": 1}, {"id": "online", "count": 1}],
            "ops": [{"op": "DELETE", "index": 3}, {"op": "INVALIDATE", "range": [0, 1]}]
        }));
        l.apply(&ops, &no_color);
        assert_eq!(names(&l), ["…", "…", "Online:1", "bea"]);
    }

    #[test]
    fn another_list_id_needs_a_sync() {
        let mut l = MemberList::new(1, 2);
        l.apply(&sync(), &no_color);
        let upd = raw(json!({"guild_id": "1", "id": "otra", "ops": [
            {"op": "UPDATE", "index": 1, "item": member(10, "x", "online")}
        ]}));
        assert!(!l.apply(&upd, &no_color));
        assert_eq!(names(&l)[1], "ana");
        let resync = raw(json!({"guild_id": "1", "id": "otra", "ops": [
            {"op": "SYNC", "range": [0, 99], "items": [member(20, "zoe", "online")]}
        ]}));
        assert!(l.apply(&resync, &no_color));
        assert_eq!(names(&l), ["zoe"]);
    }

    #[test]
    fn sync_replaces_only_its_inclusive_range() {
        let mut l = MemberList::new(1, 2);
        l.apply(&sync(), &no_color);
        let patch = raw(json!({"guild_id":"1", "ops":[
            {"op":"SYNC","range":[0,1],"items":[member(12,"n","idle")]},
            {"op":"SYNC","range":[2,2],"items":[member(13,"m","idle"),member(14,"x","idle")]}
        ]}));
        l.apply(&patch, &no_color);
        assert_eq!(names(&l), ["n", "…", "m", "bea"]);
    }

    #[test]
    fn oversized_batch_is_rejected_before_mutation() {
        let mut l = MemberList::new(1, 2);
        l.apply(&sync(), &no_color);
        let ops = vec![json!({"op":"DELETE","index":0}); MAX_ROWS + 1];
        assert!(!l.apply(&raw(json!({"guild_id":"1", "ops":ops})), &no_color));
        assert_eq!(l.rows.len(), 4);
    }

    #[test]
    fn group_total_saturates() {
        let mut l = MemberList::new(1, 2);
        l.apply(&sync(), &no_color);
        l.apply(
            &raw(json!({"guild_id":"1", "groups":[
                {"id":"online","count":u32::MAX},{"id":"offline","count":1}
            ]})),
            &no_color,
        );
        assert_eq!(l.rows.len(), 4);
    }

    #[test]
    fn extreme_index_requests_only_initial_range() {
        assert_eq!(ranges_for(u32::MAX), [[0, RANGE - 1]]);
    }

    #[test]
    fn rows_are_bounded() {
        let mut l = MemberList::new(1, 2);
        let far = raw(json!({"guild_id": "1", "ops": [
            {"op": "SYNC", "range": [5000, 5099], "items": [member(1, "a", "online")]},
            {"op": "INSERT", "index": 5000, "item": member(1, "a", "online")}
        ]}));
        l.apply(&far, &no_color);
        assert!(l.rows.len() <= MAX_ROWS);
        assert!(l.rows.is_empty());
    }

    #[test]
    fn activity_lines() {
        let read = |v: serde_json::Value| {
            presence_of(Some(&serde_json::from_value::<RawPresence>(v).unwrap()))
        };
        let p = read(
            json!({"status": "dnd", "client_status": {"mobile": "dnd"}, "activities": [
                {"type": 0, "name": "Minecraft"},
                {"type": 4, "name": "Custom Status", "state": "Comiendo", "emoji": {"name": "🍕", "id": null}}
            ]}),
        );
        assert_eq!((p.status, p.line.as_str()), ("dnd", "🍕 Comiendo"));
        assert_eq!(p.platform, crate::rich::MOBILE);
        let rich = p.rich.unwrap();
        assert_eq!((rich.len(), rich[0].name.as_str()), (1, "Minecraft"));
        let p = read(json!({"status": "invisible", "activities": [
            {"type": 2, "name": "Spotify"},
            {"type": 4, "state": "", "emoji": {"name": "pepe", "id": "5"}}
        ]}));
        assert_eq!(
            (p.status, p.line.as_str()),
            ("offline", "Escuchando Spotify")
        );
        // Nada que enseñar: nada reservado.
        let p = read(json!({"status": "online", "activities": []}));
        assert!(p.rich.is_none() && p.line.is_empty());
        assert_eq!(presence_of(None).status, "offline");
    }

    #[test]
    fn member_fields_are_bounded_and_numeric_roles_work() {
        let mut item = member(7, "ana", "idle");
        item["member"]["nick"] = json!("ñ".repeat(4096));
        item["member"]["roles"] = json!([1, "2"]);
        let Row::Member(m) = parse_item(&raw(item.clone()), 1, &no_color) else {
            panic!()
        };
        assert_eq!(m.name.chars().count(), 100);
        assert_eq!(m.roles.as_deref(), Some([1, 2].as_slice()));
        item["member"]["roles"] = json!(vec![1; MAX_ROLES + 1]);
        let Row::Member(m) = parse_item(&raw(item), 1, &no_color) else {
            panic!()
        };
        assert!(m.roles.is_none());
        let p: RawPresence = serde_json::from_value(json!({
            "activities": vec![json!({"type":0,"name":"a"}); 1000]
        }))
        .unwrap();
        assert_eq!(p.activities.len(), 64);
    }

    #[test]
    fn nick_and_bot() {
        let mut l = MemberList::new(1, 2);
        let d = raw(
            json!({"guild_id": "1", "ops": [{"op": "SYNC", "range": [0, 99], "items": [
                {"member": {"user": {"id": "3", "username": "robot", "bot": true}, "nick": "Robi", "roles": []}}
            ]}]}),
        );
        l.apply(&d, &no_color);
        let Row::Member(m) = &l.rows[0] else { panic!() };
        assert_eq!(
            (m.name.as_str(), m.username.as_str(), m.bot),
            ("Robi", "robot", true)
        );
        assert_eq!(m.status, "offline");
    }

    #[test]
    fn ranges() {
        assert_eq!(ranges_for(0), [[0, 99]]);
        assert_eq!(ranges_for(50), [[0, 99], [100, 199]]);
        assert_eq!(ranges_for(150), [[0, 99], [100, 199], [200, 299]]);
        assert_eq!(ranges_for(450), [[0, 99], [400, 499], [500, 599]]);
        assert!(ranges_for(5000).len() == 1);
    }
}
