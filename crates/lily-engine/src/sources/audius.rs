//! Audius: API pública y sin clave, <https://docs.audius.co>. Solo canciones
//! que su autor deja oír gratis; las de pago se saltan.

use lily_proto::{Code, Fault, Source, Track};
use serde::Deserialize;

use crate::deck::Input;
use crate::net::{Kind, Net, Result, encode};
use crate::stream::Remote;

const API: &str = "https://api.audius.co/v1";

#[derive(Deserialize)]
struct Page<T> {
    data: Option<T>,
}

#[derive(Deserialize)]
struct Item {
    id: String,
    title: Option<String>,
    duration: Option<f64>,
    genre: Option<String>,
    permalink: Option<String>,
    artwork: Option<Artwork>,
    user: Option<User>,
    album_backlink: Option<Album>,
    #[serde(default)]
    is_stream_gated: Option<bool>,
    #[serde(default)]
    is_streamable: Option<bool>,
    #[serde(default)]
    is_delete: Option<bool>,
}

#[derive(Deserialize)]
struct Artwork {
    #[serde(rename = "480x480")]
    medium: Option<String>,
    #[serde(rename = "150x150")]
    small: Option<String>,
    /// Otros servidores con la misma imagen.
    mirrors: Option<Vec<String>>,
}

impl Artwork {
    fn copies(&self) -> Vec<String> {
        let first = self.medium.as_deref().or(self.small.as_deref());
        let path = first
            .and_then(|u| u.strip_prefix("https://")?.split_once('/'))
            .map(|(_, path)| path);
        let Some(path) = path else { return Vec::new() };
        self.mirrors
            .iter()
            .flatten()
            .take(3)
            .map(|m| format!("{}/{path}", m.trim_end_matches('/')))
            .collect()
    }
}

#[derive(Deserialize)]
struct User {
    name: Option<String>,
}

#[derive(Deserialize)]
struct Album {
    playlist_name: Option<String>,
}

fn track_of(item: Item) -> Option<Track> {
    if item.is_stream_gated == Some(true)
        || item.is_streamable == Some(false)
        || item.is_delete == Some(true)
    {
        return None;
    }
    let art = item
        .artwork
        .and_then(|a| a.medium.or(a.small))
        .unwrap_or_default();
    let link = item
        .permalink
        .filter(|p| p.starts_with('/'))
        .map(|p| format!("https://audius.co{p}"));
    Some(Track {
        source: Source::Audius,
        id: item.id,
        title: item.title?,
        artist: item.user.and_then(|u| u.name).unwrap_or_default(),
        album: item
            .album_backlink
            .and_then(|a| a.playlist_name)
            .unwrap_or_default(),
        dur_ms: (item.duration.unwrap_or(0.).max(0.) * 1000.) as u64,
        art,
        genre: item.genre.unwrap_or_default(),
        link: link.unwrap_or_default(),
    })
}

fn item(net: &Net, id: &str) -> Result<Item> {
    let url = format!("{API}/tracks/{}?app_name=DisCol", encode(id, false));
    let page: Page<Item> = net.json(&url, 256 << 10)?;
    page.data
        .ok_or_else(|| Fault::new(Code::NotFound, "Esa canción ya no está en Audius."))
}

/// La misma carátula en otros servidores: los de Audius se caen a menudo.
pub fn mirrors(net: &Net, id: &str) -> Vec<String> {
    let artwork = item(net, id).ok().and_then(|i| i.artwork);
    artwork.map(|a| a.copies()).unwrap_or_default()
}

pub fn search(net: &Net, query: &str, limit: u32, page: u32) -> Result<Vec<Track>> {
    let url = format!(
        "{API}/tracks/search?query={}&limit={limit}&offset={}&app_name=DisCol",
        encode(query, false),
        page * limit,
    );
    // Cada canción trae unos 6 KB que no se usan.
    let page: Page<Vec<Item>> = net.json(&url, 2 << 20)?;
    Ok(page
        .data
        .unwrap_or_default()
        .into_iter()
        .filter_map(track_of)
        .collect())
}

pub fn track(net: &Net, id: &str) -> Result<Track> {
    track_of(item(net, id)?)
        .ok_or_else(|| Fault::new(Code::NotFound, "Esa canción ya no se puede oír gratis."))
}

pub fn input(id: &str) -> Input {
    Input::Remote(Remote {
        kind: Kind::Secure,
        url: format!("{API}/tracks/{}/stream?app_name=DisCol", encode(id, false)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tracks_and_skips_the_paid_ones() {
        let raw = r#"{"data":[
            {"id":"YmJWK","title":"Mezcla","duration":1690,"genre":"Electronic","permalink":"/ana/mezcla",
             "artwork":{"150x150":"https://a/150.jpg","480x480":"https://a/480.jpg","mirrors":["https://b"]},
             "user":{"name":"Ana","bio":null},"is_stream_gated":false,"is_streamable":true,"album_backlink":null},
            {"id":"P1","title":"De pago","is_stream_gated":true,"user":{"name":"X"}},
            {"id":"P2","title":"Borrada","is_delete":true},
            {"id":"P3","title":null},
            {"id":"P4","title":"Sin nada","artwork":null,"user":null,"album_backlink":{"playlist_name":"Disco"}}
        ]}"#;
        let page: Page<Vec<Item>> = serde_json::from_str(raw).unwrap();
        let items = page.data.unwrap();
        assert_eq!(
            items[0].artwork.as_ref().unwrap().copies(),
            ["https://b/480.jpg"]
        );
        let tracks: Vec<Track> = items.into_iter().filter_map(track_of).collect();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].dur_ms, 1_690_000);
        assert_eq!(tracks[0].art, "https://a/480.jpg");
        assert_eq!(tracks[0].link, "https://audius.co/ana/mezcla");
        assert_eq!(
            (tracks[1].album.as_str(), tracks[1].artist.as_str()),
            ("Disco", "")
        );
        // Sin resultados también vale.
        assert!(
            serde_json::from_str::<Page<Vec<Item>>>(r#"{"data":null}"#)
                .unwrap()
                .data
                .is_none()
        );
    }
}
