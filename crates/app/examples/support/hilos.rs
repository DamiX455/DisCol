//! Hilos, foros y búsqueda de la app falsa: lo que respondería Discord y el
//! guion `DL_MOCK_HILOS`.
//!
//! Guion: pasos separados por comas, `<s>:<tipo>:<texto>`. Tipos: `h`
//! acción de hilos (`panel`, `tab=1`, `confirm`…), `m` menú de un canal
//! (`<canal>=<acción>`), `l` rellena el diálogo (`nombre=texto`), `f` abre
//! un foro (`f:`), `g` acción del foro (`tag=81`), `b` escribe en la
//! búsqueda, `c` acción de la búsqueda (`submit=0`) y `j` salta a un
//! mensaje (`<canal>=<mensaje>`). En los ids, `GENERAL`, `HILO`,
//! `ARCHIVADO`, `VIEJO` y `FORO` valen por los suyos; `+` es un espacio.
//! `DL_MOCK_HILOS_LENTO`: el índice no está listo las dos primeras veces.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::ui::{self, ThreadScript};
use crate::{
    ANA, ARCHIVED_THREAD, CARLA, FORUM_POST, FORUM_POST2, GENERAL, LOCKED_THREAD, ME, ROCKY, RUST,
    THREAD, message_in, now_ms, picture, snowflake, user,
};

const FORUM: u64 = 300_000_000_000_000_014;
/// Hilos archivados que solo salen en la lista.
const OLD: u64 = 300_000_000_000_000_060;
/// Mensaje que encuentra la búsqueda y no está en la página del canal.
fn far() -> u64 {
    snowflake(now_ms() / 86_400_000 * 86_400_000 - 40 * 86_400_000, 1)
}

/// Veces que se ha preguntado al índice.
static ASKED: AtomicU32 = AtomicU32::new(0);

fn people(i: u64) -> Value {
    match i % 4 {
        0 => user(ANA, "ana", "Ana"),
        1 => user(ROCKY, "rocky_pal", "Rocky"),
        2 => user(CARLA, "carla", "Carla"),
        _ => user(ME, "nico", "Nico"),
    }
}

#[allow(clippy::too_many_arguments)]
fn card(
    id: u64,
    parent: u64,
    name: &str,
    who: u64,
    messages: u32,
    hours: u64,
    archived: bool,
    extra: &Value,
) -> Value {
    let mut t = json!({
        "id": id.to_string(), "type": 11, "name": name, "parent_id": parent.to_string(),
        "guild_id": crate::GUILD.to_string(),
        "owner_id": people(who)["id"], "owner": { "user": people(who) },
        "message_count": messages, "total_message_sent": messages,
        "last_message_id": snowflake(now_ms() - hours * 3_600_000, 7).to_string(),
        "thread_metadata": { "archived": archived, "locked": id == LOCKED_THREAD,
                             "auto_archive_duration": 4320 }
    });
    if let (Value::Object(t), Value::Object(e)) = (&mut t, extra) {
        t.extend(e.clone());
    }
    t
}

fn threads(parent: u64) -> Vec<Value> {
    let none = json!({});
    if parent == FORUM {
        let tags = |v: &[&str]| json!({ "applied_tags": v });
        let mut out = vec![
            card(
                FORUM_POST2 + 100,
                FORUM,
                "Normas para preguntar (leer antes)",
                3,
                2,
                700,
                false,
                &json!({ "applied_tags": ["82"], "flags": 2 }),
            ),
            card(
                FORUM_POST,
                FORUM,
                "¿Cómo se mide la RAM?",
                0,
                14,
                1,
                false,
                &tags(&["81", "83"]),
            ),
            card(
                FORUM_POST2,
                FORUM,
                "Atajos de teclado",
                1,
                3,
                5,
                false,
                &tags(&["82"]),
            ),
        ];
        let names = [
            "La búsqueda no encuentra mensajes de ayer",
            "¿Se puede cambiar el tamaño del texto?",
            "Resuelto: el micrófono se oía bajo con unos auriculares concretos que no tenían nada que ver",
            "Propuesta: tema claro",
        ];
        for (i, name) in names.iter().enumerate() {
            let i = i as u64;
            let mut t = card(
                OLD + 10 + i,
                FORUM,
                name,
                i,
                i as u32 * 7,
                30 + i * 60,
                i >= 2,
                &tags(if i == 2 { &["81", "83", "84"] } else { &["81"] }),
            );
            if i == 2 {
                t["thread_metadata"]["locked"] = json!(true);
            }
            out.push(t);
        }
        return out;
    }
    if parent != GENERAL {
        return Vec::new();
    }
    let mut out = vec![
        card(
            THREAD,
            GENERAL,
            "Ideas para la versión 2",
            0,
            50,
            1,
            false,
            &none,
        ),
        card(
            LOCKED_THREAD,
            GENERAL,
            "Normas del servidor",
            1,
            8,
            20,
            false,
            &none,
        ),
        card(
            ARCHIVED_THREAD,
            GENERAL,
            "Quedada de noviembre",
            2,
            31,
            24 * 30,
            true,
            &none,
        ),
    ];
    for i in 0..30u64 {
        out.push(card(
            OLD + 20 + i,
            GENERAL,
            &format!("Hilo archivado {}", i + 1),
            i,
            (i * 3 % 17) as u32,
            24 * (31 + i),
            true,
            &none,
        ));
    }
    out
}

fn param<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let q = line.split(' ').nth(1)?.split_once('?')?.1;
    q.split('&').find_map(|p| {
        p.split_once('=')
            .and_then(|(k, v)| (k == name).then_some(v))
    })
}

fn num(s: Option<&str>) -> u64 {
    s.and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// El 202 de «índice no listo», las dos primeras veces.
fn not_ready() -> Option<(&'static str, String)> {
    let slow = std::env::var_os("DL_MOCK_HILOS_LENTO").is_some();
    (slow && ASKED.fetch_add(1, Ordering::Relaxed) < 2).then(|| {
        (
            "202 Accepted",
            json!({ "message": "Index not yet available. Try again later", "code": 110_000,
                    "documents_indexed": 0, "retry_after": 2 })
            .to_string(),
        )
    })
}

fn thread_search(line: &str, parent: u64) -> String {
    let mut list = threads(parent);
    if let Some(a) = param(line, "archived") {
        list.retain(|t| t["thread_metadata"]["archived"] == json!(a == "true"));
    }
    let tags: Vec<&str> = param(line, "tag")
        .map(|t| t.split("%2C").flat_map(|t| t.split(',')).collect())
        .unwrap_or_default();
    if !tags.is_empty() {
        list.retain(|t| {
            t["applied_tags"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| tags.iter().any(|t| x == t)))
        });
    }
    if let Some(name) = param(line, "name") {
        let name = name.to_lowercase();
        list.retain(|t| {
            t["name"]
                .as_str()
                .is_some_and(|n| n.to_lowercase().contains(&name))
        });
    }
    let total = list.len();
    let offset = num(param(line, "offset")) as usize;
    let page: Vec<Value> = list.into_iter().skip(offset).take(25).collect();
    let first: Vec<Value> = page
        .iter()
        .enumerate()
        .filter(|_| parent == FORUM)
        .map(|(i, t)| {
            let id = num(t["id"].as_str());
            let extra = if i == 1 {
                json!({ "attachments": [ picture(700_100, "ram.png", 800, 600) ] })
            } else {
                json!({})
            };
            let who = json!({ "id": t["owner_id"], "username": t["owner"]["user"]["username"],
                              "global_name": t["owner"]["user"]["global_name"] });
            message_in(
                id,
                id,
                who,
                "Hola a todos. Os cuento lo que me pasa, por si **alguien** lo ha visto antes y sabe cómo arreglarlo.",
                extra,
            )
        })
        .collect();
    json!({ "threads": page, "members": [], "first_messages": first,
            "has_more": offset + 25 < total, "total_results": total })
    .to_string()
}

fn message_search(line: &str) -> String {
    let offset = num(param(line, "offset"));
    let total = 63u64;
    let hits: Vec<Value> = (offset..total.min(offset + 25))
        .map(|i| {
            let channel = match i {
                0..=3 => GENERAL,
                4..=6 => ARCHIVED_THREAD,
                _ => RUST,
            };
            let id = if i == 1 { far() } else { far() - (i << 32) };
            let text = match i % 4 {
                0 => "Con la caché en disco la **memoria** baja a la mitad.",
                1 => "Midiendo la memoria otra vez: <@100000000000000003>, ¿lo ves en <#300000000000000012>? El resultado sale estable tras unos minutos en reposo.",
                2 => "",
                _ => "La memoria de ||la versión vieja|| era mayor.",
            };
            let extra = if i % 4 == 2 {
                json!({ "attachments": [ picture(700_200 + i, "memoria.png", 800, 600) ], "hit": true })
            } else {
                json!({ "hit": true })
            };
            json!([message_in(channel, id, people(i), text, extra)])
        })
        .collect();
    json!({ "analytics_id": "x", "doing_deep_historical_index": offset > 0,
            "total_results": total, "messages": hits,
            "threads": [card(ARCHIVED_THREAD, GENERAL, "Quedada de noviembre", 2, 31, 720, true, &json!({}))],
            "members": [] })
    .to_string()
}

fn around(channel: u64, id: u64, limit: u64) -> String {
    let half = limit / 2;
    let list: Vec<Value> = (0..limit)
        .rev()
        .map(|i| {
            let here = i == half;
            let mid = if i < half {
                id - ((half - i) << 28)
            } else {
                id + ((i - half) << 28)
            };
            let text = if here {
                "Midiendo la memoria otra vez: este es el mensaje buscado.".to_owned()
            } else {
                format!("Conversación de aquel día, mensaje {i}.")
            };
            message_in(channel, mid, people(i), &text, json!({}))
        })
        .collect();
    Value::Array(list).to_string()
}

/// Respuesta a una petición de este módulo: estado y cuerpo.
pub fn answer(line: &str, sent: &[u8]) -> Option<(&'static str, String)> {
    let (method, rest) = line.split_once(' ')?;
    let path = rest.split(' ').next()?;
    let path = path.split('?').next()?;
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let id = num(parts.get(1).copied());
    let body: Value = serde_json::from_slice(sent).unwrap_or_default();
    let ok = |b: String| Some(("200 OK", b));
    match (method, &parts[1..]) {
        ("GET", [_, "threads", "search"]) => not_ready().or_else(|| ok(thread_search(line, id))),
        ("GET", [_, "messages", "search"]) => not_ready().or_else(|| ok(message_search(line))),
        ("GET", [_, "messages"]) if line.contains("around=") => {
            let at = num(param(line, "around"));
            ok(around(id, at, num(param(line, "limit")).max(1)))
        }
        ("GET", [_]) if parts[0] == "channels" => {
            if id == FORUM {
                return ok(json!({
                    "id": FORUM.to_string(), "type": 15, "name": "preguntas",
                    "topic": "Una pregunta por publicación. Busca antes si ya está respondida y marca la solución.",
                    "flags": 16, "default_sort_order": 0,
                    "available_tags": [
                        { "id": "81", "name": "Ayuda", "emoji_name": "🆘", "moderated": false },
                        { "id": "82", "name": "Guía", "emoji_name": "📘", "moderated": true },
                        { "id": "83", "name": "Rendimiento", "emoji_name": null, "moderated": false },
                        { "id": "84", "name": "Resuelto", "emoji_name": "✅", "moderated": false }
                    ]
                })
                .to_string());
            }
            threads(GENERAL)
                .into_iter()
                .chain(threads(FORUM))
                .find(|t| t["id"] == json!(id.to_string()))
                .map(|t| ("200 OK", t.to_string()))
        }
        ("POST", [_, "threads"] | [_, "messages", _, "threads"]) => {
            eprintln!("mock: crear hilo {body}");
            let new = match &parts[1..] {
                [_, "messages", m, _] => num(Some(m)),
                _ => snowflake(now_ms(), 60),
            };
            let name = body["name"].as_str().unwrap_or("Hilo");
            ok(card(
                new,
                id,
                name,
                3,
                0,
                0,
                false,
                &json!({ "owner_id": ME.to_string() }),
            )
            .to_string())
        }
        ("PUT" | "POST" | "DELETE", [_, "thread-members", "@me"]) => {
            eprintln!("mock: {method} {path}");
            Some(("204 No Content", String::new()))
        }
        ("PATCH", [_]) if parts[0] == "channels" => {
            eprintln!("mock: PATCH {path} {body}");
            let mut t = threads(GENERAL)
                .into_iter()
                .chain(threads(FORUM))
                .find(|t| t["id"] == json!(id.to_string()))?;
            for key in ["archived", "locked"] {
                if let Some(v) = body.get(key) {
                    t["thread_metadata"][key] = v.clone();
                }
            }
            ok(t.to_string())
        }
        _ => None,
    }
}

/// `true`: historial de un hilo de este módulo (sin página propia en la app
/// falsa).
pub fn has_history(line: &str) -> Option<u64> {
    let id = num(line.split('/').nth(2));
    (OLD..OLD + 200).contains(&id).then_some(id)
}

fn id(text: &str) -> u64 {
    match text {
        "GENERAL" => GENERAL,
        "HILO" => THREAD,
        "ARCHIVADO" => ARCHIVED_THREAD,
        "FORO" => FORUM,
        "VIEJO" => far(),
        n => num(Some(n)),
    }
}

pub fn script() {
    for step in std::env::var("DL_MOCK_HILOS")
        .unwrap_or_default()
        .split(',')
    {
        let mut p = step.splitn(3, ':');
        let (Some(at), Some(kind), Some(text)) = (p.next(), p.next(), p.next()) else {
            continue;
        };
        let Ok(at) = at.parse() else { continue };
        let text: &'static str = text.replace('+', " ").leak();
        let (what, arg) = text.split_once('=').unwrap_or((text, ""));
        let value = if arg.chars().all(|c| c.is_ascii_uppercase()) && !arg.is_empty() {
            id(arg).to_string()
        } else {
            arg.to_owned()
        };
        let action = match kind {
            "h" => ThreadScript::Do(what, value),
            "f" => ThreadScript::Forum(FORUM),
            "g" => ThreadScript::ForumDo(what, value),
            "l" => ThreadScript::Fill(what, arg),
            "m" => ThreadScript::Menu(id(what), arg.parse().unwrap_or(0)),
            "b" => ThreadScript::Search(text),
            "c" => ThreadScript::SearchDo(what, arg.parse().unwrap_or(0)),
            "j" => ThreadScript::Jump(id(what), id(arg)),
            _ => continue,
        };
        slint::Timer::single_shot(Duration::from_secs(at), move || ui::thread_script(action));
    }
}
