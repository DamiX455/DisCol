//! Parte falsa de los mensajes de voz, el selector y el soundboard de la app
//! de prueba. `DL_MOCK_MEDIOS` la enciende con un guion: pasos
//! `milisegundos:orden[=valor]` separados por «;». Órdenes: `grabar`,
//! `parar`, `oir`, `enviar`, `descartar`, `nota` (la recibida), `velocidad`,
//! `pestana=N`, `buscar=gato|fue`, `origen=N`, `foco`, `fila=N`, `elegir=N`,
//! `cerrar`, `tablero`, `tablero_origen=N` y `sonar=N`.
//! `DL_MOCK_NITRO` da Nitro a la cuenta falsa.

use std::collections::VecDeque;
use std::sync::Mutex;

use dl_voice::{Encoder, FRAME_SAMPLES, OggWriter};
use serde_json::{Value, json};

use super::{GENERAL, GUILD, ME, ROCKY, VOICE, message, now_ms, snowflake, user};

static EFFECTS: Mutex<VecDeque<Value>> = Mutex::new(VecDeque::new());
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn on() -> bool {
    std::env::var_os("DL_MOCK_MEDIOS").is_some()
}

/// El siguiente sonido que el gateway debe repetir.
pub async fn effect() -> Value {
    loop {
        let next = EFFECTS.lock().unwrap().pop_front();
        if let Some(v) = next {
            return v;
        }
        WAKE.notified().await;
    }
}

/// Emojis en los servidores y, si se pide, Nitro.
pub fn ready(mut d: Value) -> Value {
    if !on() {
        return d;
    }
    if std::env::var_os("DL_MOCK_NITRO").is_some() {
        d["user"]["premium_type"] = json!(2);
    }
    for (i, g) in d["guilds"].as_array_mut().into_iter().flatten().enumerate() {
        let at = if g["properties"].is_object() || g["emojis"].is_array() || g["id"].is_string() {
            g
        } else {
            continue;
        };
        at["emojis"] = (0..12u64)
            .map(|n| {
                json!({ "id": (123_456 + i as u64 * 100 + n).to_string(),
                        "name": format!("{}_{n}", ["cave", "gato", "hongo"][i % 3]),
                        "animated": n == 3, "available": true })
            })
            .collect();
    }
    d
}

fn wave() -> String {
    use base64::Engine;
    let raw: Vec<u8> = (0..80u32)
        .map(|i| (60. + 180. * (f64::from(i) * 0.35).sin().abs()) as u8)
        .collect();
    base64::engine::general_purpose::STANDARD.encode(raw)
}

/// Dos mensajes de voz en #general.
pub fn history(body: String) -> String {
    if !on() {
        return body;
    }
    let Ok(Value::Array(mut list)) = serde_json::from_str(&body) else {
        return body;
    };
    let note = |id: u64, who: Value, secs: f64| {
        let url = format!("https://cdn.discordapp.com/attachments/1/{id}/voice-message.ogg");
        message(
            snowflake(now_ms() - 20_000 + id % 10 * 1000, id),
            who,
            "",
            json!({ "flags": 8192, "attachments": [{
                "id": id.to_string(), "filename": "voice-message.ogg", "size": 20_000,
                "url": url, "proxy_url": url, "content_type": "audio/ogg",
                "duration_secs": secs, "waveform": wave() }] }),
        )
    };
    list.insert(0, note(700_101, user(ROCKY, "rocky_pal", "Rocky"), 6.));
    list.insert(0, note(700_102, user(ME, "nico", "Nico"), 6.));
    Value::Array(list).to_string()
}

fn gif(kind: &str, i: u32) -> Value {
    json!({ "id": i.to_string(), "title": format!("{kind} {i}"),
            "url": format!("https://tenor.com/view/{kind}-{i}"),
            "src": format!("https://media.tenor.com/{kind}{i}/tinygif.gif"),
            "gif_src": "", "width": 220, "height": 124 })
}

/// Respuestas de la API; `None` si no es cosa suya.
pub fn answer(line: &str, sent: &[u8]) -> Option<(&'static str, String)> {
    let mut words = line.split(' ');
    let (method, path) = (words.next()?, words.next()?);
    let path = path.split('?').next()?;
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let shown = |what: &str| {
        let text: String = String::from_utf8_lossy(sent).chars().take(400).collect();
        eprintln!("mock: {what} {text}");
    };
    let body = match (method, parts.as_slice()) {
        ("GET", ["gifs", "trending"]) => {
            let names = ["gatos", "bailar", "sí", "adiós", "risa", "aplausos", "café"];
            json!({ "gifs": [], "categories": names.iter().enumerate().map(|(i, n)| json!({
                "name": n, "src": format!("https://media.tenor.com/cat{i}/tinygif.gif") }))
                .collect::<Vec<_>>() })
        }
        ("GET", ["gifs", "trending-gifs" | "search"]) => {
            eprintln!("mock: {line}");
            (0..24).map(|i| gif("gato", i)).collect()
        }
        ("GET", ["guilds", id, "stickers"]) => {
            let base: u64 = id.parse().unwrap_or(0) % 1000 * 100;
            (0..9u64)
                .map(|i| {
                    json!({ "id": (900_000 + base + i).to_string(), "name": format!("Pegatina {i}"),
                            "tags": "cueva", "format_type": ([1, 2, 4][i as usize % 3]),
                            "available": i != 8 })
                })
                .collect()
        }
        ("GET", ["sticker-packs"]) => json!({ "sticker_packs": [{ "id": "1", "name": "Wumpus",
            "stickers": (0..14).map(|i| json!({ "id": (910_000 + i).to_string(),
                "name": (["Hola", "Adiós", "Dormir", "Comer"][i % 4]), "tags": "wumpus",
                "format_type": if i % 3 == 0 { 1 } else { 3 } })).collect::<Vec<_>>() }] }),
        ("GET", ["soundboard-default-sounds"]) => ["quack", "airhorn", "cricket", "golf clap", "sad horn", "ba dum tss"]
            .iter()
            .enumerate()
            .map(|(i, n)| json!({ "sound_id": (i + 1).to_string(), "name": n, "volume": 1.0,
                "emoji_id": null, "emoji_name": (["🦆", "🔊", "🦗", "👏", "🎻", "🥁"][i]), "available": true }))
            .collect(),
        ("GET", ["guilds", id, "soundboard-sounds"]) => json!({ "items": (0..7).map(|i| json!({
            "sound_id": format!("55{i}{id}").chars().take(18).collect::<String>(),
            "name": (["Eco de la cueva", "Goteo", "Derrumbe", "Murciélagos", "Victoria", "Redoble", "Pico y pala"][i]),
            "volume": 0.8, "emoji_id": if i == 2 { json!("123456") } else { Value::Null },
            "emoji_name": if i == 2 { "cave" } else { ["🦇", "💧", "", "🌙", "🏆", "", "⛏️"][i] },
            "guild_id": id, "available": i != 6 })).collect::<Vec<_>>() }),
        ("POST", ["channels", id, "attachments"]) => {
            shown("hueco para la nota");
            json!({ "attachments": [{ "id": 0,
                "upload_url": "https://discord-attachments-uploads-prd.storage.googleapis.com/nota?x=1",
                "upload_filename": format!("{id}/voice-message.ogg") }] })
        }
        ("POST", ["channels", _, "send-soundboard-sound"]) => {
            shown("soundboard");
            let v: Value = serde_json::from_slice(sent).unwrap_or_default();
            EFFECTS.lock().unwrap().push_back(json!({ "t": "VOICE_CHANNEL_EFFECT_SEND", "d": {
                "channel_id": VOICE.to_string(), "guild_id": GUILD.to_string(),
                "user_id": ME.to_string(), "sound_id": v["sound_id"], "sound_volume": 1.0 } }));
            WAKE.notify_one();
            return Some(("204 No Content", String::new()));
        }
        ("POST", ["channels", id, "messages"]) if on() => {
            let v: Value = serde_json::from_slice(sent).unwrap_or_default();
            if v["flags"] != 8192 && v["sticker_ids"].is_null() {
                return None;
            }
            shown("mensaje");
            let extra = if v["flags"] == 8192 {
                let url = "https://cdn.discordapp.com/attachments/1/700103/voice-message.ogg";
                json!({ "flags": 8192, "attachments": [{ "id": "700103",
                    "filename": "voice-message.ogg", "size": 9000, "url": url, "proxy_url": url,
                    "duration_secs": v["attachments"][0]["duration_secs"],
                    "waveform": v["attachments"][0]["waveform"] }] })
            } else {
                json!({ "sticker_items": [{ "id": v["sticker_ids"][0], "name": "Pegatina",
                    "format_type": 1 }] })
            };
            let mut m = message(snowflake(now_ms(), 78), user(ME, "nico", "Nico"), "", extra);
            m["channel_id"] = json!(id);
            m
        }
        _ => return None,
    };
    let _ = GENERAL;
    Some(("200 OK", body.to_string()))
}

/// Una grabación inventada de `frames` tramas.
fn ogg(frames: usize, base: f32) -> Vec<u8> {
    let mut e = Encoder::note().unwrap();
    let mut w = OggWriter::new(1, e.lookahead() as u16);
    let mut buf = [0; 1500];
    for f in 0..frames {
        let pcm = std::array::from_fn(|i| {
            let t = (f * FRAME_SAMPLES + i) as f32 / 48_000.;
            (t * base * std::f32::consts::TAU).sin() * (t * 8.).sin().abs() * 0.3
        });
        let n = e.encode(&pcm, &mut buf).unwrap();
        w.push(&buf[..n]);
    }
    w.finish((frames * FRAME_SAMPLES) as u64)
}

fn animated(seed: u8) -> Vec<u8> {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut out = Vec::new();
    {
        let mut e = GifEncoder::new_with_speed(&mut out, 20);
        e.set_repeat(Repeat::Infinite).unwrap();
        for f in 0..12u32 {
            let px = image::RgbaImage::from_fn(220, 124, |x, y| {
                let ball = (x as i32 - 20 - f as i32 * 15).pow(2) + (y as i32 - 62).pow(2) < 400;
                if ball {
                    image::Rgba([250, 240, 210, 255])
                } else {
                    image::Rgba([
                        seed.wrapping_mul(37) / 2,
                        40 + (y / 2) as u8,
                        seed.wrapping_mul(91) / 2,
                        255,
                    ])
                }
            });
            let delay = image::Delay::from_numer_denom_ms(80, 1);
            e.encode_frame(image::Frame::from_parts(px, 0, 0, delay))
                .unwrap();
        }
    }
    out
}

/// Archivos del CDN que no son una imagen fija.
pub fn file(line: &str) -> Option<(&'static str, Vec<u8>)> {
    let path = line.split(' ').nth(1)?;
    if line.starts_with("PUT ") {
        eprintln!("mock: subida de la nota a {path}");
        return Some(("text/plain", Vec::new()));
    }
    if path.ends_with("tinygif.gif") {
        let seed = path
            .bytes()
            .fold(3u8, |h, b| h.wrapping_mul(31).wrapping_add(b));
        return Some(("image/gif", animated(seed)));
    }
    if path.starts_with("/soundboard-sounds/") {
        return Some(("audio/ogg", ogg(60, 500.)));
    }
    path.contains("voice-message.ogg")
        .then(|| ("audio/ogg", ogg(300, 200.)))
}

/// Programa el guion de `DL_MOCK_MEDIOS`.
#[cfg(feature = "mock")]
pub fn script() {
    use super::ui::{
        BoardScript as B, NoteScript as N, SelectorScript as S, board_script, note_script,
        selector_script,
    };
    let text = std::env::var("DL_MOCK_MEDIOS").unwrap_or_default();
    for step in text.split(';') {
        let Some((at, order)) = step.trim().split_once(':') else {
            continue;
        };
        let at = std::time::Duration::from_millis(at.parse().expect("milisegundos"));
        let (order, value) = order.split_once('=').unwrap_or((order, "0"));
        let n: i32 = value.parse().unwrap_or(0);
        let query = if value == "fue" { "fue" } else { "gato" };
        let run: Box<dyn FnOnce()> = match order {
            "grabar" => Box::new(|| note_script(N::Record)),
            "parar" => Box::new(|| note_script(N::Stop)),
            "oir" => Box::new(|| note_script(N::PlayOwn)),
            "enviar" => Box::new(|| note_script(N::Send)),
            "descartar" => Box::new(|| note_script(N::Discard)),
            "nota" => Box::new(|| note_script(N::PlayLast)),
            "velocidad" => Box::new(|| note_script(N::Speed)),
            "pestana" => Box::new(move || selector_script(S::Tab(n))),
            "buscar" => Box::new(move || selector_script(S::Search(query))),
            "origen" => Box::new(move || selector_script(S::Source(n))),
            "foco" => Box::new(|| selector_script(S::Focus)),
            "fila" => Box::new(move || selector_script(S::View(n))),
            "elegir" => Box::new(move || selector_script(S::Pick(n as usize))),
            "cerrar" => Box::new(|| selector_script(S::Close)),
            "tablero" => Box::new(|| board_script(B::Toggle)),
            "tablero_origen" => Box::new(move || board_script(B::Source(n))),
            "sonar" => Box::new(move || board_script(B::Play(n as usize))),
            other => panic!("orden desconocida: {other}"),
        };
        slint::Timer::single_shot(at, run);
    }
}
