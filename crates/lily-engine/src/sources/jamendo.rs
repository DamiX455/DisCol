//! Jamendo: música Creative Commons, <https://developer.jamendo.com/v3.0>.
//! Su API exige un `client_id` propio, gratis: apagado hasta que el usuario
//! ponga el suyo. No se guarda aquí.

use lily_proto::{Code, Fault, Source, Track};
use serde::Deserialize;

use crate::deck::Input;
use crate::net::{Kind, Net, Result, encode};
use crate::stream::Remote;

const API: &str = "https://api.jamendo.com/v3.0/tracks/";

#[derive(Deserialize)]
struct Page {
    headers: Headers,
    #[serde(default)]
    results: Vec<Item>,
}

#[derive(Deserialize)]
struct Headers {
    #[serde(default)]
    code: i32,
}

#[derive(Deserialize)]
struct Item {
    id: String,
    name: String,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    album_name: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    audio: String,
    #[serde(default)]
    shareurl: String,
}

fn ask(net: &Net, key: &str, rest: &str) -> Result<Vec<Item>> {
    let page: Page = net.json(
        &format!(
            "{API}?client_id={}&format=json&audioformat=mp32&{rest}",
            encode(key, false)
        ),
        1 << 20,
    )?;
    items(page)
}

fn items(page: Page) -> Result<Vec<Item>> {
    match page.headers.code {
        0 => Ok(page.results),
        5 | 11 => Err(Fault::new(
            Code::Disabled,
            "Jamendo no acepta ese client_id.",
        )),
        6 => Err(Fault::new(
            Code::RateLimited,
            "Jamendo pide esperar un momento.",
        )),
        _ => Err(Fault::new(Code::Network, "Jamendo no pudo contestar.")),
    }
}

fn track_of(item: Item) -> Track {
    Track {
        source: Source::Jamendo,
        id: item.id,
        title: item.name,
        artist: item.artist_name,
        album: item.album_name,
        dur_ms: (item.duration.max(0.) * 1000.) as u64,
        art: item.image,
        genre: String::new(),
        link: item.shareurl,
    }
}

pub fn search(net: &Net, key: &str, query: &str, limit: u32, page: u32) -> Result<Vec<Track>> {
    let rest = format!(
        "limit={limit}&offset={}&order=relevance&search={}",
        page * limit,
        encode(query, false)
    );
    Ok(ask(net, key, &rest)?.into_iter().map(track_of).collect())
}

fn one(net: &Net, key: &str, id: &str) -> Result<Item> {
    ask(net, key, &format!("id={}", encode(id, false)))?
        .into_iter()
        .next()
        .ok_or_else(|| Fault::new(Code::NotFound, "Ya no está en Jamendo."))
}

pub fn track(net: &Net, key: &str, id: &str) -> Result<Track> {
    one(net, key, id).map(track_of)
}

pub fn input(net: &Net, key: &str, id: &str) -> Result<Input> {
    let url = one(net, key, id)?.audio;
    if !url.starts_with("https://") {
        return Err(Fault::new(
            Code::NotFound,
            "Esa canción no se puede oír en Jamendo.",
        ));
    }
    Ok(Input::Remote(Remote {
        kind: Kind::Secure,
        url,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_documented_answer() {
        let raw = r#"{"headers":{"status":"success","code":0,"error_message":"","results_count":1},
            "results":[{"id":"1848357","name":"Sol","duration":183,"artist_id":"9","artist_name":"Ana",
            "album_name":"Luz","image":"https://usercontent.jamendo.com/x.jpg","audio":"https://prod-1.storage.jamendo.com/x",
            "shareurl":"https://www.jamendo.com/track/1848357"}]}"#;
        let list = items(serde_json::from_str(raw).unwrap()).unwrap();
        let track = track_of(list.into_iter().next().unwrap()).clean().unwrap();
        assert_eq!((track.title.as_str(), track.dur_ms), ("Sol", 183_000));
        let raw = r#"{"headers":{"status":"failed","code":5,"error_message":"x"},"results":[]}"#;
        let fault = items(serde_json::from_str(raw).unwrap()).err().unwrap();
        assert_eq!(fault.code, Code::Disabled);
    }
}
