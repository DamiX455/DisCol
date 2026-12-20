//! Registro de auditoría de un servidor: una página de entradas contadas
//! en español (quién, qué, cuándo, motivo y cambios). Sin red.

use crate::guild_ops::request;
use crate::guild_settings::{
    CONTENT_FILTERS, NOTIFICATION_LEVELS, PAGE, VERIFICATION_LEVELS, id_of, shown, user_name,
};
use crate::rest::{Method, Request};
use crate::text::cut;
use serde_json::Value;
use std::collections::HashMap;

/// Cambios que se enseñan por entrada.
const MAX_CHANGES: usize = 12;
const MAX_VALUE: usize = 160;

/// A qué apunta una acción: decide dónde buscar el nombre del objetivo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// No hace falta nombrarlo (el propio servidor).
    None,
    User,
    Channel,
    Role,
    /// Nombre en los cambios o en las listas de la respuesta.
    Other,
}

use Target::{Channel, None as No, Other, Role, User};

/// (código, nombre para el filtro, frase tras quien lo hizo, objetivo).
const ACTIONS: [(u32, &str, &str, Target); 66] = [
    (1, "Servidor editado", "cambió los ajustes del servidor", No),
    (10, "Canal creado", "creó el canal", Channel),
    (11, "Canal editado", "editó el canal", Channel),
    (12, "Canal borrado", "borró el canal", Channel),
    (
        13,
        "Permiso de canal añadido",
        "añadió permisos en el canal",
        Channel,
    ),
    (
        14,
        "Permiso de canal editado",
        "cambió los permisos del canal",
        Channel,
    ),
    (
        15,
        "Permiso de canal quitado",
        "quitó permisos del canal",
        Channel,
    ),
    (20, "Miembro expulsado", "expulsó a", User),
    (
        21,
        "Miembros purgados",
        "expulsó a los miembros inactivos",
        No,
    ),
    (22, "Miembro baneado", "baneó a", User),
    (23, "Miembro desbaneado", "desbaneó a", User),
    (24, "Miembro editado", "editó a", User),
    (25, "Roles de un miembro", "cambió los roles de", User),
    (
        26,
        "Miembro movido de canal",
        "movió a gente a otro canal de voz",
        No,
    ),
    (
        27,
        "Miembro desconectado",
        "desconectó a gente de un canal de voz",
        No,
    ),
    (28, "Bot añadido", "añadió el bot", User),
    (30, "Rol creado", "creó el rol", Role),
    (31, "Rol editado", "editó el rol", Role),
    (32, "Rol borrado", "borró el rol", Role),
    (40, "Invitación creada", "creó la invitación", Other),
    (41, "Invitación editada", "editó la invitación", Other),
    (42, "Invitación borrada", "borró la invitación", Other),
    (50, "Webhook creado", "creó el webhook", Other),
    (51, "Webhook editado", "editó el webhook", Other),
    (52, "Webhook borrado", "borró el webhook", Other),
    (60, "Emoji creado", "creó el emoji", Other),
    (61, "Emoji editado", "editó el emoji", Other),
    (62, "Emoji borrado", "borró el emoji", Other),
    (72, "Mensajes borrados", "borró mensajes de", User),
    (
        73,
        "Borrado masivo de mensajes",
        "borró muchos mensajes en",
        Channel,
    ),
    (74, "Mensaje fijado", "fijó un mensaje de", User),
    (75, "Mensaje desfijado", "desfijó un mensaje de", User),
    (80, "Integración creada", "añadió la integración", Other),
    (81, "Integración editada", "editó la integración", Other),
    (82, "Integración borrada", "quitó la integración", Other),
    (83, "Escenario empezado", "empezó el escenario", Other),
    (84, "Escenario editado", "editó el escenario", Other),
    (85, "Escenario terminado", "terminó el escenario", Other),
    (90, "Sticker creado", "creó el sticker", Other),
    (91, "Sticker editado", "editó el sticker", Other),
    (92, "Sticker borrado", "borró el sticker", Other),
    (100, "Evento creado", "creó el evento", Other),
    (101, "Evento editado", "editó el evento", Other),
    (102, "Evento cancelado", "canceló el evento", Other),
    (110, "Hilo creado", "creó el hilo", Channel),
    (111, "Hilo editado", "editó el hilo", Channel),
    (112, "Hilo borrado", "borró el hilo", Channel),
    (
        121,
        "Permisos de comandos",
        "cambió los permisos de los comandos de una aplicación",
        No,
    ),
    (130, "Sonido creado", "añadió el sonido", Other),
    (131, "Sonido editado", "editó el sonido", Other),
    (132, "Sonido borrado", "borró el sonido", Other),
    (
        140,
        "Regla de AutoMod creada",
        "creó la regla de AutoMod",
        Other,
    ),
    (
        141,
        "Regla de AutoMod editada",
        "editó la regla de AutoMod",
        Other,
    ),
    (
        142,
        "Regla de AutoMod borrada",
        "borró la regla de AutoMod",
        Other,
    ),
    (
        143,
        "AutoMod bloqueó un mensaje",
        "hizo que AutoMod bloqueara un mensaje de",
        User,
    ),
    (
        144,
        "AutoMod avisó",
        "hizo que AutoMod avisara de un mensaje de",
        User,
    ),
    (145, "AutoMod aisló", "hizo que AutoMod aislara a", User),
    (
        146,
        "AutoMod puso en cuarentena",
        "hizo que AutoMod pusiera en cuarentena a",
        User,
    ),
    (
        150,
        "Monetización activada",
        "pidió la monetización del servidor",
        No,
    ),
    (
        151,
        "Monetización: condiciones aceptadas",
        "aceptó las condiciones de monetización",
        No,
    ),
    (163, "Pregunta inicial creada", "creó la pregunta", Other),
    (164, "Pregunta inicial editada", "editó la pregunta", Other),
    (165, "Pregunta inicial borrada", "borró la pregunta", Other),
    (166, "Bienvenida creada", "creó la bienvenida guiada", No),
    (167, "Bienvenida editada", "editó la bienvenida guiada", No),
    (
        191,
        "Guía del servidor editada",
        "editó la guía del servidor",
        No,
    ),
];

/// Acciones para el filtro: (código, nombre).
pub fn actions() -> impl Iterator<Item = (u32, &'static str)> {
    ACTIONS.iter().map(|a| (a.0, t!(a.1)))
}

/// Nombre en español de una clave de `changes`.
const KEYS: [(&str, &str); 62] = [
    ("name", "Nombre"),
    ("description", "Descripción"),
    ("icon_hash", "Icono"),
    ("splash_hash", "Imagen de invitación"),
    ("banner_hash", "Banner"),
    ("owner_id", "Propietario"),
    ("region", "Región"),
    ("afk_channel_id", "Canal de inactivos"),
    ("afk_timeout", "Espera de inactividad (s)"),
    ("system_channel_id", "Canal de avisos"),
    ("system_channel_flags", "Avisos del sistema"),
    ("rules_channel_id", "Canal de reglas"),
    ("public_updates_channel_id", "Canal de novedades"),
    ("mfa_level", "Verificación en dos pasos para moderar"),
    ("verification_level", "Nivel de verificación"),
    ("explicit_content_filter", "Filtro de contenido explícito"),
    (
        "default_message_notifications",
        "Notificaciones por defecto",
    ),
    ("vanity_url_code", "Enlace personalizado"),
    ("preferred_locale", "Idioma"),
    ("topic", "Tema"),
    ("position", "Posición"),
    ("bitrate", "Tasa de bits"),
    ("user_limit", "Límite de usuarios"),
    ("rate_limit_per_user", "Modo lento (s)"),
    ("nsfw", "Solo adultos"),
    ("type", "Tipo"),
    ("parent_id", "Categoría"),
    ("application_id", "Aplicación"),
    ("permissions", "Permisos"),
    ("color", "Color"),
    ("hoist", "Mostrar por separado"),
    ("mentionable", "Se puede mencionar"),
    ("allow", "Permitidos"),
    ("deny", "Denegados"),
    ("code", "Código"),
    ("channel_id", "Canal"),
    ("inviter_id", "Invitó"),
    ("max_uses", "Usos máximos"),
    ("uses", "Usos"),
    ("max_age", "Caduca a los (s)"),
    ("temporary", "Membresía temporal"),
    ("deaf", "Ensordecido"),
    ("mute", "Silenciado"),
    ("nick", "Apodo"),
    ("avatar_hash", "Avatar"),
    ("communication_disabled_until", "Aislado hasta"),
    ("enabled", "Activada"),
    ("trigger_metadata", "Contenido de la regla"),
    ("actions", "Acciones"),
    ("exempt_roles", "Roles exentos"),
    ("exempt_channels", "Canales exentos"),
    ("tags", "Etiquetas"),
    ("archived", "Archivado"),
    ("locked", "Bloqueado"),
    ("auto_archive_duration", "Se archiva a los (min)"),
    ("status", "Estado"),
    ("privacy_level", "Privacidad"),
    ("location", "Lugar"),
    ("$add", "Roles añadidos"),
    ("$remove", "Roles quitados"),
    ("volume", "Volumen"),
    ("bypasses_verification", "Se salta la verificación"),
];

/// Nombre en español de cada permiso, por número de bit.
const PERMISSIONS: [(u8, &str); 50] = [
    (0, "Crear invitaciones"),
    (1, "Expulsar"),
    (2, "Banear"),
    (3, "Administrador"),
    (4, "Gestionar canales"),
    (5, "Gestionar servidor"),
    (6, "Reaccionar"),
    (7, "Ver auditoría"),
    (8, "Prioridad de palabra"),
    (9, "Compartir pantalla"),
    (10, "Ver canales"),
    (11, "Enviar mensajes"),
    (12, "Enviar mensajes TTS"),
    (13, "Gestionar mensajes"),
    (14, "Insertar enlaces"),
    (15, "Adjuntar archivos"),
    (16, "Leer el historial"),
    (17, "Mencionar a todos"),
    (18, "Usar emojis externos"),
    (19, "Ver estadísticas"),
    (20, "Conectar"),
    (21, "Hablar"),
    (22, "Silenciar miembros"),
    (23, "Ensordecer miembros"),
    (24, "Mover miembros"),
    (25, "Detección de voz"),
    (26, "Cambiar su apodo"),
    (27, "Gestionar apodos"),
    (28, "Gestionar roles"),
    (29, "Gestionar webhooks"),
    (30, "Gestionar expresiones"),
    (31, "Usar comandos"),
    (32, "Pedir la palabra"),
    (33, "Gestionar eventos"),
    (34, "Gestionar hilos"),
    (35, "Crear hilos públicos"),
    (36, "Crear hilos privados"),
    (37, "Usar stickers externos"),
    (38, "Enviar en hilos"),
    (39, "Usar actividades"),
    (40, "Aislar miembros"),
    (41, "Ver estadísticas de monetización"),
    (42, "Usar la mesa de sonidos"),
    (43, "Crear expresiones"),
    (44, "Crear eventos"),
    (45, "Usar sonidos externos"),
    (46, "Enviar mensajes de voz"),
    (49, "Crear encuestas"),
    (50, "Usar aplicaciones externas"),
    (51, "Fijar mensajes"),
];

/// Filtros y página: entradas anteriores a `before`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Query {
    pub before: Option<u64>,
    pub user: Option<u64>,
    pub action: Option<u32>,
}

pub fn get_page(guild: u64, q: Query) -> Request {
    let mut r = request(Method::Get, format!("/guilds/{guild}/audit-logs"), None);
    r.path.push_str(&format!("?limit={PAGE}"));
    if let Some(id) = q.before {
        r.path.push_str(&format!("&before={id}"));
    }
    if let Some(id) = q.user {
        r.path.push_str(&format!("&user_id={id}"));
    }
    if let Some(a) = q.action {
        r.path.push_str(&format!("&action_type={a}"));
    }
    r
}

/// Una entrada lista para enseñar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub time_ms: u64,
    /// Quién lo hizo, para filtrar por él.
    pub user: Option<u64>,
    pub who: String,
    /// «baneó a Pepe».
    pub what: String,
    pub reason: String,
    /// Una línea por cambio o detalle.
    pub details: Vec<String>,
}

/// Una página: las entradas, de la más nueva a la más vieja.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// Puede haber más antiguas tras la última.
    pub more: bool,
}

/// Nombres que la respuesta no trae: canales y roles del servidor.
pub type Names<'a> = &'a dyn Fn(Target, u64) -> Option<String>;

/// Nombres de los objetos que acompañan a la página.
struct Side<'a> {
    users: HashMap<u64, String>,
    other: HashMap<u64, String>,
    names: Names<'a>,
}

impl Side<'_> {
    fn name(&self, kind: Target, id: u64) -> Option<String> {
        match kind {
            Target::None => None,
            User => self.users.get(&id).cloned(),
            Channel | Role => (self.names)(kind, id),
            Other => None,
        }
        .or_else(|| self.other.get(&id).cloned())
    }

    fn name_or_id(&self, kind: Target, id: u64) -> String {
        let name = self.name(kind, id).filter(|n| !n.is_empty());
        match (kind, name) {
            (Channel, Some(n)) => format!("#{n}"),
            (_, Some(n)) => n,
            (User, None) => tf!("un usuario ({})", id),
            (Channel, None) => tf!("un canal borrado ({})", id),
            (Role, None) => tf!("un rol borrado ({})", id),
            _ => id.to_string(),
        }
    }
}

/// `None`: la respuesta no es un registro de auditoría.
pub fn parse_page(body: &[u8], names: Names) -> Option<Page> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let list = v["audit_log_entries"].as_array()?;
    let mut side = Side {
        users: HashMap::new(),
        other: HashMap::new(),
        names,
    };
    for u in v["users"].as_array().into_iter().flatten() {
        if let Some(id) = id_of(&u["id"]) {
            side.users.insert(id, user_name(u));
        }
    }
    for key in [
        "webhooks",
        "integrations",
        "guild_scheduled_events",
        "threads",
        "application_commands",
        "auto_moderation_rules",
    ] {
        for o in v[key].as_array().into_iter().flatten() {
            if let Some(id) = id_of(&o["id"]) {
                side.other.insert(id, shown(&o["name"]));
            }
        }
    }
    Some(Page {
        more: list.len() >= PAGE,
        entries: list
            .iter()
            .take(PAGE)
            .filter_map(|e| entry(e, &side))
            .collect(),
    })
}

/// El nombre del objetivo según los propios cambios (lo borrado ya no
/// existe en ningún otro sitio).
fn changed_name(e: &Value) -> Option<String> {
    let changes = e["changes"].as_array()?;
    ["name", "code", "title", "topic"].iter().find_map(|key| {
        let c = changes.iter().find(|c| c["key"] == *key)?;
        let v = if c["old_value"].is_string() {
            &c["old_value"]
        } else {
            &c["new_value"]
        };
        Some(shown(v)).filter(|s| !s.is_empty())
    })
}

fn entry(e: &Value, side: &Side) -> Option<Entry> {
    let id = id_of(&e["id"])?;
    let code = e["action_type"].as_u64()? as u32;
    let user = id_of(&e["user_id"]);
    let target = id_of(&e["target_id"]);
    let options = &e["options"];
    let what = match ACTIONS.iter().find(|a| a.0 == code) {
        None => tf!("hizo algo que DisCol aún no conoce (acción {})", code),
        Some(&(_, _, phrase, kind)) => {
            let phrase = t!(phrase);
            let name = match kind {
                No => None,
                _ => match target.and_then(|t| side.name(kind, t)) {
                    Some(_) => target.map(|t| side.name_or_id(kind, t)),
                    None => changed_name(e)
                        .map(|n| match kind {
                            Channel => format!("#{n}"),
                            _ => n,
                        })
                        .or_else(|| {
                            target.map(|t| match kind {
                                User => side.name_or_id(kind, t),
                                _ => t.to_string(),
                            })
                        }),
                },
            };
            match name {
                Some(n) => format!("{phrase} {n}"),
                None if kind == User => tf!("{} alguien", phrase),
                None => phrase.to_owned(),
            }
        }
    };
    let mut details = extra(code, options, side);
    let changes = e["changes"].as_array().map_or(&[][..], Vec::as_slice);
    details.extend(
        changes
            .iter()
            .filter_map(|c| change(c, side))
            .take(MAX_CHANGES),
    );
    if changes.len() > MAX_CHANGES {
        details.push(tf!("y {} cambios más", changes.len() - MAX_CHANGES));
    }
    Some(Entry {
        id,
        time_ms: (id >> 22) + 1_420_070_400_000,
        user,
        who: user.map_or_else(|| "Discord".into(), |u| side.name_or_id(User, u)),
        what,
        reason: shown(&e["reason"]),
        details,
    })
}

/// Los detalles de `options`: cuántos, dónde y a quién.
fn extra(code: u32, o: &Value, side: &Side) -> Vec<String> {
    let mut out = Vec::new();
    // Discord manda los números como texto.
    let num = |key: &str| match &o[key] {
        Value::String(s) => s.parse::<u64>().ok(),
        v => v.as_u64(),
    };
    if let Some(n) = num("count") {
        let what = match code {
            26 | 27 => t!("Miembros"),
            _ => t!("Mensajes"),
        };
        out.push(format!("{what}: {n}"));
    }
    if let Some(n) = num("members_removed") {
        out.push(tf!("Miembros expulsados: {}", n));
    }
    if let Some(n) = num("delete_member_days") {
        out.push(tf!("Días sin conectarse: {}", n));
    }
    if let Some(c) = id_of(&o["channel_id"]) {
        out.push(tf!("Canal: {}", side.name_or_id(Channel, c)));
    }
    let rule = shown(&o["auto_moderation_rule_name"]);
    if !rule.is_empty() {
        out.push(tf!("Regla: {}", rule));
    }
    if let Some(id) = id_of(&o["id"]) {
        // Permisos de un canal: para un rol ("0") o un miembro ("1").
        let role = o["type"] == "0" || o["type"] == 0;
        let name = shown(&o["role_name"]);
        out.push(match (role, name.is_empty()) {
            (true, false) => tf!("Para el rol {}", name),
            (true, true) => tf!("Para el rol {}", side.name_or_id(Role, id)),
            (false, _) => tf!("Para {}", side.name_or_id(User, id)),
        });
    }
    out
}

/// «Nombre: antes → después».
fn change(c: &Value, side: &Side) -> Option<String> {
    let key = c["key"].as_str()?;
    let label = KEYS.iter().find(|k| k.0 == key).map(|k| t!(k.1));
    let (old, new) = (&c["old_value"], &c["new_value"]);
    if matches!(key, "permissions" | "allow" | "deny") {
        return permissions_change(label.unwrap_or(t!("Permisos")), key, old, new);
    }
    let label = match label {
        Some(l) => l.to_owned(),
        // Los comandos usan ids como clave; el resto, la clave tal cual.
        None => shown(&c["key"]),
    };
    if key.ends_with("_hash") {
        let what = match (old.is_null(), new.is_null()) {
            (true, false) => t!("puesto"),
            (false, true) => t!("quitado"),
            _ => t!("cambiado"),
        };
        return Some(format!("{label}: {what}"));
    }
    let (a, b) = (value(key, old, side), value(key, new, side));
    Some(match (a, b) {
        (Some(a), Some(b)) => format!("{label}: {a} → {b}"),
        (None, Some(b)) => format!("{label}: {b}"),
        (Some(a), None) => tf!("{}: {} → nada", label, a),
        (None, None) => label,
    })
}

fn value(key: &str, v: &Value, side: &Side) -> Option<String> {
    let level = |names: &[&str]| {
        let i = v.as_u64()? as usize;
        names.get(i).map(|s| t!(s).to_owned())
    };
    let named = match key {
        "verification_level" => level(&VERIFICATION_LEVELS),
        "explicit_content_filter" => level(&CONTENT_FILTERS),
        "default_message_notifications" => level(&NOTIFICATION_LEVELS),
        "color" => v.as_u64().map(|c| {
            if c == 0 {
                t!("sin color").into()
            } else {
                format!("#{c:06X}")
            }
        }),
        "owner_id" | "inviter_id" => id_of(v).map(|id| side.name_or_id(User, id)),
        _ if key.ends_with("channel_id") || key == "parent_id" => {
            id_of(v).map(|id| side.name_or_id(Channel, id))
        }
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let text = match v {
        Value::Null => return None,
        Value::Bool(true) => t!("sí").into(),
        Value::Bool(false) => t!("no").into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) if s.is_empty() => return None,
        Value::String(_) => shown(v),
        Value::Array(a) => {
            let kind = if key == "exempt_channels" {
                Channel
            } else {
                Role
            };
            let items: Vec<String> = a
                .iter()
                .filter_map(|x| match x {
                    Value::Object(o) => o.get("name").map(shown),
                    _ => id_of(x)
                        .map(|id| side.name_or_id(kind, id))
                        .or_else(|| x.as_str().map(|_| shown(x))),
                })
                .filter(|s| !s.is_empty())
                .collect();
            if items.is_empty() {
                return Some(
                    if a.is_empty() {
                        t!("ninguno")
                    } else {
                        t!("cambiado")
                    }
                    .into(),
                );
            }
            items.join(", ")
        }
        Value::Object(_) => t!("cambiado").into(),
    };
    Some(cut(&text, MAX_VALUE))
}

/// Los permisos que se añadieron y los que se quitaron.
fn permissions_change(label: &str, key: &str, old: &Value, new: &Value) -> Option<String> {
    let bits = |v: &Value| match v {
        Value::String(s) => s.parse::<u64>().unwrap_or(0),
        v => v.as_u64().unwrap_or(0),
    };
    let (old, new) = (bits(old), bits(new));
    let list = |mask: u64| -> Vec<&str> {
        PERMISSIONS
            .iter()
            .filter(|p| mask & (1 << p.0) != 0)
            .map(|p| t!(p.1))
            .collect()
    };
    let (added, removed) = (list(new & !old), list(old & !new));
    if old == new {
        return None;
    }
    let mut parts = Vec::new();
    for (names, gone) in [(added, false), (removed, true)] {
        if !names.is_empty() {
            let word = if key == "permissions" {
                let word = if gone { "quitados" } else { t!("añadidos") };
                format!("{label} {word}")
            } else if gone {
                format!("Ya no {}", label.to_lowercase())
            } else {
                label.to_owned()
            };
            parts.push(format!("{word}: {}", names.join(", ")));
        }
    }
    Some(if parts.is_empty() {
        tf!("{}: cambiados", label)
    } else {
        cut(&parts.join(". "), MAX_VALUE * 2)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(kind: Target, id: u64) -> Option<String> {
        match (kind, id) {
            (Channel, 30) => Some("general".into()),
            (Role, 40) => Some("Mods".into()),
            _ => None,
        }
    }

    fn page(entries: &str) -> Page {
        let body = format!(
            r#"{{"audit_log_entries":[{entries}],
            "users":[{{"id":"1","username":"ana","global_name":"Ana"}},
            {{"id":"2","username":"pepe"}}],
            "auto_moderation_rules":[{{"id":"70","name":"Malas"}}]}}"#
        );
        parse_page(body.as_bytes(), &names).unwrap()
    }

    fn one(entry: &str) -> Entry {
        page(entry).entries.remove(0)
    }

    #[test]
    fn tables_have_no_repeats() {
        for (i, a) in ACTIONS.iter().enumerate() {
            assert!(ACTIONS[i + 1..].iter().all(|b| b.0 != a.0), "{}", a.0);
        }
        for (i, k) in KEYS.iter().enumerate() {
            assert!(KEYS[i + 1..].iter().all(|b| b.0 != k.0), "{}", k.0);
        }
        assert!(PERMISSIONS.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn filters_go_in_the_query_not_in_the_route() {
        let q = Query {
            before: Some(5),
            user: Some(1),
            action: Some(22),
        };
        let r = get_page(9, q);
        assert_eq!(
            r.path,
            "/guilds/9/audit-logs?limit=50&before=5&user_id=1&action_type=22"
        );
        assert_eq!(r.route, get_page(9, Query::default()).route);
    }

    #[test]
    fn a_ban_says_who_whom_when_and_why() {
        let e = one(
            r#"{"id":"4194304","user_id":"1","target_id":"2","action_type":22,
            "reason":"spam","changes":[]}"#,
        );
        assert_eq!(e.who, "Ana");
        assert_eq!(e.what, "baneó a pepe");
        assert_eq!(e.reason, "spam");
        assert_eq!(e.time_ms, 1_420_070_400_001);
        assert!(e.details.is_empty());
    }

    #[test]
    fn targets_fall_back_to_changes_and_then_to_the_id() {
        let e = one(
            r#"{"id":"8","user_id":"1","target_id":"99","action_type":12,
            "changes":[{"key":"name","old_value":"viejo"}]}"#,
        );
        assert_eq!(e.what, "borró el canal #viejo");
        assert_eq!(e.details, ["Nombre: viejo → nada"]);
        let e = one(r#"{"id":"8","user_id":null,"target_id":"99","action_type":32}"#);
        assert_eq!(e.who, "Discord");
        assert_eq!(e.what, "borró el rol 99");
        let e = one(r#"{"id":"8","user_id":"1","target_id":"70","action_type":141}"#);
        assert_eq!(e.what, "editó la regla de AutoMod Malas");
        let e = one(r#"{"id":"8","user_id":"1","action_type":9999}"#);
        assert!(e.what.contains("9999"));
    }

    #[test]
    fn changes_are_readable() {
        let e = one(
            r##"{"id":"8","user_id":"1","target_id":"9","action_type":1,"changes":[
            {"key":"verification_level","old_value":0,"new_value":4},
            {"key":"system_channel_id","new_value":"30"},
            {"key":"icon_hash","old_value":"a"},
            {"key":"nsfw","old_value":false,"new_value":true},
            {"key":"color","old_value":0,"new_value":255},
            {"key":"$add","new_value":[{"id":"40","name":"Mods"}]},
            {"key":"exempt_roles","new_value":["40","41"]},
            {"key":"permissions","old_value":"2","new_value":"12"},
            {"key":"rara_x","new_value":{"a":1}}]}"##,
        );
        assert_eq!(
            e.details,
            [
                "Nivel de verificación: Ninguna → Máxima: teléfono verificado",
                "Canal de avisos: #general",
                "Icono: quitado",
                "Solo adultos: no → sí",
                "Color: sin color → #0000FF",
                "Roles añadidos: Mods",
                "Roles exentos: Mods, un rol borrado (41)",
                "Permisos añadidos: Banear, Administrador. Permisos quitados: Expulsar",
                "rara_x: cambiado",
            ]
        );
    }

    #[test]
    fn options_tell_where_and_how_many() {
        let e = one(r#"{"id":"8","user_id":"1","target_id":"2","action_type":72,
            "options":{"count":"3","channel_id":"30"}}"#);
        assert_eq!(e.what, "borró mensajes de pepe");
        assert_eq!(e.details, ["Mensajes: 3", "Canal: #general"]);
        let e = one(
            r#"{"id":"8","user_id":"1","target_id":"30","action_type":14,
            "options":{"id":"40","type":"0","role_name":"Mods"},
            "changes":[{"key":"deny","old_value":"0","new_value":"2048"}]}"#,
        );
        assert_eq!(e.what, "cambió los permisos del canal #general");
        assert_eq!(
            e.details,
            ["Para el rol Mods", "Denegados: Enviar mensajes"]
        );
    }

    #[test]
    fn a_full_page_may_have_more() {
        let e = r#"{"id":"8","user_id":"1","action_type":1}"#;
        assert!(!page(e).more);
        assert!(page(&[e; PAGE].join(",")).more);
        assert!(parse_page(b"{}", &names).is_none());
    }
}
