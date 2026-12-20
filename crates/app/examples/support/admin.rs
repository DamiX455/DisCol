//! Respuestas falsas de los ajustes del servidor, AutoMod, auditoría y
//! perfil por servidor. Nunca salen del equipo.
//!
//! - `DL_MOCK_NITRO=1`: la cuenta tiene Nitro.
//! - `DL_MOCK_APODOS=1`: apodos y avatares de servidor (propios y ajenos).
//! - `DL_MOCK_ADMIN_FALLO=1`: todo cambio responde 403.
//! - `DL_MOCK_ADMIN="8:menu=40;10:section=2"`: guion por segundos.

use std::time::Duration;

use serde_json::{Value, json};

use crate::ui::{self, AdminScript};
use crate::{ANA, CARLA, GENERAL, GUILD, ME, ROCKY, RUST, VOICE, now_ms, snowflake, user};

const RULE: u64 = 800_000_000_000_000_000;
const MODS: &str = "700000000000000001";

/// Nuestro apodo guardado (la app vuelve a leer el perfil tras guardar).
static MY_NICK: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn on(name: &str) -> bool {
    std::env::var_os(name).is_some()
}

/// Apodo y avatar de servidor de quien los tenga.
pub fn dress(member: &mut Value) {
    if !on("DL_MOCK_APODOS") {
        return;
    }
    let id = member["user"]["id"].as_str().and_then(|i| i.parse().ok());
    let (nick, avatar) = match id {
        Some(ME) => ("Nico (jefe)", "5e4401"),
        Some(ANA) => ("Ana la Crustácea", "5e4402"),
        Some(ROCKY) => ("Rocky 🪨", "5e4403"),
        _ => return,
    };
    member["nick"] = json!(nick);
    member["avatar"] = json!(avatar);
}

/// Nuestro miembro en `READY`.
pub fn ready(mut ready: Value) -> Value {
    if on("DL_MOCK_APODOS") {
        let mut me =
            json!({ "user": { "id": ME.to_string() }, "user_id": ME.to_string(), "roles": [] });
        dress(&mut me);
        ready["merged_members"] = json!([[me]]);
    }
    ready
}

/// `GET /users/{yo}/profile?…&guild_id=`.
pub fn profile(line: &str, global: String) -> String {
    let mut v: Value = serde_json::from_str(&global).unwrap_or_default();
    if on("DL_MOCK_NITRO") {
        v["premium_type"] = json!(2);
    }
    if line.contains("guild_id=") {
        let mut m = json!({ "user": { "id": ME.to_string() }, "nick": null, "avatar": null, "banner": null, "bio": "" });
        dress(&mut m);
        if let Some(nick) = MY_NICK.lock().unwrap().as_ref() {
            m["nick"] = json!(nick);
        }
        v["guild_member"] = m;
        v["guild_member_profile"] =
            json!({ "guild_id": GUILD.to_string(), "bio": "", "pronouns": "", "banner": null });
    }
    v.to_string()
}

fn rule(n: u64, name: &str, kind: u32, meta: Value, actions: Value, enabled: bool) -> Value {
    json!({
        "id": (RULE + n).to_string(), "guild_id": GUILD.to_string(), "creator_id": ANA.to_string(),
        "name": name, "event_type": 1, "trigger_type": kind, "trigger_metadata": meta,
        "actions": actions, "enabled": enabled, "exempt_roles": [MODS], "exempt_channels": []
    })
}

fn rules() -> Vec<Value> {
    let block = json!({ "type": 1, "metadata": { "custom_message": "Aquí no, gracias." } });
    vec![
        rule(
            1,
            "Estafas y enlaces raros",
            1,
            json!({ "keyword_filter": ["*nitro gratis*", "steamcomunity*", "airdrop"],
                    "regex_patterns": ["(?i)gr[a4]tis\\s+nitr[o0]"], "allow_list": ["nitro de la moto"] }),
            json!([block, { "type": 2, "metadata": { "channel_id": RUST.to_string() } },
                   { "type": 3, "metadata": { "duration_seconds": 600 } }]),
            true,
        ),
        rule(
            2,
            "Demasiadas menciones",
            5,
            json!({ "mention_total_limit": 8, "mention_raid_protection_enabled": true }),
            json!([block]),
            true,
        ),
        rule(3, "Spam", 3, json!({}), json!([block]), false),
    ]
}

fn invite(code: &str, channel: &str, uses: u64, max: u64, age: u64) -> Value {
    json!({ "code": code, "uses": uses, "max_uses": max, "max_age": age, "temporary": false,
            "created_at": "2026-12-18T08:00:00+00:00",
            "channel": { "id": GENERAL.to_string(), "name": channel, "type": 0 },
            "inviter": user(ANA, "ana", "Ana") })
}

fn query(line: &str, key: &str) -> Option<u64> {
    let path = line.split(' ').nth(1)?;
    path.split(['?', '&'])
        .find_map(|p| p.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
}

fn bans(after: u64) -> Value {
    let reason = |i: u64| match i % 3 {
        0 => json!("Spam de criptomonedas en varios canales"),
        1 => Value::Null,
        _ => json!("Insultos repetidos tras dos avisos"),
    };
    (0..64u64)
        .map(|i| (110_000_000_000_000_000 + i, i))
        .filter(|b| b.0 > after)
        .take(50)
        .map(|(id, i)| json!({ "user": user(id, &format!("troll_{i}"), &format!("Trol {i}")), "reason": reason(i) }))
        .collect()
}

/// 120 entradas, una cada media hora, de lo más nuevo a lo más viejo.
fn audit(line: &str) -> Value {
    let (who, what) = (query(line, "user_id"), query(line, "action_type"));
    let before = query(line, "before").unwrap_or(u64::MAX);
    let start = now_ms() / 1_800_000 * 1_800_000;
    let entry = |i: u64| {
        let by = [ANA, ME, ROCKY][i as usize % 3];
        let (action, mut e) = match i % 8 {
            0 => (
                22,
                json!({ "target_id": CARLA.to_string(), "reason": "Spam de criptomonedas" }),
            ),
            1 => (
                11,
                json!({ "target_id": RUST.to_string(), "changes": [
                    { "key": "name", "old_value": "código", "new_value": "rust" },
                    { "key": "rate_limit_per_user", "old_value": 0, "new_value": 10 }] }),
            ),
            2 => (
                25,
                json!({ "target_id": CARLA.to_string(), "changes": [
                    { "key": "$add", "new_value": [{ "id": "700000000000000003", "name": "Artistas" }] }] }),
            ),
            3 => (
                72,
                json!({ "target_id": CARLA.to_string(),
                        "options": { "count": "3", "channel_id": GENERAL.to_string() } }),
            ),
            4 => (
                24,
                json!({ "target_id": CARLA.to_string(), "reason": "Que se calme un rato", "changes": [
                    { "key": "communication_disabled_until", "new_value": "2026-12-18T20:00:00+00:00" }] }),
            ),
            5 => (
                1,
                json!({ "target_id": GUILD.to_string(), "changes": [
                    { "key": "verification_level", "old_value": 1, "new_value": 2 }] }),
            ),
            6 => (
                40,
                json!({ "changes": [{ "key": "code", "new_value": "cueva2" },
                    { "key": "max_age", "new_value": 86_400 }] }),
            ),
            _ => (
                31,
                json!({ "target_id": MODS, "changes": [
                    { "key": "permissions", "old_value": "0", "new_value": "1099511627782" }] }),
            ),
        };
        e["id"] = json!(snowflake(start - i * 1_800_000, i).to_string());
        e["user_id"] = json!(by.to_string());
        e["action_type"] = json!(action);
        (by, action, e)
    };
    let entries: Vec<Value> = (0..120)
        .map(entry)
        .filter(|(by, action, e)| {
            let id: u64 = e["id"].as_str().and_then(|i| i.parse().ok()).unwrap_or(0);
            id < before && who.is_none_or(|w| w == *by) && what.is_none_or(|w| w == *action)
        })
        .take(50)
        .map(|x| x.2)
        .collect();
    json!({ "audit_log_entries": entries,
            "users": [user(ANA, "ana", "Ana"), user(ROCKY, "rocky_pal", "Rocky"),
                      user(ME, "nico", "Nico"), user(CARLA, "carla", "Carla")] })
}

/// La respuesta a una petición de ajustes del servidor, con su estado.
pub fn answer(line: &str, sent: &[u8]) -> Option<(&'static str, String)> {
    let mut words = line.split(' ');
    let (method, path) = (words.next()?, words.next()?);
    let path = path.split('?').next()?;
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let sent: Value = serde_json::from_slice(sent).unwrap_or_default();
    let body = match (method, parts.as_slice()) {
        ("GET", ["guilds", _]) | ("PATCH", ["guilds", _]) => {
            let mut g = json!({
                "id": parts[1], "name": "Cueva Rust", "icon": "c0ffee",
                "system_channel_id": GENERAL.to_string(), "system_channel_flags": 0,
                "afk_channel_id": VOICE.to_string(), "afk_timeout": 300, "verification_level": 1,
                "explicit_content_filter": 1, "default_message_notifications": 1, "features": []
            });
            if method == "PATCH" {
                // Como «Editar servidor»: solo se contesta lo enviado.
                for (k, v) in sent.as_object()? {
                    g[k] = v.clone();
                }
                if sent["icon"].is_string() {
                    g["icon"] = json!("1c1");
                }
            }
            g
        }
        ("GET", ["guilds", _, "bans"]) => bans(query(line, "after").unwrap_or(0)),
        ("GET", ["guilds", _, "invites"]) => json!([
            invite("cueva2026", "anuncios", 37, 0, 0),
            invite("rustaceos", "general", 4, 10, 604_800),
            invite("unaVez", "rust", 0, 1, 86_400),
        ]),
        ("GET", ["guilds", _, "audit-logs"]) => audit(line),
        ("GET", ["guilds", _, "auto-moderation", "rules"]) => rules().into(),
        ("POST", ["guilds", _, "auto-moderation", "rules"]) => {
            let mut r = sent;
            r["id"] = json!((RULE + 9).to_string());
            r
        }
        ("PATCH", ["guilds", _, "auto-moderation", "rules", id]) => {
            let mut r = rules().into_iter().find(|r| r["id"] == **id)?;
            for (k, v) in sent.as_object()? {
                r[k] = v.clone();
            }
            r
        }
        ("PATCH", ["guilds", _, "members", "@me"]) => {
            let mut m = json!({ "user": user(ME, "nico", "Nico"), "roles": [], "avatar": null });
            dress(&mut m);
            if let Some(nick) = sent["nick"].as_str() {
                m["nick"] = json!(nick);
                *MY_NICK.lock().unwrap() = Some(nick.to_owned());
            }
            if sent.get("avatar").is_some() {
                m["avatar"] = if sent["avatar"].is_string() {
                    json!("5e4409")
                } else {
                    Value::Null
                };
            }
            m
        }
        ("PATCH", ["guilds", _, "profile", "@me"]) => sent,
        ("DELETE", ["guilds", _, "bans", _])
        | ("DELETE", ["guilds", _, "auto-moderation", "rules", _])
        | ("DELETE", ["invites", _]) => json!({}),
        _ => return None,
    };
    if method != "GET" {
        eprintln!("mock: {method} {path}");
        if on("DL_MOCK_ADMIN_FALLO") {
            return Some((
                "403 Forbidden",
                r#"{"message":"Missing Permissions","code":50013}"#.into(),
            ));
        }
    }
    Some(("200 OK", body.to_string()))
}

/// `DL_MOCK_ADMIN`: pasos «segundo:acción=argumento» separados por «;».
/// `menu=40|41` abre desde el menú; `text-nick=…` escribe en un campo.
pub fn script() {
    // Una fuga por arranque, solo aquí: el guion dura lo que la app falsa.
    let Ok(text) = std::env::var("DL_MOCK_ADMIN") else {
        return;
    };
    let text: &'static str = text.leak();
    for step in text.split(';') {
        let Some((at, step)) = step.split_once(':') else {
            continue;
        };
        let Ok(at) = at.trim().parse::<f32>() else {
            continue;
        };
        let (what, arg) = step.split_once('=').unwrap_or((step, ""));
        slint::Timer::single_shot(Duration::from_secs_f32(at), move || {
            ui::admin_script(match what.strip_prefix("text-") {
                Some(field) => AdminScript::Type(field, arg),
                None if what == "menu" => AdminScript::Menu(GUILD, arg.parse().unwrap_or(40)),
                None => AdminScript::Do(what, arg),
            });
        });
    }
}
