//! Moderación (expulsar, banear, aislar) y editor de roles y permisos:
//! nombres en español de cada permiso, reglas por canal, peticiones y
//! lectura de respuestas. Sin red. Quién puede hacer cada cosa lo decide
//! [`crate::permissions`].
//!
//! Los bits que esta tabla no conoce nunca se tocan: cada cambio parte de
//! lo guardado y solo mueve los bits que el usuario puede dar.

use crate::guild_ops::request;
use crate::model::{ChannelKind, Guild, Overwrite, User};
use crate::permissions::{self as perm, Rank};
use crate::rest::{Method, Request, encode_segment};
use crate::text::display_line;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Nombre de rol: de 1 a 100 caracteres.
pub const ROLE_NAME_MAX: usize = 100;
/// Motivo del registro de auditoría: como mucho 512 caracteres.
pub const REASON_MAX: usize = 512;

/// Duraciones de aislamiento (segundos), en el orden de la interfaz.
pub const TIMEOUTS: [(u64, &str); 6] = [
    (60, "60 segundos"),
    (5 * 60, "5 minutos"),
    (10 * 60, "10 minutos"),
    (60 * 60, "1 hora"),
    (24 * 60 * 60, "1 día"),
    (7 * 24 * 60 * 60, "1 semana"),
];

/// Mensajes que se borran al banear (segundos hacia atrás; máximo 7 días).
pub const BAN_DELETE: [(u32, &str); 5] = [
    (0, "No borrar nada"),
    (60 * 60, "Última hora"),
    (24 * 60 * 60, "Últimas 24 horas"),
    (3 * 24 * 60 * 60, "Últimos 3 días"),
    (7 * 24 * 60 * 60, "Últimos 7 días"),
];

// ---------------------------------------------------------------- permisos

/// Dónde tiene sentido un permiso, además del servidor entero.
const GUILD: u8 = 0;
const TEXT: u8 = 1;
const VOICE: u8 = 2;
const ANY: u8 = TEXT | VOICE;

/// Un permiso: su bit, su nombre y en qué canales se puede ajustar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permission {
    pub bit: u8,
    pub name: &'static str,
    scope: u8,
}

const fn p(bit: u8, name: &'static str, scope: u8) -> Permission {
    Permission { bit, name, scope }
}

/// Permisos conocidos, agrupados como en el cliente oficial.
pub const GROUPS: [(&str, &[Permission]); 6] = [
    (
        "General",
        &[
            p(10, "Ver canales", ANY),
            p(4, "Gestionar canales", ANY),
            p(28, "Gestionar roles", ANY),
            p(43, "Crear expresiones", GUILD),
            p(30, "Gestionar expresiones", GUILD),
            p(7, "Ver el registro de auditoría", GUILD),
            p(19, "Ver estadísticas del servidor", GUILD),
            p(41, "Ver estadísticas de monetización", GUILD),
            p(29, "Gestionar webhooks", ANY),
            p(5, "Gestionar servidor", GUILD),
        ],
    ),
    (
        "Miembros",
        &[
            p(0, "Crear invitaciones", ANY),
            p(26, "Cambiar su apodo", GUILD),
            p(27, "Gestionar apodos", GUILD),
            p(1, "Expulsar miembros", GUILD),
            p(2, "Banear miembros", GUILD),
            p(40, "Aislar temporalmente a miembros", GUILD),
        ],
    ),
    (
        "Canales de texto",
        &[
            p(11, "Enviar mensajes", ANY),
            p(38, "Enviar mensajes en hilos", TEXT),
            p(35, "Crear hilos públicos", TEXT),
            p(36, "Crear hilos privados", TEXT),
            p(14, "Insertar enlaces", ANY),
            p(15, "Adjuntar archivos", ANY),
            p(6, "Añadir reacciones", ANY),
            p(18, "Usar emojis externos", ANY),
            p(37, "Usar stickers externos", ANY),
            p(17, "Mencionar @everyone, @here y todos los roles", ANY),
            p(13, "Gestionar mensajes", ANY),
            p(51, "Fijar mensajes", TEXT),
            p(52, "Saltarse el modo pausado", TEXT),
            p(34, "Gestionar hilos", TEXT),
            p(16, "Leer el historial de mensajes", ANY),
            p(12, "Enviar mensajes de texto a voz", ANY),
            p(46, "Enviar mensajes de voz", ANY),
            p(49, "Crear encuestas", ANY),
        ],
    ),
    (
        "Canales de voz",
        &[
            p(20, "Conectar", VOICE),
            p(21, "Hablar", VOICE),
            p(9, "Vídeo y pantalla", VOICE),
            p(42, "Usar el panel de sonidos", VOICE),
            p(45, "Usar sonidos externos", VOICE),
            p(25, "Usar la actividad de voz", VOICE),
            p(8, "Prioridad de palabra", VOICE),
            p(22, "Silenciar miembros", VOICE),
            p(23, "Ensordecer miembros", VOICE),
            p(24, "Mover miembros", VOICE),
            p(32, "Pedir la palabra", GUILD),
        ],
    ),
    (
        "Aplicaciones y eventos",
        &[
            p(31, "Usar comandos de aplicaciones", ANY),
            p(39, "Usar actividades", ANY),
            p(50, "Usar aplicaciones externas", ANY),
            p(44, "Crear eventos", VOICE),
            p(33, "Gestionar eventos", VOICE),
        ],
    ),
    (
        "Avanzado",
        &[p(3, "Administrador (todos los permisos)", GUILD)],
    ),
];

/// El permiso se puede ajustar en un canal de este tipo (una categoría
/// vale para los dos).
pub fn applies_to(p: &Permission, kind: ChannelKind) -> bool {
    let wanted = match kind {
        ChannelKind::Category => ANY,
        ChannelKind::Voice => VOICE,
        _ => TEXT,
    };
    p.scope & wanted != 0
}

/// Cambia `old` por `new` solo en los bits de `mask`: lo desconocido y lo
/// que el usuario no puede dar se queda como estaba.
pub fn merge(old: u64, new: u64, mask: u64) -> u64 {
    (old & !mask) | (new & mask)
}

/// Estado de un permiso en las reglas de un canal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    Inherit,
    Allow,
    Deny,
}

impl Tri {
    pub fn of(allow: u64, deny: u64, bit: u8) -> Self {
        let b = 1u64 << bit;
        if allow & b != 0 {
            Tri::Allow
        } else if deny & b != 0 {
            Tri::Deny
        } else {
            Tri::Inherit
        }
    }

    pub fn set(self, allow: &mut u64, deny: &mut u64, bit: u8) {
        let b = 1u64 << bit;
        *allow &= !b;
        *deny &= !b;
        match self {
            Tri::Inherit => {}
            Tri::Allow => *allow |= b,
            Tri::Deny => *deny |= b,
        }
    }
}

/// Permisos que el usuario puede ajustar en las reglas de un canal: los
/// que tiene en él. «Gestionar roles» en un canal solo lo da un
/// administrador (regla de Discord). 0 si no puede tocar las reglas.
pub fn overwrite_mask(guild: &Guild, channel: u64, me: u64) -> u64 {
    if !perm::has_channel(guild, channel, me, perm::MANAGE_ROLES) {
        return 0;
    }
    let mine = perm::channel_permissions(guild, channel, me).unwrap_or(0);
    if mine == u64::MAX {
        mine
    } else {
        mine & !perm::MANAGE_ROLES
    }
}

// ------------------------------------------------------------------- roles

/// Un rol como lo enseña el editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleView {
    pub id: u64,
    pub name: String,
    /// 0xRRGGBB; 0 = sin color.
    pub color: u32,
    pub hoist: bool,
    pub mentionable: bool,
    pub managed: bool,
    pub permissions: u64,
}

pub fn role_view(guild: &Guild, role: u64) -> Option<RoleView> {
    let meta = guild.role_meta.get(&role)?;
    Some(RoleView {
        id: role,
        name: meta.name.to_string(),
        color: meta.color,
        hoist: meta.hoist,
        mentionable: meta.mentionable,
        managed: meta.managed,
        permissions: *guild.roles.get(&role)?,
    })
}

/// Ids de los roles, del más alto al más bajo (@everyone el último).
pub fn role_order(guild: &Guild) -> Vec<u64> {
    let mut ids: Vec<(Rank, u64)> = guild
        .role_meta
        .keys()
        .filter_map(|&r| Some((perm::role_rank(guild, r)?, r)))
        .collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids.into_iter().map(|(_, r)| r).collect()
}

/// Nombre limpio de un rol, o `None` si queda vacío.
pub fn role_name(input: &str) -> Option<String> {
    let name: String = input
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(ROLE_NAME_MAX)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// `PATCH /guilds/{g}/roles/{r}` con lo que cambió entre `old` y `new`.
/// De los permisos solo cuentan los de `mask`. `None` si nada cambia.
pub fn edit_role(guild: u64, old: &RoleView, new: &RoleView, mask: u64) -> Option<Request> {
    let mut body = Map::new();
    // @everyone solo tiene permisos.
    if old.id != guild {
        if new.name != old.name {
            body.insert("name".into(), json!(new.name));
        }
        if new.color != old.color {
            body.insert("color".into(), json!(new.color));
        }
        if new.hoist != old.hoist {
            body.insert("hoist".into(), json!(new.hoist));
        }
        if new.mentionable != old.mentionable {
            body.insert("mentionable".into(), json!(new.mentionable));
        }
    }
    let permissions = merge(old.permissions, new.permissions, mask);
    if permissions != old.permissions {
        body.insert("permissions".into(), json!(permissions.to_string()));
    }
    (!body.is_empty()).then(|| {
        request(
            Method::Patch,
            format!("/guilds/{guild}/roles/{}", old.id),
            Some(body.into()),
        )
    })
}

/// `POST /guilds/{g}/roles`: rol nuevo sin permisos propios (hereda los de
/// @everyone), al final de la lista.
pub fn create_role(guild: u64, name: &str) -> Request {
    request(
        Method::Post,
        format!("/guilds/{guild}/roles"),
        Some(json!({ "name": name, "permissions": "0", "color": 0 })),
    )
}

pub fn delete_role(guild: u64, role: u64) -> Request {
    request(
        Method::Delete,
        format!("/guilds/{guild}/roles/{role}"),
        None,
    )
}

/// Posiciones nuevas al subir (`up`) o bajar un rol un puesto: (rol,
/// posición) de los que cambian. Solo se mueven los roles por debajo del
/// usuario, que siempre son los últimos de la lista. `None` si no se puede.
pub fn move_role(guild: &Guild, me: u64, role: u64, up: bool) -> Option<Vec<(u64, i32)>> {
    // De abajo arriba, sin @everyone (posición 0).
    let mut low: Vec<u64> = role_order(guild)
        .into_iter()
        .rev()
        .filter(|&r| r != guild.id && perm::can_manage_role(guild, me, r))
        .collect();
    let at = low.iter().position(|&r| r == role)?;
    let to = if up { at + 1 } else { at.checked_sub(1)? };
    if to >= low.len() {
        return None;
    }
    low.swap(at, to);
    // Numerarlos desde 1 no puede dejar ninguno a la altura del propio.
    if let Some(Rank::Role(top, _)) = perm::my_rank(guild, me)
        && i32::try_from(low.len()).ok()? >= top
    {
        return None;
    }
    let moved: Vec<(u64, i32)> = low
        .into_iter()
        .zip(1..)
        .filter(|(r, pos)| guild.role_meta.get(r).is_some_and(|m| m.position != *pos))
        .collect();
    (!moved.is_empty()).then_some(moved)
}

/// `PATCH /guilds/{g}/roles` con las posiciones de [`move_role`].
pub fn set_positions(guild: u64, positions: &[(u64, i32)]) -> Request {
    let list: Vec<Value> = positions
        .iter()
        .map(|(id, position)| json!({ "id": id.to_string(), "position": position }))
        .collect();
    request(
        Method::Patch,
        format!("/guilds/{guild}/roles"),
        Some(Value::Array(list)),
    )
}

/// `PUT`/`DELETE /guilds/{g}/members/{u}/roles/{r}`: dar o quitar un rol.
pub fn assign_role(guild: u64, user: u64, role: u64, give: bool) -> Request {
    request(
        if give { Method::Put } else { Method::Delete },
        format!("/guilds/{guild}/members/{user}/roles/{role}"),
        None,
    )
}

// ------------------------------------------------------- reglas de un canal

/// Regla de un canal para un rol o un miembro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub id: u64,
    pub member: bool,
    pub allow: u64,
    pub deny: u64,
}

impl Rule {
    pub fn empty(role: u64) -> Self {
        Rule {
            id: role,
            member: false,
            allow: 0,
            deny: 0,
        }
    }
}

impl From<&Overwrite> for Rule {
    fn from(o: &Overwrite) -> Self {
        Rule {
            id: o.id,
            member: o.kind == 1,
            allow: o.allow,
            deny: o.deny,
        }
    }
}

/// Reglas del canal: @everyone primero, los roles de mayor a menor y los
/// miembros al final. `None` si no se conocen: sin verlas no se editan,
/// para no pisar lo que hubiera.
pub fn channel_rules(guild: &Guild, channel: u64) -> Option<Vec<Rule>> {
    let rules = guild.overwrites.get(&channel)?.0.as_deref()?;
    let mut rules: Vec<Rule> = rules.iter().map(Rule::from).collect();
    if !rules.iter().any(|r| r.id == guild.id) {
        rules.push(Rule::empty(guild.id));
    }
    rules.sort_by_key(|r| {
        (
            r.member,
            r.id != guild.id,
            std::cmp::Reverse(perm::role_rank(guild, r.id)),
        )
    });
    Some(rules)
}

/// `PUT /channels/{c}/permissions/{id}` partiendo de `old`: solo cambian
/// los bits de `mask`.
pub fn put_rule(channel: u64, old: &Rule, new: &Rule, mask: u64) -> Request {
    request(
        Method::Put,
        format!("/channels/{channel}/permissions/{}", old.id),
        Some(json!({
            "id": old.id.to_string(),
            "type": u8::from(old.member),
            "allow": merge(old.allow, new.allow, mask).to_string(),
            "deny": merge(old.deny, new.deny, mask).to_string(),
        })),
    )
}

pub fn delete_rule(channel: u64, id: u64) -> Request {
    request(
        Method::Delete,
        format!("/channels/{channel}/permissions/{id}"),
        None,
    )
}

// -------------------------------------------------------------- moderación

/// Valor de `X-Audit-Log-Reason`: una línea de como mucho [`REASON_MAX`]
/// caracteres, con UTF-8 codificado (%XX). `None` si está vacío.
pub fn audit_reason(input: &str) -> Option<String> {
    let line: String = input
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line: String = line.trim().chars().take(REASON_MAX).collect();
    (!line.is_empty()).then(|| encode_segment(&line))
}

/// `GET /guilds/{g}/members/{u}`: roles y aislamiento de ahora mismo.
pub fn get_member(guild: u64, user: u64) -> Request {
    request(Method::Get, format!("/guilds/{guild}/members/{user}"), None)
}

pub fn kick(guild: u64, user: u64) -> Request {
    request(
        Method::Delete,
        format!("/guilds/{guild}/members/{user}"),
        None,
    )
}

/// Banear y borrar sus mensajes de los últimos `delete_seconds`.
pub fn ban(guild: u64, user: u64, delete_seconds: u32) -> Request {
    request(
        Method::Put,
        format!("/guilds/{guild}/bans/{user}"),
        Some(json!({ "delete_message_seconds": delete_seconds })),
    )
}

/// Aislar hasta `until_ms` (época Unix) o quitar el aislamiento (`None`).
pub fn timeout(guild: u64, user: u64, until_ms: Option<u64>) -> Request {
    request(
        Method::Patch,
        format!("/guilds/{guild}/members/{user}"),
        Some(json!({
            "communication_disabled_until": until_ms.map(crate::channel_ops::iso_utc)
        })),
    )
}

/// Lo que se necesita de un miembro para moderarlo o cambiar sus roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberInfo {
    pub name: String,
    pub roles: Vec<u64>,
    /// Fin del aislamiento (puede haber pasado ya).
    pub timeout_ms: Option<u64>,
}

impl MemberInfo {
    pub fn timed_out(&self, now_ms: u64) -> bool {
        self.timeout_ms.is_some_and(|end| end > now_ms)
    }
}

/// Lee [`get_member`] (y la respuesta de [`timeout`]). `None` si falta
/// algo: sin sus roles no se sabe si se puede actuar.
pub fn parse_member(body: &[u8]) -> Option<MemberInfo> {
    #[derive(Deserialize)]
    struct Raw {
        user: User,
        #[serde(default)]
        nick: Option<String>,
        roles: Vec<String>,
        #[serde(default)]
        communication_disabled_until: Option<String>,
    }
    let raw: Raw = serde_json::from_slice(body).ok()?;
    let roles = raw
        .roles
        .iter()
        .map(|r| r.parse().ok())
        .collect::<Option<Vec<u64>>>()?;
    let name = raw
        .nick
        .filter(|n| crate::text::visible(n))
        .unwrap_or_else(|| raw.user.display_name().to_owned());
    Some(MemberInfo {
        name: display_line(&name),
        roles,
        timeout_ms: raw
            .communication_disabled_until
            .as_deref()
            .and_then(crate::model::parse_iso_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use serde_json::value::to_raw_value;

    /// Servidor 2 (dueño `owner`); yo soy el 1 con `mine`. Roles 3 (pos 4),
    /// 4 (pos 3), 5 (pos 2) y 6 (pos 1). Canal 10 con reglas.
    fn store(owner: &str, mine: &[&str]) -> Store {
        let mut s = Store::new();
        s.apply_ready(
            &to_raw_value(&json!({
                "user": {"id":"1", "username":"ana"},
                "session_id":"s", "resume_gateway_url":"wss://x.invalid",
                "guilds":[{
                    "id":"2", "properties":{"owner_id":owner},
                    "roles":[
                        {"id":"2", "name":"@everyone", "permissions":"1024", "position":0},
                        {"id":"3", "name":"Mod", "permissions":"268435458", "position":4},
                        {"id":"4", "name":"Vip", "permissions":"0", "position":3,
                            "color":255, "hoist":true, "mentionable":true},
                        {"id":"5", "name":"Arte", "permissions":"0", "position":2},
                        {"id":"6", "name":"Bot", "permissions":"0", "position":1, "managed":true}
                    ],
                    "channels":[
                        {"id":"10", "type":0, "permission_overwrites":[
                            {"id":"8", "type":1, "allow":"2048", "deny":"0"},
                            {"id":"5", "type":0, "allow":"0", "deny":"2048"},
                            {"id":"4", "type":0, "allow":"1024", "deny":"0"}
                        ]},
                        {"id":"11", "type":0}
                    ]
                }],
                "merged_members":[[{"user_id":"1", "roles":mine}]]
            }))
            .unwrap(),
        )
        .unwrap();
        s
    }

    #[test]
    fn permission_table_has_no_repeats_and_covers_the_known_constants() {
        let all = || GROUPS.iter().flat_map(|(_, list)| list.iter());
        let mut seen = 0u64;
        for p in all() {
            let bit = 1u64 << p.bit;
            assert_eq!(seen & bit, 0, "repetido: {}", p.name);
            seen |= bit;
        }
        for needed in [
            perm::ADMINISTRATOR,
            perm::VIEW_CHANNEL,
            perm::CREATE_INSTANT_INVITE,
            perm::KICK_MEMBERS,
            perm::BAN_MEMBERS,
            perm::MANAGE_CHANNELS,
            perm::MANAGE_GUILD,
            perm::VIEW_AUDIT_LOG,
            perm::CHANGE_NICKNAME,
            perm::MANAGE_NICKNAMES,
            perm::MANAGE_ROLES,
            perm::MODERATE_MEMBERS,
        ] {
            assert_ne!(seen & needed, 0);
        }
        let of = |bit: u8| *all().find(|p| p.bit == bit).unwrap();
        assert!(applies_to(&of(20), ChannelKind::Voice));
        assert!(!applies_to(&of(20), ChannelKind::Text));
        assert!(applies_to(&of(20), ChannelKind::Category));
        assert!(!applies_to(&of(2), ChannelKind::Category));
    }

    #[test]
    fn edits_keep_unknown_and_ungrantable_bits() {
        // Bit 60 desconocido; el usuario solo puede dar los bits 0 y 1.
        let old = RoleView {
            id: 4,
            name: "Vip".into(),
            color: 0,
            hoist: false,
            mentionable: false,
            managed: false,
            permissions: (1 << 60) | 0b1001,
        };
        let mut new = old.clone();
        new.permissions = 0b0110;
        let r = edit_role(2, &old, &new, 0b0011).unwrap();
        let body: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"permissions": ((1u64 << 60) | 0b1010).to_string()})
        );
        assert_eq!(r.method, Method::Patch);
        assert_eq!(r.path, "/guilds/2/roles/4");
        // Sin cambios (o solo en bits ajenos), nada que enviar.
        assert!(edit_role(2, &old, &old, u64::MAX).is_none());
        new.permissions = old.permissions | 0b0100;
        assert!(edit_role(2, &old, &new, 0b0011).is_none());
        // Nombre y demás, solo lo que cambia.
        let mut new = old.clone();
        new.name = "Élite".into();
        new.hoist = true;
        let r = edit_role(2, &old, &new, 0).unwrap();
        let body: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        assert_eq!(body, json!({"name":"Élite","hoist":true}));
    }

    #[test]
    fn order_and_moves_stay_below_my_highest_role() {
        let s = store("9", &["3"]);
        let g = &s.guilds()[0];
        assert_eq!(role_order(g), [3, 4, 5, 6, 2]);
        let v = role_view(g, 4).unwrap();
        assert_eq!((v.color, v.hoist, v.mentionable), (255, true, true));
        assert!(role_view(g, 6).unwrap().managed);
        assert_eq!(move_role(g, 1, 5, true), Some(vec![(4, 2), (5, 3)]));
        assert_eq!(move_role(g, 1, 5, false), Some(vec![(5, 1), (6, 2)]));
        // Ni por encima del mío, ni el mío, ni por debajo de @everyone.
        assert_eq!(move_role(g, 1, 4, true), None);
        assert_eq!(move_role(g, 1, 3, false), None);
        assert_eq!(move_role(g, 1, 6, false), None);
        assert_eq!(move_role(g, 1, 2, true), None);
        // El dueño mueve todos.
        let s = store("1", &[]);
        assert_eq!(
            move_role(&s.guilds()[0], 1, 4, true),
            Some(vec![(3, 3), (4, 4)])
        );
        let r = set_positions(2, &[(4, 2), (5, 3)]);
        assert_eq!(
            r.body.as_deref(),
            Some(r#"[{"id":"4","position":2},{"id":"5","position":3}]"#)
        );
    }

    #[test]
    fn channel_rules_are_sorted_and_unknown_ones_are_not_editable() {
        let s = store("9", &["3"]);
        let g = &s.guilds()[0];
        let rules = channel_rules(g, 10).unwrap();
        let ids: Vec<(u64, bool)> = rules.iter().map(|r| (r.id, r.member)).collect();
        assert_eq!(ids, [(2, false), (4, false), (5, false), (8, true)]);
        assert!(channel_rules(g, 11).is_none());
        // Moderador: lo que tiene en el canal, menos «gestionar roles».
        let mask = overwrite_mask(g, 10, 1);
        assert_eq!(mask, perm::VIEW_CHANNEL | perm::KICK_MEMBERS);
        assert_eq!(overwrite_mask(&store("9", &[]).guilds()[0], 10, 1), 0);
        assert_eq!(
            overwrite_mask(&store("1", &[]).guilds()[0], 10, 1),
            u64::MAX
        );

        let old = Rule {
            id: 5,
            member: false,
            allow: 1 << 60,
            deny: 2048,
        };
        let mut new = old;
        assert_eq!(Tri::of(new.allow, new.deny, 11), Tri::Deny);
        Tri::Inherit.set(&mut new.allow, &mut new.deny, 11);
        Tri::Deny.set(&mut new.allow, &mut new.deny, 10);
        let r = put_rule(10, &old, &new, mask);
        let body: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        // El 11 no se puede tocar (no lo tengo); el 10 sí.
        assert_eq!(
            body,
            json!({"id":"5","type":0,"allow":(1u64 << 60).to_string(),"deny":"3072"})
        );
        assert_eq!(delete_rule(10, 8).path, "/channels/10/permissions/8");
    }

    #[test]
    fn moderation_requests() {
        assert_eq!(kick(2, 8).method, Method::Delete);
        assert_eq!(kick(2, 8).path, "/guilds/2/members/8");
        let r = ban(2, 8, 3600);
        assert_eq!(
            (r.method, r.path.as_str()),
            (Method::Put, "/guilds/2/bans/8")
        );
        assert_eq!(
            r.body.as_deref(),
            Some(r#"{"delete_message_seconds":3600}"#)
        );
        let r = timeout(2, 8, Some(1_766_000_000_000));
        let body: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        let until = body["communication_disabled_until"].as_str().unwrap();
        assert_eq!(crate::model::parse_iso_ms(until), Some(1_766_000_000_000));
        assert_eq!(
            timeout(2, 8, None).body.as_deref(),
            Some(r#"{"communication_disabled_until":null}"#)
        );
        assert_eq!(assign_role(2, 8, 4, true).method, Method::Put);
        assert_eq!(
            assign_role(2, 8, 4, false).path,
            "/guilds/2/members/8/roles/4"
        );
        assert!(TIMEOUTS.iter().all(|t| t.0 <= 28 * 24 * 3600));
        assert!(BAN_DELETE.iter().all(|d| d.0 <= 604_800));
    }

    #[test]
    fn user_and_role_ids_share_one_bucket_per_guild() {
        let same = |a: Request, b: Request| assert_eq!(a.route, b.route);
        same(kick(2, 8), kick(2, 9));
        same(ban(2, 8, 0), ban(2, 9, 0));
        same(assign_role(2, 8, 4, true), assign_role(2, 9, 5, true));
        same(delete_rule(10, 8), delete_rule(10, 4));
        // El servidor, el canal y el método sí separan los buckets.
        assert_ne!(kick(2, 8).route, kick(3, 8).route);
        assert_ne!(delete_rule(10, 8).route, delete_rule(11, 8).route);
        assert_ne!(kick(2, 8).route, timeout(2, 8, None).route);
        assert_eq!(kick(2, 8).route.as_str(), "DELETE /guilds/2/members/{id}");
        assert_eq!(delete_rule(10, 8).route.channel(), "10");
    }

    #[test]
    fn reason_is_one_encoded_line() {
        assert_eq!(audit_reason("  "), None);
        assert_eq!(
            audit_reason(" año\r\nX-Otra: 1 ").as_deref(),
            Some("a%C3%B1o%20%20X-Otra%3A%201")
        );
        let long = audit_reason(&"a".repeat(600)).unwrap();
        assert_eq!(long.len(), REASON_MAX);
    }

    #[test]
    fn member_needs_readable_roles() {
        let m = parse_member(
            json!({"user":{"id":"8","username":"rocky"},"nick":"Rocky","roles":["4"],
                "communication_disabled_until":"2026-12-18T10:00:00+00:00"})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert_eq!((m.name.as_str(), &m.roles[..]), ("Rocky", &[4][..]));
        let end = m.timeout_ms.unwrap();
        assert!(m.timed_out(end - 1));
        assert!(!m.timed_out(end));
        assert!(parse_member(br#"{"user":{"id":"8","username":"r"}}"#).is_none());
        assert!(parse_member(br#"{"user":{"id":"8","username":"r"},"roles":["x"]}"#).is_none());
    }
}
