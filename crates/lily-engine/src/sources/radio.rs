//! Emisoras de Radio Browser, <https://www.radio-browser.info>: directorio
//! libre y sin clave. Las emisoras son la única fuente que puede ir por http.

use std::sync::atomic::{AtomicUsize, Ordering};

use lily_proto::{Code, Fault, Source, Track};
use serde::Deserialize;

use crate::deck::Input;
use crate::net::{Kind, Net, Result, encode};
use crate::stream::Remote;

/// Servidores del directorio. Si uno no contesta, se pasa al siguiente.
const SERVERS: [&str; 4] = [
    "all.api.radio-browser.info",
    "de1.api.radio-browser.info",
    "de2.api.radio-browser.info",
    "fi1.api.radio-browser.info",
];
static GOOD: AtomicUsize = AtomicUsize::new(0);

#[derive(Deserialize)]
struct Item {
    stationuuid: String,
    name: Option<String>,
    url_resolved: Option<String>,
    url: Option<String>,
    homepage: Option<String>,
    favicon: Option<String>,
    tags: Option<String>,
    country: Option<String>,
    codec: Option<String>,
    #[serde(default)]
    hls: u8,
}

pub struct Station {
    pub track: Track,
    pub url: String,
}

fn station_of(item: Item) -> Option<Station> {
    // Ni HLS ni vídeo: el motor no los entiende.
    let codec = item.codec.unwrap_or_default().to_ascii_uppercase();
    let playable = ["MP3", "AAC", "OGG", "FLAC", "OPUS", "UNKNOWN", ""];
    if item.hls != 0
        || codec.contains(',')
        || !playable.iter().any(|p| codec.trim_end_matches('+') == *p)
    {
        return None;
    }
    let url = item.url_resolved.filter(|u| !u.is_empty()).or(item.url)?;
    crate::net::host(&url)?;
    let https = |url: Option<String>| {
        url.filter(|u| u.starts_with("https://"))
            .unwrap_or_default()
    };
    let tags = item.tags.unwrap_or_default();
    Some(Station {
        track: Track {
            source: Source::Radio,
            id: item.stationuuid,
            title: item.name?,
            artist: item.country.unwrap_or_default(),
            album: String::new(),
            dur_ms: 0,
            art: https(item.favicon),
            genre: tags.split(',').next().unwrap_or_default().to_owned(),
            link: https(item.homepage),
        },
        url,
    })
}

/// Prueba los servidores, empezando por el último que fue bien.
fn ask(net: &Net, path: &str) -> Result<Vec<Item>> {
    let first = GOOD.load(Ordering::Relaxed);
    let mut last = Fault::new(Code::Network, "El directorio de emisoras no contesta.");
    for i in 0..SERVERS.len() {
        let k = (first + i) % SERVERS.len();
        match net.json(&format!("https://{}/json/{path}", SERVERS[k]), 1 << 20) {
            Ok(list) => {
                GOOD.store(k, Ordering::Relaxed);
                return Ok(list);
            }
            Err(fault) => last = fault,
        }
    }
    Err(last)
}

pub fn search(net: &Net, query: &str, limit: u32, page: u32) -> Result<Vec<Track>> {
    let find = |field: &str| {
        ask(
            net,
            &format!(
                "stations/search?{field}={}&limit={limit}&offset={}&hidebroken=true&order=clickcount&reverse=true",
                encode(query, false),
                page * limit,
            ),
        )
    };
    let mut items = find("name")?;
    // «jazz» también es un género: se completa con las que lo llevan de etiqueta.
    if items.len() < limit as usize {
        items.extend(find("tag").unwrap_or_default());
    }
    let mut tracks: Vec<Track> = Vec::new();
    for station in items.into_iter().filter_map(station_of) {
        if tracks.len() < limit as usize && !tracks.iter().any(|t| t.id == station.track.id) {
            tracks.push(station.track);
        }
    }
    Ok(tracks)
}

pub fn station(net: &Net, id: &str) -> Result<Station> {
    ask(net, &format!("stations/byuuid/{}", encode(id, false)))?
        .into_iter()
        .find_map(station_of)
        .ok_or_else(|| {
            Fault::new(
                Code::NotFound,
                "Esa emisora ya no está o no se puede reproducir.",
            )
        })
}

pub fn input(net: &Net, id: &str) -> Result<Input> {
    let station = station(net, id)?;
    // El directorio pide que se avise de cada escucha: así ordena por uso.
    // Solo lleva el identificador de la emisora.
    let _ = ask_click(net, id);
    Ok(Input::Remote(Remote {
        kind: Kind::Radio,
        url: station.url,
    }))
}

fn ask_click(net: &Net, id: &str) -> Result<()> {
    let server = SERVERS[GOOD.load(Ordering::Relaxed) % SERVERS.len()];
    net.json::<serde::de::IgnoredAny>(
        &format!("https://{server}/json/url/{}", encode(id, false)),
        64 << 10,
    )
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(extra: &str) -> Option<Station> {
        let raw = format!(
            r#"{{"stationuuid":"d28420a4-eccf-47a2-ace1-088c7e7cb7e0","name":"Uno","url":"http://a.b/lista.m3u",
               "url_resolved":"http://a.b/en-vivo","homepage":"http://a.b","favicon":"https://a.b/i.png",
               "tags":"jazz,smooth","country":"Colombia","codec":"MP3","hls":0{extra}}}"#
        );
        station_of(serde_json::from_str(&raw).unwrap())
    }

    #[test]
    fn stations_and_what_cannot_be_played() {
        let s = one("").unwrap();
        assert_eq!(s.url, "http://a.b/en-vivo");
        assert_eq!(
            (s.track.genre.as_str(), s.track.artist.as_str()),
            ("jazz", "Colombia")
        );
        assert_eq!(
            (s.track.art.as_str(), s.track.link.as_str()),
            ("https://a.b/i.png", "")
        );
        assert!(s.track.clean().is_some());
        let raw = |codec: &str, hls: u8, url: &str| {
            station_of(Item {
                stationuuid: "x".into(),
                name: Some("X".into()),
                url_resolved: Some(url.into()),
                url: None,
                homepage: None,
                favicon: None,
                tags: None,
                country: None,
                codec: Some(codec.into()),
                hls,
            })
        };
        assert!(raw("AAC+", 0, "http://a/x").is_some());
        assert!(raw("AAC", 1, "http://a/x").is_none());
        assert!(raw("AAC,H.264", 0, "http://a/x").is_none());
        assert!(raw("MP3", 0, "rtsp://a/x").is_none());
    }
}
