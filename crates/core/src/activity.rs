//! Actividad propia: el juego en marcha y lo que suena en Spotify, como
//! actividades de la presencia (op 3). Sin red: aquí se construyen las
//! peticiones y se leen las respuestas.
//!
//! Spotify usa la conexión ya vinculada a la cuenta, igual que el cliente
//! web: `GET /users/@me/connections` da su id, `GET
//! /users/@me/connections/spotify/{id}/access-token` un token de una hora y
//! con él se pregunta a Spotify qué suena.

use crate::rest::{Method, Request, route_of};
use serde::Deserialize;
use serde_json::{Value, json};

/// Caracteres de cada texto de una actividad (límite de Discord).
const MAX_TEXT: usize = 128;

fn clip(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect()
}

/// «Jugando a `name`» desde `start_ms`.
pub fn game(name: &str, start_ms: u64) -> Value {
    json!({
        "type": 0,
        "name": clip(name),
        "created_at": start_ms,
        "timestamps": {"start": start_ms},
    })
}

/// Lo que suena ahora mismo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub id: String,
    pub title: String,
    /// Artistas separados por «; », como los manda el cliente web.
    pub artists: String,
    pub album: String,
    /// Id de la portada en `i.scdn.co/image/` ("" si no hay).
    pub cover: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

impl Track {
    /// La misma canción en el mismo punto (margen de 5 s por la red): no
    /// hace falta publicar otra vez.
    pub fn same(&self, o: &Track) -> bool {
        self.id == o.id && self.start_ms.abs_diff(o.start_ms) < 5_000
    }

    /// Actividad de tipo 2 con la forma del cliente oficial.
    pub fn activity(&self, me: u64) -> Value {
        let mut a = json!({
            "type": 2,
            "name": "Spotify",
            "details": clip(&self.title),
            "state": clip(&self.artists),
            "timestamps": {"start": self.start_ms, "end": self.end_ms},
            "party": {"id": format!("spotify:{me}")},
            "sync_id": self.id,
            "flags": 48,
        });
        if !self.cover.is_empty() {
            a["assets"] = json!({
                "large_image": format!("spotify:{}", self.cover),
                "large_text": clip(&self.album),
            });
        }
        a
    }
}

#[derive(Deserialize)]
struct Playing {
    is_playing: bool,
    #[serde(default)]
    progress_ms: Option<u64>,
    item: Option<Item>,
}

#[derive(Deserialize)]
struct Item {
    id: Option<String>,
    name: String,
    duration_ms: u64,
    artists: Vec<Named>,
    album: Album,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct Album {
    name: String,
    #[serde(default)]
    images: Vec<Picture>,
}

#[derive(Deserialize)]
struct Picture {
    url: String,
}

/// Respuesta de `currently-playing`. `None`: en pausa, anuncio, pódcast,
/// archivo local (sin id) o nada sonando.
pub fn parse_track(body: &[u8], now_ms: u64) -> Option<Track> {
    let p: Playing = serde_json::from_slice(body).ok()?;
    let item = p.item.filter(|_| p.is_playing)?;
    let start_ms = now_ms.saturating_sub(p.progress_ms.unwrap_or(0));
    Some(Track {
        id: item.id?,
        title: item.name,
        artists: item
            .artists
            .into_iter()
            .map(|a| a.name)
            .collect::<Vec<_>>()
            .join("; "),
        cover: item
            .album
            .images
            .first()
            .and_then(|i| i.url.strip_prefix("https://i.scdn.co/image/"))
            .filter(|id| id.bytes().all(|b| b.is_ascii_alphanumeric()))
            .unwrap_or_default()
            .to_owned(),
        album: item.album.name,
        start_ms,
        end_ms: start_ms.saturating_add(item.duration_ms),
    })
}

fn get(path: String) -> Request {
    Request {
        method: Method::Get,
        route: route_of(Method::Get, &path),
        path,
        body: None,
    }
}

/// Las cuentas vinculadas.
pub fn connections() -> Request {
    get("/users/@me/connections".into())
}

/// El id de la primera cuenta de Spotify vinculada y no revocada.
pub fn spotify_id(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Connection {
        id: String,
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        revoked: bool,
    }
    // Una conexión rara no estropea las demás.
    let list: Vec<Value> = serde_json::from_slice(body).ok()?;
    list.into_iter()
        .filter_map(|v| serde_json::from_value::<Connection>(v).ok())
        .find(|c| c.kind == "spotify" && !c.revoked)
        .map(|c| c.id)
        // Va en una ruta: solo lo que puede ser un usuario de Spotify.
        .filter(|id| {
            !id.is_empty()
                && !id.contains("..")
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// Token de Spotify de esa conexión (dura una hora; es un secreto).
pub fn spotify_token(id: &str) -> Request {
    get(format!("/users/@me/connections/spotify/{id}/access-token"))
}

pub fn parse_token(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Token {
        access_token: String,
    }
    serde_json::from_slice::<Token>(body)
        .ok()
        .map(|t| t.access_token)
        .filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing() -> Value {
        json!({
            "is_playing": true, "progress_ms": 30_000,
            "item": {"id": "t1", "name": "Canción", "duration_ms": 200_000,
                "artists": [{"name": "Uno"}, {"name": "Dos"}],
                "album": {"name": "Disco", "images": [{"url": "https://i.scdn.co/image/ab12"}]}}
        })
    }

    #[test]
    fn track_becomes_an_activity() {
        let t = parse_track(playing().to_string().as_bytes(), 1_000_000).unwrap();
        assert_eq!((t.start_ms, t.end_ms), (970_000, 1_170_000));
        let a = t.activity(7);
        assert_eq!(a["type"], 2);
        assert_eq!(a["details"], "Canción");
        assert_eq!(a["state"], "Uno; Dos");
        assert_eq!(a["assets"]["large_image"], "spotify:ab12");
        assert_eq!(a["party"]["id"], "spotify:7");
        let mut later = t.clone();
        later.start_ms += 1_500;
        assert!(t.same(&later));
        later.start_ms += 60_000;
        assert!(!t.same(&later));
    }

    #[test]
    fn nothing_to_show() {
        for (path, value) in [
            ("/is_playing", json!(false)),
            ("/item", Value::Null),
            ("/item/id", Value::Null),
        ] {
            let mut v = playing();
            *v.pointer_mut(path).unwrap() = value;
            assert_eq!(parse_track(v.to_string().as_bytes(), 1), None, "{path}");
        }
        assert_eq!(parse_track(b"", 1), None);
    }

    #[test]
    fn connection_and_token() {
        let body = json!([
            {"type": "raro"},
            {"id": "x", "type": "github", "name": "x"},
            {"id": "viejo", "type": "spotify", "revoked": true},
            {"id": "user.1", "type": "spotify", "revoked": false}
        ])
        .to_string();
        assert_eq!(spotify_id(body.as_bytes()).as_deref(), Some("user.1"));
        for bad in ["../x", "a/b", "", "a?b"] {
            let body = json!([{"id": bad, "type": "spotify"}]).to_string();
            assert_eq!(spotify_id(body.as_bytes()), None, "{bad}");
        }
        assert_eq!(spotify_id(b"{}"), None);
        assert_eq!(
            spotify_token("user.1").path,
            "/users/@me/connections/spotify/user.1/access-token"
        );
        assert_eq!(
            parse_token(br#"{"access_token":"abc"}"#).as_deref(),
            Some("abc")
        );
        assert_eq!(parse_token(b"{}"), None);
    }

    #[test]
    fn game_text_is_clean_and_bounded() {
        let a = game(&format!("a\n{}", "b".repeat(300)), 5);
        assert_eq!(a["name"].as_str().unwrap().chars().count(), MAX_TEXT);
        assert_eq!(a["timestamps"]["start"], 5);
    }
}
