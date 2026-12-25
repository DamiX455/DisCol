//! Audius: API pública y sin clave, <https://docs.audius.co>. Solo canciones
//! que su autor deja oír gratis; las de pago se saltan.
//!
//! Sube quien quiere: solo se da por buena la de una cuenta verificada o la
//! que llegó de una distribuidora. De las demás se dice la licencia que
//! pusieron, pero no se toman por la canción de otro.

use lily_proto::{Code, Fault, ListCard, Rights, Source, Track, Version};
use serde::Deserialize;

use super::{Hit, rights};
use crate::deck::Input;
use crate::net::{APP, Kind, Net, Result, encode};
use crate::stream::Remote;

const API: &str = "https://api.audius.co/v1";
/// La licencia de todo lo que no trae otra, y dónde se lee.
const OPEN_MUSIC: (&str, &str) = (
    "Audius Open Music License",
    "https://openaudiofoundation.org/open-music-license.pdf",
);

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
    license: Option<String>,
    isrc: Option<String>,
    bpm: Option<f64>,
    release_date: Option<String>,
    play_count: Option<u64>,
    /// La distribuidora que la entregó, si no la subió una persona.
    ddex_app: Option<String>,
    remix_of: Option<Remix>,
    cover_original_artist: Option<String>,
}

/// Llega siempre: solo es un remix si dice de qué.
#[derive(Deserialize)]
struct Remix {
    tracks: Option<Vec<serde::de::IgnoredAny>>,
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
    #[serde(default)]
    is_verified: Option<bool>,
}

#[derive(Deserialize)]
struct Album {
    playlist_name: Option<String>,
}

fn hit_of(item: Item) -> Option<Hit> {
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
    let full = |text: &Option<String>| text.as_deref().is_some_and(|t| !t.trim().is_empty());
    let verified = item.user.as_ref().and_then(|u| u.is_verified) == Some(true);
    let sure = verified || full(&item.ddex_app);
    let version = if item
        .remix_of
        .and_then(|r| r.tracks)
        .is_some_and(|t| !t.is_empty())
    {
        Some(Version::Remix)
    } else if full(&item.cover_original_artist) {
        Some(Version::Cover)
    } else {
        None
    };
    // La fecha de quien la subió por su cuenta suele ser la de ese día.
    let date = item.release_date.filter(|_| sure).unwrap_or_default();
    let artist = item.user.and_then(|u| u.name).unwrap_or_default();
    let (license, url) = item
        .license
        .and_then(|l| rights::license(&l))
        .unwrap_or((OPEN_MUSIC.0.into(), OPEN_MUSIC.1.into()));
    Some(Hit {
        rights: Rights {
            license,
            url,
            by: artist.clone(),
        },
        sure,
        version,
        isrc: item.isrc.unwrap_or_default(),
        year: super::year(&date),
        bpm: item.bpm.map_or(0, super::bpm),
        plays: item.play_count.unwrap_or(0),
        ..Hit::from(Track {
            source: Source::Audius,
            id: item.id,
            title: item.title?,
            artist,
            album: item
                .album_backlink
                .and_then(|a| a.playlist_name)
                .unwrap_or_default(),
            dur_ms: (item.duration.unwrap_or(0.).max(0.) * 1000.) as u64,
            art,
            genre: item.genre.unwrap_or_default(),
            link: link.unwrap_or_default(),
        })
    })
}

fn item(net: &Net, id: &str) -> Result<Item> {
    let url = format!("{API}/tracks/{}?app_name={APP}", encode(id, false));
    let page: Page<Item> = net.json(&url, 256 << 10)?;
    page.data
        .ok_or_else(|| Fault::new(Code::NotFound, "Esa canción ya no está en Audius."))
}

/// La misma carátula en otros servidores: los de Audius se caen a menudo.
pub fn mirrors(net: &Net, id: &str) -> Vec<String> {
    let artwork = item(net, id).ok().and_then(|i| i.artwork);
    artwork.map(|a| a.copies()).unwrap_or_default()
}

fn hits(net: &Net, url: &str) -> Result<Vec<Hit>> {
    // Cada canción trae unos 6 KB que no se usan.
    let page: Page<Vec<Item>> = net.json(url, 2 << 20)?;
    let items = page.data.unwrap_or_default().into_iter();
    Ok(items.filter_map(hit_of).collect())
}

pub fn search(net: &Net, query: &str, limit: u32, page: u32) -> Result<Vec<Hit>> {
    hits(
        net,
        &format!(
            "{API}/tracks/search?query={}&limit={limit}&offset={}&app_name={APP}",
            encode(query, false),
            page * limit,
        ),
    )
}

pub fn track(net: &Net, id: &str) -> Result<Hit> {
    hit_of(item(net, id)?)
        .ok_or_else(|| Fault::new(Code::NotFound, "Esa canción ya no se puede oír gratis."))
}

/// Listas públicas que se llaman así.
pub fn lists(net: &Net, query: &str, limit: u32) -> Result<Vec<ListCard>> {
    #[derive(Deserialize)]
    struct List {
        id: String,
        playlist_name: Option<String>,
        #[serde(default)]
        track_count: u32,
        user: Option<User>,
        #[serde(default)]
        is_private: bool,
        #[serde(default)]
        is_album: bool,
    }
    let url = format!(
        "{API}/playlists/search?query={}&limit={limit}&app_name={APP}",
        encode(query, false),
    );
    // Trae la ficha entera de cada una de sus canciones.
    let page: Page<Vec<List>> = net.json(&url, 4 << 20)?;
    let lists = page.data.unwrap_or_default().into_iter();
    Ok(lists
        .filter(|l| !l.is_private && !l.is_album && l.track_count > 0)
        .filter_map(|l| {
            Some(ListCard {
                source: Source::Audius,
                name: lily_proto::plain(&l.playlist_name?, 120),
                owner: lily_proto::plain(&l.user.and_then(|u| u.name).unwrap_or_default(), 120),
                count: l.track_count,
                id: l.id,
            })
        })
        .filter(|l| !l.name.is_empty() && lily_proto::valid_id(l.source, &l.id))
        .collect())
}

/// Las canciones de una de esas listas.
pub fn list(net: &Net, id: &str) -> Result<Vec<Hit>> {
    hits(
        net,
        &format!(
            "{API}/playlists/{}/tracks?app_name={APP}",
            encode(id, false)
        ),
    )
}

pub fn input(id: &str) -> Input {
    Input::Remote(Remote {
        kind: Kind::Secure,
        url: format!("{API}/tracks/{}/stream?app_name={APP}", encode(id, false)),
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
        let hits = items.into_iter().filter_map(hit_of);
        let tracks: Vec<Track> = hits.map(|h| h.track).collect();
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

    #[test]
    fn only_some_accounts_are_to_be_trusted() {
        let raw = r#"{"data":[
            {"id":"A1","title":"Luz","license":null,"isrc":"QZ-AB1-23-00001","bpm":127.6,"release_date":"2023-02-01T00:00:00Z","play_count":90,
             "user":{"name":"Marea","is_verified":true},"remix_of":{"tracks":[]},"ddex_app":""},
            {"id":"A2","title":"Luz","license":"Attribution ShareAlike CC BY-SA","release_date":"2026-03-10T20:42:51Z",
             "user":{"name":"Marea","is_verified":false},"remix_of":{"tracks":[{"parent_track_id":"x"}]},"ddex_app":null},
            {"id":"A3","title":"Luz","license":"All rights reserved","user":{"name":"Un sello","is_verified":false},"ddex_app":"0x1",
             "cover_original_artist":"Marea"}
        ]}"#;
        let page: Page<Vec<Item>> = serde_json::from_str(raw).unwrap();
        let hits = page.data.unwrap().into_iter().filter_map(hit_of);
        let hits: Vec<Hit> = hits.filter_map(Hit::clean).collect();
        let short: Vec<_> = hits.iter().map(|h| (h.sure, h.version, h.year)).collect();
        assert_eq!(
            short,
            [
                (true, None, 2023),
                (false, Some(Version::Remix), 0),
                (true, Some(Version::Cover), 0)
            ]
        );
        assert_eq!((hits[0].isrc.as_str(), hits[0].bpm), ("QZAB12300001", 128));
        assert_eq!(hits[0].rights.license, "Audius Open Music License");
        assert_eq!(hits[1].rights.license, "CC BY-SA");
        assert_eq!(hits[2].rights.by, "Un sello");
    }
}
