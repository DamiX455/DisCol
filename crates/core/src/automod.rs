//! Reglas de AutoMod: lectura, formulario y peticiones. Sin red.
//!
//! La regla leída se guarda cruda y al editar solo se tocan las claves que
//! el usuario cambió: los campos, acciones y exenciones que esta app no
//! conoce se devuelven a Discord como llegaron.

use crate::guild_ops::request;
use crate::guild_settings::{id_of, ids_of, shown};
use crate::rest::{Method, Request, route_of};
use serde_json::{Map, Value, json};

/// Tipos de regla (`trigger_type`).
pub const KEYWORD: u32 = 1;
pub const SPAM: u32 = 3;
pub const PRESET: u32 = 4;
pub const MENTIONS: u32 = 5;
pub const PROFILE: u32 = 6;
/// Los que se pueden crear, con el máximo de reglas por servidor.
pub const KINDS: [(u32, &str, usize); 5] = [
    (KEYWORD, "Palabras clave", 6),
    (SPAM, "Posible spam", 1),
    (PRESET, "Listas predefinidas", 1),
    (MENTIONS, "Menciones masivas", 1),
    (PROFILE, "Palabras en el perfil", 1),
];
pub const PRESETS: [&str; 3] = [
    "Groserías y palabrotas",
    "Contenido sexual",
    "Insultos y ofensas",
];
/// Duraciones de aislamiento que se ofrecen (segundos).
pub const TIMEOUTS: [(u32, &str); 6] = [
    (60, "1 minuto"),
    (300, "5 minutos"),
    (600, "10 minutos"),
    (3600, "1 hora"),
    (86_400, "1 día"),
    (604_800, "1 semana"),
];

const MAX_TIMEOUT: u32 = 2_419_200;
const MAX_WORDS: usize = 1000;
const MAX_WORD: usize = 60;
const MAX_REGEX: usize = 10;
const MAX_REGEX_CHARS: usize = 260;
const MAX_MENTIONS: u32 = 50;
pub const MAX_RULE_NAME: usize = 100;
pub const MAX_BLOCK_MESSAGE: usize = 150;
pub const MAX_EXEMPT_ROLES: usize = 20;
pub const MAX_EXEMPT_CHANNELS: usize = 50;

/// Acciones (`type`).
const BLOCK: u64 = 1;
const ALERT: u64 = 2;
const TIMEOUT: u64 = 3;
const BLOCK_PROFILE: u64 = 4;

pub fn kind_label(kind: u32) -> &'static str {
    KINDS
        .iter()
        .find(|k| k.0 == kind)
        .map_or(t!("Regla de otro tipo"), |k| t!(k.1))
}

fn block_type(kind: u32) -> u64 {
    if kind == PROFILE {
        BLOCK_PROFILE
    } else {
        BLOCK
    }
}

/// Las reglas que pueden aislar al autor.
pub fn can_timeout(kind: u32) -> bool {
    matches!(kind, KEYWORD | MENTIONS)
}

pub fn has_words(kind: u32) -> bool {
    matches!(kind, KEYWORD | PROFILE)
}

pub fn has_allow_list(kind: u32) -> bool {
    matches!(kind, KEYWORD | PRESET | PROFILE)
}

/// Una regla tal como la mandó Discord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub id: u64,
    raw: Value,
}

/// Lo que se edita. Las listas de palabras son texto: una por línea (o
/// separadas por comas).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub kind: u32,
    pub name: String,
    pub enabled: bool,
    pub words: String,
    pub allow: String,
    pub regex: String,
    pub presets: [bool; 3],
    pub mentions: u32,
    pub raid: bool,
    pub block: bool,
    pub block_message: String,
    pub alert: Option<u64>,
    /// Segundos; 0: no aislar.
    pub timeout: u32,
    pub exempt_roles: Vec<u64>,
    pub exempt_channels: Vec<u64>,
}

impl Draft {
    /// Una regla nueva con valores razonables.
    pub fn new(kind: u32) -> Self {
        Draft {
            kind,
            name: kind_label(kind).to_owned(),
            enabled: true,
            presets: [kind == PRESET; 3],
            mentions: 20,
            block: true,
            ..Draft::default()
        }
    }
}

fn texts(v: &Value) -> Vec<&str> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

impl Rule {
    fn from_value(raw: Value) -> Option<Self> {
        Some(Rule {
            id: id_of(&raw["id"])?,
            raw,
        })
    }

    pub fn kind(&self) -> u32 {
        self.raw["trigger_type"].as_u64().unwrap_or(0) as u32
    }

    pub fn enabled(&self) -> bool {
        self.raw["enabled"].as_bool().unwrap_or(false)
    }

    pub fn name(&self) -> String {
        shown(&self.raw["name"])
    }

    fn action(&self, kind: u64) -> Option<&Value> {
        self.raw["actions"]
            .as_array()?
            .iter()
            .find(|a| a["type"] == kind)
    }

    /// «Palabras clave · 12 palabras · bloquea, avisa, aísla».
    pub fn summary(&self) -> String {
        let meta = &self.raw["trigger_metadata"];
        let mut out = kind_label(self.kind()).to_owned();
        let count = |key: &str| meta[key].as_array().map_or(0, Vec::len);
        let mut part = |n: usize, one: &str, many: &str| {
            if n > 0 {
                out.push_str(&format!(" · {n} {}", if n == 1 { one } else { many }));
            }
        };
        part(count("keyword_filter"), t!("palabra"), t!("palabras"));
        part(count("regex_patterns"), t!("expresión"), t!("expresiones"));
        part(count("presets"), t!("lista"), t!("listas"));
        if self.kind() == MENTIONS {
            part(
                meta["mention_total_limit"].as_u64().unwrap_or(0) as usize,
                t!("mención por mensaje"),
                t!("menciones por mensaje"),
            );
        }
        let acts: Vec<&str> = [
            (block_type(self.kind()), t!("bloquea")),
            (ALERT, t!("avisa")),
            (TIMEOUT, t!("aísla")),
        ]
        .into_iter()
        .filter(|(t, _)| self.action(*t).is_some())
        .map(|a| a.1)
        .collect();
        if !acts.is_empty() {
            out.push_str(" · ");
            out.push_str(&acts.join(", "));
        }
        out
    }

    pub fn draft(&self) -> Draft {
        let meta = &self.raw["trigger_metadata"];
        let presets = meta["presets"].as_array();
        let kind = self.kind();
        let block = self.action(block_type(kind));
        Draft {
            kind,
            name: self.raw["name"].as_str().unwrap_or("").to_owned(),
            enabled: self.enabled(),
            words: texts(&meta["keyword_filter"]).join("\n"),
            allow: texts(&meta["allow_list"]).join("\n"),
            regex: texts(&meta["regex_patterns"]).join("\n"),
            presets: [1, 2, 3].map(|n| presets.is_some_and(|p| p.iter().any(|x| *x == n))),
            mentions: meta["mention_total_limit"].as_u64().unwrap_or(0) as u32,
            raid: meta["mention_raid_protection_enabled"]
                .as_bool()
                .unwrap_or(false),
            block: block.is_some(),
            block_message: block
                .and_then(|b| b["metadata"]["custom_message"].as_str())
                .unwrap_or("")
                .to_owned(),
            alert: self
                .action(ALERT)
                .and_then(|a| id_of(&a["metadata"]["channel_id"])),
            timeout: self
                .action(TIMEOUT)
                .and_then(|a| a["metadata"]["duration_seconds"].as_u64())
                .unwrap_or(0) as u32,
            exempt_roles: ids_of(&self.raw["exempt_roles"]),
            exempt_channels: ids_of(&self.raw["exempt_channels"]),
        }
    }
}

fn rules_path(guild: u64) -> String {
    format!("/guilds/{guild}/auto-moderation/rules")
}

/// Petición sobre una regla: un bucket por servidor, no por regla.
fn rule_request(method: Method, guild: u64, rule: u64, body: Option<Value>) -> Request {
    let base = rules_path(guild);
    Request {
        route: route_of(method, &format!("{base}/0")),
        ..request(method, format!("{base}/{rule}"), body)
    }
}

pub fn get_rules(guild: u64) -> Request {
    request(Method::Get, rules_path(guild), None)
}

pub fn parse_rules(body: &[u8]) -> Option<Vec<Rule>> {
    let v: Vec<Value> = serde_json::from_slice(body).ok()?;
    Some(v.into_iter().filter_map(Rule::from_value).collect())
}

pub fn parse_rule(body: &[u8]) -> Option<Rule> {
    Rule::from_value(serde_json::from_slice(body).ok()?)
}

pub fn delete_rule(guild: u64, rule: u64) -> Request {
    rule_request(Method::Delete, guild, rule, None)
}

pub fn toggle_rule(guild: u64, rule: u64, enabled: bool) -> Request {
    let body = json!({ "enabled": enabled });
    rule_request(Method::Patch, guild, rule, Some(body))
}

/// Los tipos que aún caben en el servidor.
pub fn creatable(rules: &[Rule]) -> Vec<u32> {
    KINDS
        .iter()
        .filter(|k| rules.iter().filter(|r| r.kind() == k.0).count() < k.2)
        .map(|k| k.0)
        .collect()
}

/// Palabras escritas. Una línea igual a una de `old` se conserva entera
/// aunque lleve comas; las demás se separan por comas.
fn words(text: &str, old: &[&str], max: usize, what: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = if old.contains(&line) {
            vec![line]
        } else {
            line.split(',').map(str::trim).collect()
        };
        for p in parts.into_iter().filter(|p| !p.is_empty()) {
            if p.chars().count() > MAX_WORD && !old.contains(&p) {
                return Err(tf!(
                    "Cada una de las {} puede tener hasta {} caracteres.",
                    what,
                    MAX_WORD
                ));
            }
            if !out.iter().any(|o| o == p) {
                out.push(p.to_owned());
            }
        }
    }
    if out.len() > max {
        return Err(tf!("Hay demasiadas {}: el máximo es {}.", what, max));
    }
    Ok(out)
}

fn check(d: &Draft) -> Result<(), String> {
    let n = d.name.trim().chars().count();
    if n == 0 || n > MAX_RULE_NAME {
        return Err(t!("Ponle a la regla un nombre de 1 a 100 caracteres.").into());
    }
    if d.block_message.chars().count() > MAX_BLOCK_MESSAGE {
        return Err(t!("El mensaje al bloquear tiene más de 150 caracteres.").into());
    }
    if d.timeout > MAX_TIMEOUT {
        return Err(t!("El aislamiento puede durar como mucho 4 semanas.").into());
    }
    if d.exempt_roles.len() > MAX_EXEMPT_ROLES {
        return Err(t!("Puede haber hasta 20 roles exentos.").into());
    }
    if d.exempt_channels.len() > MAX_EXEMPT_CHANNELS {
        return Err(t!("Puede haber hasta 50 canales exentos.").into());
    }
    if d.kind == MENTIONS && !(1..=MAX_MENTIONS).contains(&d.mentions) {
        return Err(t!("El límite de menciones va de 1 a 50.").into());
    }
    if d.kind == PRESET && !d.presets.contains(&true) {
        return Err(t!("Elige al menos una lista predefinida.").into());
    }
    Ok(())
}

/// `trigger_metadata` con los cambios de `d` sobre el original.
fn metadata(raw: &Value, old: &Draft, d: &Draft) -> Result<Map<String, Value>, String> {
    let mut m = raw.as_object().cloned().unwrap_or_default();
    if has_words(d.kind) {
        if d.words != old.words {
            let before = texts(&raw["keyword_filter"]);
            let list = words(&d.words, &before, MAX_WORDS, t!("palabras bloqueadas"))?;
            m.insert("keyword_filter".into(), json!(list));
        }
        if d.regex != old.regex {
            let list: Vec<&str> = d
                .regex
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            if list.len() > MAX_REGEX {
                return Err(t!("Puede haber hasta 10 expresiones regulares.").into());
            }
            if list.iter().any(|l| l.chars().count() > MAX_REGEX_CHARS) {
                return Err(t!("Cada expresión regular puede tener hasta 260 caracteres.").into());
            }
            m.insert("regex_patterns".into(), json!(list));
        }
        let empty = |k: &str| {
            m.get(k)
                .and_then(Value::as_array)
                .is_none_or(|a| a.is_empty())
        };
        if empty("keyword_filter") && empty("regex_patterns") {
            return Err(t!("Escribe al menos una palabra o una expresión regular.").into());
        }
    }
    if has_allow_list(d.kind) && d.allow != old.allow {
        let max = if d.kind == PRESET { MAX_WORDS } else { 100 };
        let before = texts(&raw["allow_list"]);
        let list = words(&d.allow, &before, max, t!("palabras permitidas"))?;
        m.insert("allow_list".into(), json!(list));
    }
    if d.kind == PRESET && d.presets != old.presets {
        let mut list: Vec<Value> = raw["presets"].as_array().cloned().unwrap_or_default();
        list.retain(|x| !matches!(x.as_u64(), Some(1..=3)));
        list.extend((1..=3).filter(|n| d.presets[n - 1]).map(|n| json!(n)));
        m.insert("presets".into(), json!(list));
    }
    if d.kind == MENTIONS {
        if d.mentions != old.mentions {
            m.insert("mention_total_limit".into(), json!(d.mentions));
        }
        if d.raid != old.raid {
            m.insert("mention_raid_protection_enabled".into(), json!(d.raid));
        }
    }
    Ok(m)
}

/// Pone (con su metadato) o quita la acción `kind` de `list`.
fn set_action(list: &mut Vec<Value>, kind: u64, on: bool, meta: Option<(&str, Value)>) {
    if !on {
        list.retain(|a| a["type"] != kind);
        return;
    }
    let i = list
        .iter()
        .position(|a| a["type"] == kind)
        .unwrap_or_else(|| {
            list.push(json!({ "type": kind, "metadata": {} }));
            list.len() - 1
        });
    if let Some((key, value)) = meta {
        if !list[i]["metadata"].is_object() {
            list[i]["metadata"] = json!({});
        }
        list[i]["metadata"][key] = value;
    }
}

/// Las acciones con los cambios de `d`: las que esta app no conoce y sus
/// metadatos se quedan como estaban.
fn actions(raw: &Value, d: &Draft) -> Vec<Value> {
    let mut list = raw.as_array().cloned().unwrap_or_default();
    let block = block_type(d.kind);
    let text = d.block_message.trim();
    let text = match text {
        "" => Value::Null,
        t => json!(t),
    };
    let message = (block == BLOCK).then_some(("custom_message", text));
    set_action(&mut list, block, d.block, message);
    let channel = d.alert.map(|c| ("channel_id", json!(c.to_string())));
    set_action(&mut list, ALERT, d.alert.is_some(), channel);
    let isolate = d.timeout > 0 && can_timeout(d.kind);
    let duration = ("duration_seconds", json!(d.timeout));
    set_action(&mut list, TIMEOUT, isolate, Some(duration));
    list
}

fn same_actions(a: &Draft, b: &Draft) -> bool {
    (a.block, a.block_message.trim(), a.alert, a.timeout)
        == (b.block, b.block_message.trim(), b.alert, b.timeout)
}

/// Crea (`rule` = `None`) o edita una regla. `Ok(None)`: sin cambios.
pub fn save_rule(guild: u64, rule: Option<&Rule>, d: &Draft) -> Result<Option<Request>, String> {
    check(d)?;
    let old = rule.map_or_else(Draft::default, Rule::draft);
    let raw = rule.map_or(&Value::Null, |r| &r.raw);
    let acts = actions(&raw["actions"], d);
    if acts.is_empty() {
        return Err(t!("Elige al menos una acción: bloquear, avisar o aislar.").into());
    }
    let meta = metadata(&raw["trigger_metadata"], &old, d)?;
    let ids = |l: &[u64]| json!(l.iter().map(u64::to_string).collect::<Vec<_>>());
    let mut body = Map::new();
    if d.name.trim() != old.name.trim() {
        body.insert("name".into(), json!(d.name.trim()));
    }
    if d.enabled != old.enabled || rule.is_none() {
        body.insert("enabled".into(), json!(d.enabled));
    }
    if d.exempt_roles != old.exempt_roles {
        body.insert("exempt_roles".into(), ids(&d.exempt_roles));
    }
    if d.exempt_channels != old.exempt_channels {
        body.insert("exempt_channels".into(), ids(&d.exempt_channels));
    }
    if !meta.is_empty() && raw["trigger_metadata"].as_object() != Some(&meta) {
        body.insert("trigger_metadata".into(), meta.into());
    }
    if rule.is_none() || !same_actions(&old, d) {
        body.insert("actions".into(), acts.into());
    }
    if let Some(rule) = rule {
        return Ok((!body.is_empty())
            .then(|| rule_request(Method::Patch, guild, rule.id, Some(body.into()))));
    }
    body.insert("trigger_type".into(), json!(d.kind));
    // 1: al enviar un mensaje; 2: al cambiar el perfil.
    let event = if d.kind == PROFILE { 2 } else { 1 };
    body.insert("event_type".into(), json!(event));
    Ok(Some(request(
        Method::Post,
        rules_path(guild),
        Some(body.into()),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(json: &str) -> Rule {
        parse_rule(json.as_bytes()).unwrap()
    }

    fn body(r: Request) -> Value {
        serde_json::from_str(&r.body.unwrap()).unwrap()
    }

    fn created(d: &Draft) -> Value {
        body(save_rule(1, None, d).unwrap().unwrap())
    }

    fn keyword_rule() -> Rule {
        rule(
            r#"{"id":"9","name":"Malas","enabled":true,"trigger_type":1,"event_type":1,
            "trigger_metadata":{"keyword_filter":["uno","dos, tres"],"regex_patterns":["a+"],
            "allow_list":[],"futuro":{"x":1}},
            "actions":[{"type":1,"metadata":{"custom_message":"No","nuevo":7}},
            {"type":77,"metadata":{"y":2}}],
            "exempt_roles":["5"],"exempt_channels":[]}"#,
        )
    }

    #[test]
    fn parse_multiple_rules_and_exemptions() {
        let rules = parse_rules(
            br#"[{"id":"0"},{"id":"4","trigger_type":5,"enabled":true,
            "trigger_metadata":{"mention_total_limit":8},"exempt_roles":["7","bad"],
            "exempt_channels":["91"],"actions":[{"type":2,"metadata":{"channel_id":"8"}}]}]"#,
        )
        .unwrap();
        assert_eq!(rules.len(), 1);
        let d = rules[0].draft();
        assert_eq!(d.kind, 5);
        assert_eq!(d.exempt_roles, [7]);
        assert_eq!(d.exempt_channels, [91]);
        assert_eq!(d.alert, Some(8));
        assert!(rules[0].enabled());
        assert!(parse_rules(b"{}").is_none());
    }

    #[test]
    fn unchanged_rule_sends_nothing() {
        let r = keyword_rule();
        assert_eq!(save_rule(1, Some(&r), &r.draft()), Ok(None));
        assert_eq!(
            r.summary(),
            "Palabras clave · 2 palabras · 1 expresión · bloquea"
        );
    }

    #[test]
    fn editing_keeps_unknown_fields() {
        let r = keyword_rule();
        let mut d = r.draft();
        d.words.push_str("\ncuatro, cinco, uno");
        d.alert = Some(33);
        d.timeout = 60;
        d.exempt_roles.push(6);
        let req = save_rule(1, Some(&r), &d).unwrap().unwrap();
        assert_eq!(req.path, "/guilds/1/auto-moderation/rules/9");
        let b = body(req);
        // La palabra con coma no se parte; la repetida no se duplica.
        assert_eq!(
            b["trigger_metadata"],
            json!({"keyword_filter":["uno","dos, tres","cuatro","cinco"],
                "regex_patterns":["a+"],"allow_list":[],"futuro":{"x":1}})
        );
        assert_eq!(
            b["actions"],
            json!([{"type":1,"metadata":{"custom_message":"No","nuevo":7}},
                {"type":77,"metadata":{"y":2}},
                {"type":2,"metadata":{"channel_id":"33"}},
                {"type":3,"metadata":{"duration_seconds":60}}])
        );
        assert_eq!(b["exempt_roles"], json!(["5", "6"]));
        assert!(b.get("name").is_none() && b.get("exempt_channels").is_none());
    }

    #[test]
    fn removing_an_action_keeps_the_others() {
        let r = keyword_rule();
        let mut d = r.draft();
        d.block = false;
        let b = body(save_rule(1, Some(&r), &d).unwrap().unwrap());
        assert_eq!(b, json!({"actions":[{"type":77,"metadata":{"y":2}}]}));
    }

    #[test]
    fn creates_each_kind() {
        let mut d = Draft::new(KEYWORD);
        let e = save_rule(1, None, &d).unwrap_err();
        assert!(e.contains("al menos una palabra"));
        d.words = "spam*".into();
        let req = save_rule(1, None, &d).unwrap().unwrap();
        assert_eq!(req.method, Method::Post);
        let b = body(req);
        assert_eq!(b["trigger_type"], 1);
        assert_eq!(b["event_type"], 1);
        assert_eq!(b["trigger_metadata"], json!({"keyword_filter":["spam*"]}));

        assert!(created(&Draft::new(SPAM)).get("trigger_metadata").is_none());
        let b = created(&Draft::new(PRESET));
        assert_eq!(b["trigger_metadata"], json!({"presets":[1,2,3]}));
        let b = created(&Draft::new(MENTIONS));
        assert_eq!(b["trigger_metadata"], json!({"mention_total_limit":20}));
        let mut d = Draft::new(PROFILE);
        d.regex = "x".into();
        d.timeout = 60; // no vale en este tipo
        let b = created(&d);
        assert_eq!(b["event_type"], 2);
        assert_eq!(b["actions"], json!([{"type":4,"metadata":{}}]));
    }

    #[test]
    fn refuses_what_discord_would_refuse() {
        let bad = |f: fn(&mut Draft)| {
            let mut d = Draft::new(KEYWORD);
            d.words = "a".into();
            f(&mut d);
            save_rule(1, None, &d).is_err()
        };
        assert!(!bad(|_| ()));
        assert!(bad(|d| d.name.clear()));
        assert!(bad(|d| d.block = false));
        assert!(bad(|d| d.words = "x".repeat(61)));
        assert!(bad(|d| d.regex = "a\n".repeat(11)));
        assert!(bad(|d| d.exempt_roles = (1..=21).collect()));
        assert!(bad(|d| d.block_message = "x".repeat(151)));
        let mut d = Draft::new(MENTIONS);
        d.mentions = 51;
        assert!(save_rule(1, None, &d).is_err());
        let mut d = Draft::new(PRESET);
        d.presets = [false; 3];
        assert!(save_rule(1, None, &d).is_err());
    }

    #[test]
    fn full_kinds_are_not_creatable() {
        let spam = rule(r#"{"id":"1","trigger_type":3}"#);
        assert_eq!(creatable(&[spam]), [KEYWORD, PRESET, MENTIONS, PROFILE]);
        let toggle = toggle_rule(1, 2, false).body.unwrap();
        assert_eq!(toggle, r#"{"enabled":false}"#);
        assert_eq!(delete_rule(1, 2).route, delete_rule(1, 3).route);
    }
}
