//! Funkwhale: el servidor público open.audio, <https://open.audio>. Ahí sube
//! música quien quiere, así que solo vale lo que lleva una licencia libre, y
//! nada de lo suyo se toma por la canción de otro.

use lily_proto::{Code, Fault, Rights, Source, Track};
use serde::Deserialize;

use super::{Hit, rights};
use crate::deck::Input;
use crate::net::{Kind, Net, Result, encode};
use crate::stream::Remote;

const HOME: &str = "https://open.audio";

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    results: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    id: u64,
    title: Option<String>,
    fid: Option<String>,
    listen_url: Option<String>,
    license: Option<String>,
    #[serde(default)]
    is_playable: bool,
    #[serde(default)]
    artist_credit: Vec<Credit>,
    attributed_to: Option<Person>,
    #[serde(default)]
    uploads: Vec<Upload>,
    album: Option<Album>,
    cover: Option<Cover>,
    #[serde(default)]
    downloads_count: u64,
}

#[derive(Deserialize)]
struct Credit {
    credit: Option<String>,
}

#[derive(Deserialize)]
struct Person {
    name: Option<String>,
}

#[derive(Deserialize)]
struct Upload {
    duration: Option<u64>,
}

#[derive(Deserialize)]
struct Album {
    title: Option<String>,
}

#[derive(Deserialize)]
struct Cover {
    urls: Option<Urls>,
}

#[derive(Deserialize)]
struct Urls {
    medium_square_crop: Option<String>,
}

impl Item {
    fn sound(&self) -> Option<String> {
        let path = self.listen_url.as_deref()?;
        let safe = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_');
        (path.starts_with("/api/v") && path.bytes().all(safe)).then(|| format!("{HOME}{path}"))
    }

    fn hit(self) -> Option<Hit> {
        self.sound().filter(|_| self.is_playable)?;
        let (license, url) = rights::license(self.license.as_deref()?)?;
        // «ana@open.audio» → «ana».
        let credit = self.artist_credit.into_iter().find_map(|a| a.credit);
        let credit = credit.map(|c| c.split('@').next().unwrap_or_default().to_owned());
        let person = self.attributed_to.and_then(|p| p.name);
        let artist = credit
            .filter(|c| !c.is_empty())
            .or_else(|| person.clone())
            .unwrap_or_default();
        Some(Hit {
            rights: Rights {
                license,
                url,
                by: person.unwrap_or_else(|| artist.clone()),
            },
            sure: false,
            plays: self.downloads_count,
            ..Hit::from(Track {
                source: Source::Funkwhale,
                id: self.id.to_string(),
                title: self.title?,
                artist,
                album: self.album.and_then(|a| a.title).unwrap_or_default(),
                dur_ms: self.uploads.first().and_then(|u| u.duration).unwrap_or(0) * 1000,
                art: self
                    .cover
                    .and_then(|c| c.urls?.medium_square_crop)
                    .unwrap_or_default(),
                genre: String::new(),
                link: self.fid.unwrap_or_default(),
            })
        })
    }
}

pub fn search(net: &Net, query: &str, limit: u32, page: u32) -> Result<Vec<Hit>> {
    let url = format!(
        "{HOME}/api/v2/tracks?q={}&playable=true&page_size={limit}&page={}",
        encode(query, false),
        page + 1
    );
    let page: Page = net.json(&url, 1 << 20)?;
    Ok(page.results.into_iter().filter_map(Item::hit).collect())
}

fn one(net: &Net, id: &str) -> Result<Item> {
    net.json(
        &format!("{HOME}/api/v2/tracks/{}", encode(id, false)),
        256 << 10,
    )
}

fn gone() -> Fault {
    Fault::new(Code::NotFound, "Ya no se puede oír en Funkwhale.")
}

pub fn track(net: &Net, id: &str) -> Result<Hit> {
    one(net, id)?.hit().ok_or_else(gone)
}

pub fn input(net: &Net, id: &str) -> Result<Input> {
    Ok(Input::Remote(Remote {
        kind: Kind::Secure,
        url: one(net, id)?.sound().ok_or_else(gone)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_carries_a_license() {
        let raw = r#"{"count":3,"results":[
            {"id":522802,"title":"Tema","fid":"https://open.audio/federation/music/tracks/a5","license":"cc0-1.0","is_playable":true,
             "artist_credit":[{"artist":{"id":1},"credit":"glitchfoss@open.audio","joinphrase":""}],"attributed_to":{"name":"Glitch"},
             "uploads":[{"duration":380,"mimetype":"audio/opus"}],"listen_url":"/api/v2/listen/a5e29fe7-7778/","album":null,"cover":null,"downloads_count":25},
            {"id":2,"title":"Sin licencia","license":null,"is_playable":true,"listen_url":"/api/v2/listen/b/","uploads":[]},
            {"id":3,"title":"Fuera","license":"cc-by-4.0","is_playable":true,"listen_url":"//evil.example/x","uploads":[]},
            {"id":4,"title":"Apagada","license":"cc-by-4.0","is_playable":false,"listen_url":"/api/v2/listen/c/","uploads":[]}
        ]}"#;
        let page: Page = serde_json::from_str(raw).unwrap();
        assert_eq!(
            page.results[0].sound().unwrap(),
            "https://open.audio/api/v2/listen/a5e29fe7-7778/"
        );
        let hits: Vec<Hit> = page.results.into_iter().filter_map(Item::hit).collect();
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        // Cualquiera sube ahí: no es de fiar por sí sola.
        assert!(!hit.sure);
        assert_eq!(
            (hit.track.artist.as_str(), hit.track.dur_ms),
            ("glitchfoss", 380_000)
        );
        assert_eq!(
            (hit.rights.license.as_str(), hit.rights.by.as_str()),
            ("CC0 1.0", "Glitch")
        );
    }
}
