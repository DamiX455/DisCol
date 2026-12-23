//! GIF, stickers, sonidos del soundboard y mensajes de voz: peticiones y
//! respuestas, sin red. Los nombres son texto ajeno: se limpian y se cortan.

use crate::guild_settings::{id_of, shown};
use crate::model::Guild;
use crate::permissions::{ADMINISTRATOR, channel_permissions, has_channel};
use crate::rest::{Method, Request, encode_segment, route_of};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

pub const SPEAK: u64 = 1 << 21;
pub const SEND_MESSAGES: u64 = 1 << 11;
pub const ATTACH_FILES: u64 = 1 << 15;
pub const USE_EXTERNAL_EMOJIS: u64 = 1 << 18;
pub const USE_EXTERNAL_STICKERS: u64 = 1 << 37;
pub const USE_SOUNDBOARD: u64 = 1 << 42;
pub const USE_EXTERNAL_SOUNDS: u64 = 1 << 45;
pub const SEND_VOICE_MESSAGES: u64 = 1 << 46;

/// `IS_VOICE_MESSAGE`.
pub const VOICE_MESSAGE: u64 = 1 << 13;
/// Puntos de onda que se guardan de un mensaje de voz recibido.
pub const WAVE: usize = 40;
/// Puntos que admite Discord en la onda de uno enviado.
const MAX_WAVE: usize = 256;

const MAX_GIFS: usize = 60;
const MAX_FAVORITES: usize = 500;
const MAX_STICKERS: usize = 400;
const MAX_SOUNDS: usize = 200;
const MAX_URL: usize = 1024;

/// Nitro de la cuenta (`premium_type`): 1 Classic, 2 Nitro, 3 Basic.
/// Emojis animados o de otros servidores, y stickers de otros servidores.
pub fn expressions_anywhere(premium_type: u8) -> bool {
    matches!(premium_type, 1..=3)
}

/// Sonidos de otros servidores: solo el Nitro completo.
pub fn sounds_anywhere(premium_type: u8) -> bool {
    premium_type == 2
}

fn get(path: String, route: &str) -> Request {
    Request {
        method: Method::Get,
        path,
        body: None,
        route: route_of(Method::Get, route),
    }
}

fn post(path: String, body: Value) -> Request {
    Request {
        method: Method::Post,
        route: route_of(Method::Post, &path),
        path,
        body: Some(body.to_string()),
    }
}

// -------------------------------------------------------------------- GIF

const GIF_QUERY: &str = "media_format=tinygif&locale=es-ES";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gif {
    /// Categoría: su nombre, que es lo que se busca al pulsarla. En un GIF,
    /// su título.
    pub title: String,
    /// Lo que se envía como mensaje; vacío en una categoría.
    pub url: String,
    /// Miniatura animada pequeña. En un favorito, lo que guardó Discord, que
    /// puede ser un MP4, un archivo grande o un enlace caducado.
    pub src: String,
    /// Tamaño del original; 0 si no se sabe.
    pub width: u32,
    pub height: u32,
}

/// Categorías en tendencia, para abrir la pestaña.
pub fn gif_categories() -> Request {
    get(format!("/gifs/trending?{GIF_QUERY}"), "/gifs/trending")
}

pub fn gif_trending() -> Request {
    get(
        format!("/gifs/trending-gifs?limit={MAX_GIFS}&{GIF_QUERY}"),
        "/gifs/trending-gifs",
    )
}

pub fn gif_search(query: &str) -> Request {
    get(
        format!(
            "/gifs/search?q={}&limit={MAX_GIFS}&{GIF_QUERY}",
            encode_segment(query)
        ),
        "/gifs/search",
    )
}

/// Ajustes de uso frecuente de la cuenta (`FrecencyUserSettings`): ahí
/// guarda Discord los GIF favoritos. Solo se leen.
pub fn favorite_gifs() -> Request {
    let path = "/users/@me/settings-proto/2";
    get(path.into(), path)
}

/// Un blob de ajustes mayor que esto no se lee.
const MAX_FRECENCY: usize = 2 * 1024 * 1024;

/// Los GIF favoritos, el último añadido primero. Esquema (discord-protos):
/// `favorite_gifs = 2 { gifs = 1: map<url, { format = 1, src = 2, width = 3,
/// height = 4, order = 5 }> }`.
pub fn parse_favorites(body: &[u8]) -> Option<Vec<Gif>> {
    use crate::presence::{as_str, as_u64, fields};
    let v: Value = serde_json::from_slice(body).ok()?;
    let b64 = v["settings"].as_str().filter(|s| s.len() <= MAX_FRECENCY)?;
    let proto = STANDARD.decode(b64).ok()?;
    let mut out: Vec<(u64, Gif)> = Vec::new();
    for group in fields(&proto)?
        .iter()
        .filter(|f| f.number == 2 && f.wire == 2)
    {
        for entry in fields(group.value)?
            .iter()
            .filter(|f| f.number == 1 && f.wire == 2)
        {
            let Some(pair) = fields(entry.value) else {
                continue;
            };
            let url = pair.iter().find(|f| f.number == 1).and_then(as_str);
            let gif = pair.iter().find(|f| f.number == 2 && f.wire == 2);
            let gif = gif.and_then(|f| fields(f.value)).unwrap_or_default();
            let src = gif.iter().find(|f| f.number == 2).and_then(as_str);
            let order = gif.iter().find(|f| f.number == 5).and_then(as_u64);
            let side = |n| {
                let v = gif.iter().find(|f| f.number == n).and_then(as_u64);
                v.and_then(|v| u32::try_from(v).ok()).unwrap_or(0)
            };
            let Some(url) = url.and_then(https_url) else {
                continue;
            };
            out.push((
                order.unwrap_or(0),
                Gif {
                    title: gif_title(&url),
                    src: src
                        .or(Some(&url))
                        .and_then(https_url)
                        .unwrap_or_else(|| url.clone()),
                    url,
                    width: side(3),
                    height: side(4),
                },
            ));
        }
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.0));
    out.truncate(MAX_FAVORITES);
    Some(out.into_iter().map(|g| g.1).collect())
}

/// Título a partir del último tramo de la dirección: «gato-baila-123».
fn gif_title(url: &str) -> String {
    let last = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    let last = last.rsplit('/').next().unwrap_or("");
    let last = last.rsplit_once('.').map_or(last, |p| p.0);
    let words = last
        .split(['-', '_'])
        .filter(|w| !w.is_empty() && !w.bytes().all(|b| b.is_ascii_digit()));
    let title = shown(
        &words
            .filter(|w| *w != "gif")
            .collect::<Vec<_>>()
            .join(" ")
            .into(),
    );
    if title.is_empty() {
        "GIF".into()
    } else {
        title
    }
}

/// Adjuntos que se renuevan en una petición.
pub const MAX_REFRESH: usize = 50;

/// Un adjunto de Discord cuyo enlace ya no vale (o nunca llevó firma) en el
/// segundo `now` (Unix).
pub fn expired(url: &str, now: u64) -> bool {
    if !crate::cdn::allowed(url) || !url.contains("/attachments/") {
        return false;
    }
    let query = url.split('#').next().and_then(|u| u.split_once('?'));
    let until = query
        .into_iter()
        .flat_map(|(_, q)| q.split('&'))
        .find_map(|f| f.strip_prefix("ex="))
        .and_then(|v| u64::from_str_radix(v, 16).ok());
    // Un minuto de margen para que llegue a bajarse.
    until.is_none_or(|t| t <= now.saturating_add(60))
}

/// Enlaces nuevos para adjuntos caducados, como hace el cliente oficial al
/// abrir los favoritos.
pub fn refresh_urls(urls: &[String]) -> Request {
    let urls = &urls[..urls.len().min(MAX_REFRESH)];
    post(
        "/attachments/refresh-urls".into(),
        json!({ "attachment_urls": urls }),
    )
}

/// Pares (enlace pedido, enlace nuevo).
pub fn parse_refreshed(body: &[u8]) -> Vec<(String, String)> {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let list = v["refreshed_urls"].as_array();
    list.into_iter()
        .flatten()
        .take(MAX_REFRESH)
        .filter_map(|p| {
            let new = https(&p["refreshed"]).filter(|u| crate::cdn::allowed(u))?;
            Some((p["original"].as_str()?.to_owned(), new))
        })
        .collect()
}

fn https(v: &Value) -> Option<String> {
    https_url(v.as_str()?)
}

fn https_url(url: &str) -> Option<String> {
    // Algunas respuestas traen `//host/ruta`.
    let url = match url.strip_prefix("//") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    };
    (url.len() <= MAX_URL
        && url.starts_with("https://")
        && !url.contains(|c: char| c.is_whitespace() || c.is_control()))
    .then_some(url)
}

/// Respuesta de las tres peticiones de GIF. `None` si no se entiende.
pub fn parse_gifs(body: &[u8]) -> Option<Vec<Gif>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let category = v.is_object();
    let list = if category { &v["categories"] } else { &v };
    Some(
        list.as_array()?
            .iter()
            .filter_map(|g| {
                let src = https(&g["src"])?;
                Some(if category {
                    Gif {
                        title: Some(shown(&g["name"])).filter(|n| !n.is_empty())?,
                        src,
                        ..Gif::default()
                    }
                } else {
                    Gif {
                        title: shown(&g["title"]),
                        url: https(&g["url"])?,
                        src,
                        ..Gif::default()
                    }
                })
            })
            .take(MAX_GIFS)
            .collect(),
    )
}

// --------------------------------------------------------------- stickers

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickerInfo {
    pub id: u64,
    pub name: String,
    pub tags: String,
    /// 1 PNG, 2 APNG, 3 Lottie, 4 GIF.
    pub format: u8,
    /// El servidor perdió las mejoras que lo permitían.
    pub available: bool,
}

pub fn guild_stickers(guild: u64) -> Request {
    let path = format!("/guilds/{guild}/stickers");
    get(path.clone(), &path)
}

/// Los paquetes propios de Discord.
pub fn sticker_packs() -> Request {
    get("/sticker-packs".into(), "/sticker-packs")
}

/// Lista de un servidor o de los paquetes de Discord.
pub fn parse_stickers(body: &[u8]) -> Option<Vec<StickerInfo>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let read = |s: &Value| {
        Some(StickerInfo {
            id: id_of(&s["id"])?,
            name: shown(&s["name"]),
            tags: shown(&s["tags"]),
            format: s["format_type"]
                .as_u64()
                .and_then(|f| u8::try_from(f).ok())
                .unwrap_or(0),
            available: s["available"].as_bool().unwrap_or(true),
        })
    };
    let out = match v.as_array() {
        Some(list) => list.iter().filter_map(read).take(MAX_STICKERS).collect(),
        None => v["sticker_packs"]
            .as_array()?
            .iter()
            .filter_map(|p| p["stickers"].as_array())
            .flatten()
            .filter_map(read)
            .take(MAX_STICKERS)
            .collect(),
    };
    Some(out)
}

fn message(channel: u64, reply_to: Option<u64>, nonce: u64, body: Value) -> Request {
    message_with(channel, "", reply_to, nonce, body)
}

fn message_with(
    channel: u64,
    content: &str,
    reply_to: Option<u64>,
    nonce: u64,
    mut body: Value,
) -> Request {
    body["content"] = json!(content);
    body["nonce"] = json!(nonce.to_string());
    body["enforce_nonce"] = json!(true);
    body["tts"] = json!(false);
    if let Some(m) = reply_to {
        body["message_reference"] = json!({ "message_id": m.to_string() });
    }
    post(format!("/channels/{channel}/messages"), body)
}

pub fn send_sticker(channel: u64, sticker: u64, reply_to: Option<u64>, nonce: u64) -> Request {
    message(
        channel,
        reply_to,
        nonce,
        json!({ "sticker_ids": [sticker.to_string()] }),
    )
}

// -------------------------------------------------------------- soundboard

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sound {
    pub id: u64,
    pub name: String,
    /// Emoji Unicode, o vacío.
    pub emoji: String,
    pub emoji_id: Option<u64>,
    /// 0–100 %.
    pub volume: u8,
    /// `None`: de los de Discord.
    pub guild: Option<u64>,
    pub available: bool,
}

pub fn default_sounds() -> Request {
    get(
        "/soundboard-default-sounds".into(),
        "/soundboard-default-sounds",
    )
}

pub fn guild_sounds(guild: u64) -> Request {
    let path = format!("/guilds/{guild}/soundboard-sounds");
    get(path.clone(), &path)
}

fn percent(v: &Value) -> u8 {
    (v.as_f64().unwrap_or(1.).clamp(0., 1.) * 100.).round() as u8
}

pub fn parse_sounds(body: &[u8], guild: Option<u64>) -> Option<Vec<Sound>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let list = v.as_array().or_else(|| v["items"].as_array())?;
    Some(
        list.iter()
            .filter_map(|s| {
                Some(Sound {
                    id: id_of(&s["sound_id"])?,
                    name: shown(&s["name"]),
                    emoji: shown(&s["emoji_name"]),
                    emoji_id: id_of(&s["emoji_id"]),
                    volume: percent(&s["volume"]),
                    guild,
                    available: s["available"].as_bool().unwrap_or(true),
                })
            })
            .take(MAX_SOUNDS)
            .collect(),
    )
}

pub fn send_sound(channel: u64, sound: u64, guild: Option<u64>) -> Request {
    post(
        format!("/channels/{channel}/send-soundboard-sound"),
        json!({
            "sound_id": sound.to_string(),
            "source_guild_id": guild.map(|g| g.to_string()),
        }),
    )
}

pub fn sound_url(id: u64) -> String {
    format!("https://cdn.discordapp.com/soundboard-sounds/{id}")
}

/// Sonido que alguien (nosotros también) hizo sonar en un canal de voz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effect {
    pub channel: u64,
    pub user: u64,
    pub sound: u64,
    /// 0–100 %.
    pub volume: u8,
}

/// `VOICE_CHANNEL_EFFECT_SEND`; `None` si es solo una reacción de emoji.
pub fn parse_effect(data: &str) -> Option<Effect> {
    let v: Value = serde_json::from_str(data).ok()?;
    // Los sonidos de Discord llegan como número.
    let sound = id_of(&v["sound_id"]).or_else(|| v["sound_id"].as_u64().filter(|&i| i != 0))?;
    Some(Effect {
        channel: id_of(&v["channel_id"])?,
        user: id_of(&v["user_id"])?,
        sound,
        volume: percent(&v["sound_volume"]),
    })
}

/// Por qué no se puede usar el soundboard en este canal (`guild: None`: una
/// llamada privada, sin permisos).
pub fn board_block(guild: Option<&Guild>, channel: u64, me: u64) -> Option<&'static str> {
    let guild = guild?;
    if !has_channel(guild, channel, me, SPEAK) {
        return Some(t!("No tienes permiso para hablar en este canal."));
    }
    (!has_channel(guild, channel, me, USE_SOUNDBOARD))
        .then_some(t!("Este canal no te deja usar el soundboard."))
}

/// Por qué no se puede usar `sound` en la llamada de `guild`.
pub fn sound_block(
    sound: &Sound,
    guild: Option<&Guild>,
    channel: u64,
    me: u64,
    premium_type: u8,
) -> Option<&'static str> {
    if !sound.available {
        return Some(t!(
            "El servidor ya no tiene las mejoras que pide este sonido."
        ));
    }
    let from = sound.guild?;
    if guild.is_some_and(|g| g.id == from) {
        return None;
    }
    if !sounds_anywhere(premium_type) {
        return Some(t!("Los sonidos de otros servidores necesitan Nitro."));
    }
    guild
        .is_some_and(|g| !has_channel(g, channel, me, USE_EXTERNAL_SOUNDS))
        .then_some(t!("Este canal no admite sonidos de otros servidores."))
}

/// Permiso `needed` en el canal de texto; en un MD (`None`) siempre. Sin
/// datos de roles se deja intentar: Discord tiene la última palabra.
pub fn allowed_in(guild: Option<&Guild>, channel: u64, me: u64, needed: u64) -> bool {
    guild
        .and_then(|g| channel_permissions(g, channel, me))
        .is_none_or(|p| p & ADMINISTRATOR != 0 || p & needed == needed)
}

// -------------------------------------------------------- mensajes de voz

const NOTE_NAME: &str = "voice-message.ogg";

/// Hueco donde subir `bytes` antes de enviar el mensaje.
pub fn note_slot(channel: u64, bytes: usize) -> Request {
    post(
        format!("/channels/{channel}/attachments"),
        json!({ "files": [{
            "id": "0",
            "filename": NOTE_NAME,
            "file_size": bytes,
            "is_clip": false,
        }] }),
    )
}

/// Un hueco por archivo (nombre y tamaño). Discord lo niega si alguno no
/// cabe en el límite de la cuenta o del servidor.
pub fn file_slots(channel: u64, files: &[(String, u64)]) -> Request {
    let list: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(id, (name, size))| {
            json!({
                "id": id.to_string(),
                "filename": name,
                "file_size": size,
                "is_clip": false,
            })
        })
        .collect();
    post(
        format!("/channels/{channel}/attachments"),
        json!({ "files": list }),
    )
}

/// Los `count` huecos en el orden en que se pidieron.
pub fn parse_slots(body: &[u8], count: usize) -> Option<Vec<Slot>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let list = v["attachments"].as_array().filter(|a| a.len() == count)?;
    (0..count)
        .map(|id| {
            // `id` llega como número o como texto; sin él vale la posición.
            let same = |a: &&Value| match &a["id"] {
                Value::Number(n) => n.as_u64() == Some(id as u64),
                Value::String(s) => *s == id.to_string(),
                _ => false,
            };
            let a = list.iter().find(same).or_else(|| list.get(id))?;
            Some(Slot {
                url: a["upload_url"].as_str()?.to_owned(),
                name: a["upload_filename"].as_str()?.to_owned(),
            })
        })
        .collect()
}

/// Mensaje con archivos ya subidos: (nombre, nombre en el almacén).
pub fn send_uploaded(
    channel: u64,
    content: &str,
    files: &[(&str, &str)],
    reply_to: Option<u64>,
    nonce: u64,
) -> Request {
    let (silent, content) = crate::rest::split_silent(content);
    let list: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(id, (name, uploaded))| {
            json!({"id": id.to_string(), "filename": name, "uploaded_filename": uploaded})
        })
        .collect();
    let mut body = json!({ "attachments": list });
    if silent {
        body["flags"] = json!(crate::rest::SUPPRESS_NOTIFICATIONS);
    }
    message_with(channel, content, reply_to, nonce, body)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub url: String,
    pub name: String,
}

pub fn parse_slot(body: &[u8]) -> Option<Slot> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let a = v["attachments"].as_array()?.first()?;
    Some(Slot {
        url: a["upload_url"].as_str()?.to_owned(),
        name: a["upload_filename"].as_str()?.to_owned(),
    })
}

/// El almacén donde Discord manda subir los archivos: solo ahí (y nunca con
/// el token) sale una grabación.
pub fn upload_allowed(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|u| u.split_once('/'))
        .is_some_and(|(host, _)| {
            host == "discord-attachments-uploads-prd.storage.googleapis.com"
                || (host.starts_with("discord-") && host.ends_with(".storage.googleapis.com"))
        })
        && !url.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\')
}

pub fn send_note(
    channel: u64,
    uploaded: &str,
    ms: u32,
    wave: &[u8],
    reply_to: Option<u64>,
    nonce: u64,
) -> Request {
    message(
        channel,
        reply_to,
        nonce,
        json!({
            "flags": VOICE_MESSAGE,
            "attachments": [{
                "id": "0",
                "filename": NOTE_NAME,
                "uploaded_filename": uploaded,
                "duration_secs": f64::from(ms) / 1000.,
                "waveform": STANDARD.encode(resample_wave(wave, MAX_WAVE)),
            }],
        }),
    )
}

/// Como mucho `max` puntos: cada uno, el mayor de su tramo.
pub fn resample_wave(wave: &[u8], max: usize) -> Vec<u8> {
    if wave.len() <= max {
        return wave.to_vec();
    }
    (0..max)
        .map(|i| {
            let (a, b) = (i * wave.len() / max, (i + 1) * wave.len() / max);
            wave[a..b.max(a + 1)].iter().copied().max().unwrap_or(0)
        })
        .collect()
}

/// La onda recibida (base64), en [`WAVE`] puntos exactos.
pub fn parse_wave(text: &str) -> Option<[u8; WAVE]> {
    if text.len() > 2048 {
        return None;
    }
    let raw = STANDARD.decode(text).ok().filter(|r| !r.is_empty())?;
    let mut out = [0; WAVE];
    for (i, o) in out.iter_mut().enumerate() {
        let (a, b) = (i * raw.len() / WAVE, (i + 1) * raw.len() / WAVE);
        *o = raw[a..b.max(a + 1)].iter().copied().max().unwrap_or(0);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorites_come_newest_first() {
        fn bytes(n: u8, data: &[u8]) -> Vec<u8> {
            let mut v = vec![
                n << 3 | 2,
                (data.len() & 0x7F) as u8 | 0x80,
                (data.len() >> 7) as u8,
            ];
            v.extend_from_slice(data);
            v
        }
        let fav = |url: &str, src: &str, order: u8| {
            let gif = [&[8, 2][..], &bytes(2, src.as_bytes()), &[40, order]].concat();
            bytes(1, &[bytes(1, url.as_bytes()), bytes(2, &gif)].concat())
        };
        let all = [
            fav(
                "https://tenor.com/view/gato-baila-gif-123",
                "https://media.tenor.com/abcAAAPo/gato.mp4",
                1,
            ),
            fav(
                "https://cdn.discordapp.com/a/b/hola.gif",
                "https://media.discordapp.net/a/b/hola.gif",
                9,
            ),
            fav("http://malo.example/x.gif", "x", 10),
        ]
        .concat();
        let body = json!({"settings": STANDARD.encode(bytes(2, &all))}).to_string();
        let got = parse_favorites(body.as_bytes()).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].title, "hola");
        assert_eq!(got[1].title, "gato baila");
        assert_eq!(got[1].src, "https://media.tenor.com/abcAAAPo/gato.mp4");
        assert_eq!(parse_favorites(br#"{"settings":""}"#), Some(vec![]));
        assert_eq!(parse_favorites(b"{}"), None);
    }

    #[test]
    fn expired_attachments_get_new_links() {
        const FILE: &str = "https://cdn.discordapp.com/attachments/1/2/image0.gif";
        assert!(expired(FILE, 0));
        assert!(expired(&format!("{FILE}?ex=64&is=1&hm=ab"), 100));
        assert!(!expired(&format!("{FILE}?ex=ffff&is=1&hm=ab"), 100));
        assert!(!expired("https://media.tenor.com/abc/a.gif", 100));
        assert!(!expired("https://cdn.discordapp.com/emojis/2.gif", 100));

        let req = refresh_urls(&vec![FILE.to_owned(); 80]);
        let body: Value = serde_json::from_str(&req.body.unwrap()).unwrap();
        assert_eq!(body["attachment_urls"].as_array().unwrap().len(), 50);
        let new = format!("{FILE}?ex=ffff");
        let answer = json!({"refreshed_urls": [
            {"original": FILE, "refreshed": new},
            {"original": FILE, "refreshed": "https://malo.example/a.gif"},
            {"original": FILE, "refreshed": null}
        ]});
        assert_eq!(
            parse_refreshed(answer.to_string().as_bytes()),
            [(FILE.to_owned(), new)]
        );
        assert!(parse_refreshed(b"nada").is_empty());
    }

    #[test]
    fn gif_requests_and_answers() {
        assert_eq!(
            gif_search("a b&c").path,
            "/gifs/search?q=a%20b%26c&limit=60&media_format=tinygif&locale=es-ES"
        );
        assert_eq!(gif_search("x").route, gif_search("y").route);
        let list = parse_gifs(
            br#"[{"title":"","url":"https://tenor.com/view/a-1","src":"//media.tenor.co/a.gif"},
                 {"url":"javascript:1","src":"https://media.tenor.com/b.gif"}]"#,
        )
        .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].src, "https://media.tenor.co/a.gif");
        let cats = parse_gifs(
            br#"{"categories":[{"name":"baile","src":"https://media.tenor.com/c.gif"}],"gifs":[]}"#,
        )
        .unwrap();
        assert_eq!(
            (cats[0].title.as_str(), cats[0].url.as_str()),
            ("baile", "")
        );
        assert_eq!(parse_gifs(b"nada"), None);
    }

    #[test]
    fn stickers_of_a_guild_and_of_the_packs() {
        let one = r#"{"id":"7","name":"gato","tags":"cat","format_type":2,"available":false}"#;
        let guild = parse_stickers(format!("[{one},{{\"id\":0}}]").as_bytes()).unwrap();
        assert_eq!(guild.len(), 1);
        assert!(!guild[0].available && guild[0].format == 2);
        let packs =
            parse_stickers(format!(r#"{{"sticker_packs":[{{"stickers":[{one}]}}]}}"#).as_bytes());
        assert_eq!(packs, Some(guild));
        let req = send_sticker(5, 7, Some(9), 3);
        let body: Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["sticker_ids"], json!(["7"]));
        assert_eq!(body["message_reference"]["message_id"], "9");
    }

    #[test]
    fn sounds_and_effects() {
        let s = parse_sounds(
            br#"{"items":[{"name":"Pum","sound_id":"12","volume":0.5,"emoji_id":null,
                "emoji_name":"\ud83d\udca5","available":true}]}"#,
            Some(3),
        )
        .unwrap();
        assert_eq!((s[0].id, s[0].volume, s[0].guild), (12, 50, Some(3)));
        let d = parse_sounds(br#"[{"name":"quack","sound_id":"1","volume":1.0}]"#, None).unwrap();
        assert_eq!(d[0].guild, None);

        let req = send_sound(9, 12, Some(3));
        assert_eq!(req.path, "/channels/9/send-soundboard-sound");
        assert_eq!(
            req.body.as_deref(),
            Some(r#"{"sound_id":"12","source_guild_id":"3"}"#)
        );
        let e = parse_effect(
            r#"{"channel_id":"9","user_id":"2","guild_id":"3","sound_id":1,"sound_volume":0.25}"#,
        )
        .unwrap();
        assert_eq!((e.sound, e.volume, e.user), (1, 25, 2));
        // Solo una reacción de emoji.
        assert_eq!(
            parse_effect(r#"{"channel_id":"9","user_id":"2","emoji":{"name":"x"}}"#),
            None
        );
    }

    #[test]
    fn sounds_from_elsewhere_need_nitro() {
        let mut s = parse_sounds(br#"[{"name":"a","sound_id":"1"}]"#, Some(3)).unwrap();
        let mut s = s.remove(0);
        assert!(sound_block(&s, None, 9, 1, 0).unwrap().contains("Nitro"));
        assert!(sound_block(&s, None, 9, 1, 3).is_some(), "Basic no llega");
        assert_eq!(sound_block(&s, None, 9, 1, 2), None);
        s.guild = None;
        assert_eq!(sound_block(&s, None, 9, 1, 0), None);
        s.available = false;
        assert!(sound_block(&s, None, 9, 1, 2).is_some());
        assert!(expressions_anywhere(3) && !expressions_anywhere(0));
    }

    #[test]
    fn note_upload_and_message() {
        let slot = parse_slot(
            br#"{"attachments":[{"id":0,"upload_url":"https://discord-attachments-uploads-prd.storage.googleapis.com/x?u=1","upload_filename":"abc/voice-message.ogg"}]}"#,
        )
        .unwrap();
        assert!(upload_allowed(&slot.url));
        for bad in [
            "https://evil.com/x",
            "http://discord-attachments-uploads-prd.storage.googleapis.com/x",
            "https://evil.storage.googleapis.com/x",
            "https://discord-attachments-uploads-prd.storage.googleapis.com@evil.com/x",
        ] {
            assert!(!upload_allowed(bad), "{bad}");
        }
        let wave: Vec<u8> = (0..1000u32).map(|i| (i % 256) as u8).collect();
        let req = send_note(5, &slot.name, 12_340, &wave, None, 1);
        let body: Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["flags"], 8192);
        let a = &body["attachments"][0];
        assert_eq!(a["duration_secs"], 12.34);
        assert_eq!(a["uploaded_filename"], "abc/voice-message.ogg");
        let sent = STANDARD.decode(a["waveform"].as_str().unwrap()).unwrap();
        assert_eq!(sent.len(), 256);
    }

    #[test]
    fn waves_have_a_fixed_size() {
        let w = parse_wave(&STANDARD.encode([10, 200])).unwrap();
        assert_eq!((w[0], w[WAVE - 1]), (10, 200));
        let long: Vec<u8> = (0..=255).collect();
        assert_eq!(parse_wave(&STANDARD.encode(&long)).unwrap()[WAVE - 1], 255);
        assert_eq!(parse_wave(""), None);
        assert_eq!(parse_wave("%%"), None);
    }
}
