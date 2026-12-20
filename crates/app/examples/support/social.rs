//! Amigos, grupos de MD y bandeja falsos. Nunca salen del equipo.
//!
//! - `DL_MOCK_AMIGOS=<n>`: relaciones, dos grupos y `n` amigos de relleno
//!   (sin ella, la cuenta falsa es la de siempre).
//! - `DL_MOCK_BLOQUEADA=1`: Ana está bloqueada.
//! - `DL_MOCK_SOCIAL_FALLO=1`: todo cambio responde 403.
//! - `DL_MOCK_SOCIAL="3:page;4:tab=1;6:inbox=toggle"`: guion por segundos.
//!   Acciones: `page`, `tab=n`, `search=texto`, `add=usuario`, `do=qué:id`,
//!   `menu=chat:acción`, `user=id:qué`, `umenu=id`, `dialog=qué:id`,
//!   `text=…`, `inbox=qué:id`, `open=chat`, `reveal=última|id`. Personas y
//!   chats: `ana`, `rocky`, `carla`, `camila`, `carmen`, `grupo`, `grupo2`.

use std::time::Duration;

use serde_json::{Value, json};

use crate::ui::{self, SocialScript};
use crate::{
    ANA, CAMILA, CARLA, CARMEN, DM, GENERAL, ME, ROCKY, RUST, message_in, now_ms, snowflake, user,
};

pub const GROUP: u64 = DM + 50;
const GROUP2: u64 = DM + 51;
const TROLL: u64 = 100_000_000_000_000_007;
const EXTRA: u64 = 120_000_000_000_000_000;

fn friends() -> Option<u64> {
    std::env::var("DL_MOCK_AMIGOS").ok()?.parse().ok()
}

fn person(id: u64) -> Value {
    match id {
        ME => user(ME, "nico", "Nico"),
        ANA => user(ANA, "ana", "Ana"),
        ROCKY => user(ROCKY, "rocky_pal", "Rocky"),
        CARLA => user(CARLA, "carla", "Carla"),
        CAMILA => user(CAMILA, "camila", "Camila"),
        CARMEN => user(CARMEN, "carmen_g", "Carmen"),
        TROLL => user(TROLL, "spam_4ever", "Spamton"),
        _ => {
            let n = id % 10_000;
            let name = ["Lucía", "Mateo", "Sofía", "Hugo", "Valeria", "Leo", "Noa"];
            let name = name[(n % 7) as usize];
            user(id, &format!("amigo_{n}"), &format!("{name} {n}"))
        }
    }
}

fn group(id: u64) -> Value {
    let (name, owner, icon, people) = if id == GROUP {
        (
            json!("Partida del viernes"),
            ME,
            json!("c0ffee"),
            [ROCKY, ANA],
        )
    } else {
        (Value::Null, ROCKY, Value::Null, [ROCKY, CAMILA])
    };
    json!({ "id": id.to_string(), "type": 3, "name": name, "owner_id": owner.to_string(),
            "icon": icon, "recipients": people.map(person),
            "last_message_id": snowflake(now_ms() - 600_000, id % 10).to_string() })
}

/// Añade a `READY` las relaciones y los grupos.
pub fn ready(mut ready: Value) -> Value {
    let Some(extra) = friends() else {
        return ready;
    };
    let relation = |id: u64, kind: u8, nick: Option<&str>| json!({ "id": id.to_string(), "type": kind, "nickname": nick, "user": person(id) });
    let ana = if std::env::var_os("DL_MOCK_BLOQUEADA").is_some() {
        2
    } else {
        1
    };
    let mut list = vec![
        relation(ROCKY, 1, None),
        relation(ANA, ana, None),
        relation(CAMILA, 1, Some("Cami (trabajo)")),
        relation(CARLA, 3, None),
        relation(EXTRA + 9_999, 3, None),
        relation(CARMEN, 4, None),
        relation(TROLL, 2, None),
    ];
    list.extend((0..extra).map(|i| relation(EXTRA + i, 1, None)));
    ready["relationships"] = json!(list);
    if let Some(dms) = ready["private_channels"].as_array_mut() {
        dms.extend([group(GROUP), group(GROUP2)]);
    }
    if let Some(read) = ready["read_state"]["entries"].as_array_mut() {
        read.push(json!({ "id": GROUP.to_string(), "last_message_id": "1", "mention_count": 2 }));
        read.push(json!({ "id": GROUP2.to_string(), "last_message_id": snowflake(now_ms(), 0).to_string() }));
    }
    ready
}

/// Estados de los amigos, tras `READY`.
pub fn supplemental() -> Option<Value> {
    let extra = friends()?;
    let on = |id: u64, status: &str, activities: Value| {
        json!({ "user_id": id.to_string(), "status": status,
        "client_status": { (if id == CAMILA { "mobile" } else { "desktop" }): status }, "activities": activities })
    };
    let mut list = vec![
        on(ROCKY, "online", json!([crate::mock_game()])),
        on(
            ANA,
            "dnd",
            json!([{ "type": 4, "name": "Custom Status", "state": "En una reunión" }]),
        ),
        on(CAMILA, "idle", json!([crate::mock_song()])),
    ];
    list.extend(
        (0..extra)
            .filter(|i| i % 3 == 0)
            .map(|i| on(EXTRA + i, "online", json!([]))),
    );
    Some(
        json!({ "t": "READY_SUPPLEMENTAL", "d": { "guilds": [], "merged_presences": { "friends": list } } }),
    )
}

fn mentions(line: &str) -> Value {
    let everyone = !line.contains("everyone=false");
    let first = !line.contains("before=");
    let texts = [
        (
            RUST,
            ANA,
            "<@100000000000000001> ¿puedes mirar el **PR** cuando tengas un rato?",
        ),
        (
            GENERAL,
            ROCKY,
            "@everyone esta noche hay partida a las 22:00 en la sala común, traed algo de beber y los dados",
        ),
        (
            GROUP,
            ANA,
            "<@100000000000000001> ||el final es buenísimo||",
        ),
        (DM, ROCKY, "Pásame tu correo, el mío es rocky@example.com"),
        (
            RUST,
            CARLA,
            "<@100000000000000001> gracias por la ayuda con <#300000000000000011>",
        ),
    ];
    let (from, n) = if first { (0, 25) } else { (25, 8) };
    (from..from + n)
        .map(|i| (i, texts[i as usize % texts.len()]))
        .filter(|(_, t)| everyone || !t.2.starts_with("@everyone"))
        .map(|(i, (ch, who, text))| {
            message_in(
                ch,
                snowflake(now_ms() / 60_000 * 60_000 - i * 5_400_000, i),
                person(who),
                text,
                json!({}),
            )
        })
        .collect()
}

fn around(channel: u64, id: u64) -> Value {
    let ms = 1_420_070_400_000 + (id >> 22);
    (0..50u64)
        .rev()
        .map(|i| {
            if i == 25 {
                message_in(
                    channel,
                    id,
                    person(ANA),
                    "<@100000000000000001> este es el mensaje de la mención",
                    json!({}),
                )
            } else {
                let who = [ROCKY, ANA, ME][i as usize % 3];
                message_in(
                    channel,
                    snowflake(ms + i * 60_000 - 25 * 60_000, i),
                    person(who),
                    &format!("Contexto {i} de la conversación"),
                    json!({}),
                )
            }
        })
        .collect()
}

fn last_three(channel: u64) -> Value {
    let lines = [
        (ANA, "Entonces quedamos el viernes, ¿no?"),
        (ROCKY, "Sí, yo llevo la pizza"),
        (TROLL, "compra criptomonedas"),
    ];
    (0..3u64)
        .rev()
        .map(|i| {
            let (who, text) = lines[i as usize];
            message_in(
                channel,
                snowflake(now_ms() - 600_000 + i * 1000, i),
                person(who),
                text,
                json!({}),
            )
        })
        .collect()
}

/// La respuesta a una petición social, con su estado.
pub fn answer(line: &str, sent: &[u8]) -> Option<(&'static str, String)> {
    friends()?;
    let mut words = line.split(' ');
    let (method, full) = (words.next()?, words.next()?);
    let path = full.split('?').next()?;
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let sent: Value = serde_json::from_slice(sent).unwrap_or_default();
    let group_id = |id: &str| id.parse().ok().filter(|&id| id == GROUP || id == GROUP2);
    let body = match (method, parts.as_slice()) {
        ("GET", ["users", "@me", "mentions"]) => {
            std::thread::sleep(Duration::from_millis(400));
            mentions(full)
        }
        ("GET", ["channels", ch, "messages"]) if full.contains("around=") => {
            let id = full
                .split("around=")
                .nth(1)?
                .split('&')
                .next()?
                .parse()
                .ok()?;
            around(ch.parse().ok()?, id)
        }
        ("GET", ["channels", ch, "messages"]) if full.ends_with("limit=3") => {
            last_three(ch.parse().ok()?)
        }
        ("GET", ["channels", ch, "messages"])
            if group_id(ch).is_some() && !full.contains("before=") =>
        {
            last_three(ch.parse().ok()?)
        }
        ("POST", ["users", "@me", "relationships"]) => {
            let name = sent["username"].as_str().unwrap_or("");
            eprintln!("mock: solicitud a {name}");
            match name {
                "captcha" => {
                    return Some(("400 Bad Request", r#"{"captcha_key":["captcha-required"],"captcha_sitekey":"mock","captcha_service":"hcaptcha"}"#.into()));
                }
                "nadie" => {
                    return Some((
                        "400 Bad Request",
                        r#"{"message":"No users with DiscordTag exist","code":80004}"#.into(),
                    ));
                }
                _ => json!({}),
            }
        }
        (_, ["users", "@me", "relationships", _])
        | ("DELETE", ["users", "@me", "mentions", _])
        | (_, ["channels", _, "recipients", _]) => json!({}),
        ("POST", ["users", "@me", "channels"]) if sent["recipients"].as_array()?.len() > 1 => {
            let people: Vec<Value> = sent["recipients"]
                .as_array()?
                .iter()
                .filter_map(|id| Some(person(id.as_str()?.parse().ok()?)))
                .collect();
            json!({ "id": (DM + 60).to_string(), "type": 3, "name": null, "icon": null,
                    "owner_id": ME.to_string(), "recipients": people, "last_message_id": null })
        }
        ("PATCH", ["channels", id]) if group_id(id).is_some() || *id == (DM + 60).to_string() => {
            let mut g = group(group_id(id).unwrap_or(GROUP));
            g["id"] = json!(id);
            for (k, v) in sent.as_object()? {
                let k = if k == "owner" { "owner_id" } else { k };
                g[k] = if k == "icon" && v.is_string() {
                    json!("1c1")
                } else {
                    v.clone()
                };
            }
            g
        }
        ("DELETE", ["channels", id]) if group_id(id).is_some() => json!({}),
        _ => return None,
    };
    if method != "GET" {
        eprintln!("mock: {method} {full}");
        if std::env::var_os("DL_MOCK_SOCIAL_FALLO").is_some() {
            return Some((
                "403 Forbidden",
                r#"{"message":"Missing Permissions","code":50013}"#.into(),
            ));
        }
    }
    Some(("200 OK", body.to_string()))
}

fn id_of(name: &str) -> u64 {
    match name {
        "ana" => ANA,
        "rocky" => ROCKY,
        "carla" => CARLA,
        "camila" => CAMILA,
        "carmen" => CARMEN,
        "troll" => TROLL,
        "grupo" => GROUP,
        "grupo2" => GROUP2,
        "md" => DM,
        "general" => GENERAL,
        n => n.parse().unwrap_or(0),
    }
}

/// Con alias, el id en texto; lo demás tal cual.
fn arg(text: &'static str) -> &'static str {
    match id_of(text) {
        id if id != 0 && text.parse::<u64>().is_err() => id.to_string().leak(),
        _ => text,
    }
}

/// `DL_MOCK_SOCIAL`: pasos «segundo:acción=argumento» separados por «;».
pub fn script() {
    // Una fuga por arranque, solo aquí: el guion dura lo que la app falsa.
    let Ok(text) = std::env::var("DL_MOCK_SOCIAL") else {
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
        let (what, value) = step.split_once('=').unwrap_or((step, ""));
        let (a, b) = value.split_once(':').unwrap_or((value, ""));
        let todo = match what {
            "page" | "group" => SocialScript::Friends(what, ""),
            "tab" => SocialScript::Friends("tab", a),
            "search" => SocialScript::Search(value),
            "add" => SocialScript::AddFriend(value),
            "do" => SocialScript::Friends(a, arg(b)),
            "menu" => SocialScript::Menu(id_of(a), b.parse().unwrap_or(0)),
            "user" => SocialScript::User(id_of(a), b),
            "umenu" => SocialScript::UserMenu(id_of(a), 700.0, 260.0),
            "dialog" => SocialScript::Dialog(a, arg(b)),
            "text" => SocialScript::Text(value),
            "inbox" => SocialScript::Inbox(a, arg(b)),
            "reveal" => SocialScript::Reveal(id_of(a)),
            "open" => {
                let ch = id_of(a);
                slint::Timer::single_shot(Duration::from_secs_f32(at), move || {
                    ui::show_channel(ch);
                });
                continue;
            }
            _ => continue,
        };
        slint::Timer::single_shot(Duration::from_secs_f32(at), move || ui::social_script(todo));
    }
}
