//! El buscador público de Apple, sin clave:
//! <https://performance-partners.apple.com/search-api>, unas veinte preguntas
//! por minuto. Da qué canciones hay, en qué orden las busca la gente y su
//! enlace. Sus carátulas no se usan, y un fragmento solo se oye: sus
//! condiciones no dejan guardar ni una cosa ni la otra.

use lily_proto::{AlbumCard, AlbumKind, Code, Fault, Site, Song, Source, Track};
use serde::Deserialize;

use super::links;
use super::merge::Row;
use crate::deck::Input;
use crate::net::{Kind, Net, Result, Wait, encode};
use crate::sources::year;
use crate::stream::Remote;

const API: &str = "https://itunes.apple.com";
/// De dónde salen sus fragmentos.
const PIECES: &str = "https://audio-ssl.itunes.apple.com/";
const MAX: u64 = 1 << 20;
/// Lo que dura un fragmento.
const PIECE_MS: u64 = 30_000;

#[derive(Deserialize)]
struct Found {
    #[serde(default)]
    results: Vec<Item>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Item {
    track_id: u64,
    collection_id: u64,
    track_name: String,
    artist_name: String,
    collection_name: String,
    track_view_url: String,
    collection_view_url: String,
    preview_url: String,
    track_time_millis: u64,
    release_date: String,
    primary_genre_name: String,
}

/// «Hello - Single» → («Hello», sencillo).
fn album(name: &str) -> (&str, AlbumKind) {
    if let Some(name) = name.strip_suffix(" - Single") {
        (name, AlbumKind::Single)
    } else if let Some(name) = name.strip_suffix(" - EP") {
        (name, AlbumKind::Ep)
    } else {
        (name, AlbumKind::Album)
    }
}

impl Item {
    fn row(self, rank: u32) -> Option<Row> {
        let page = links::apple(&self.track_view_url)?;
        if self.track_id == 0 || self.track_name.is_empty() {
            return None;
        }
        let (album, kind) = album(&self.collection_name);
        let mut song = Song {
            title: self.track_name,
            artist: self.artist_name,
            album: album.into(),
            year: year(&self.release_date),
            dur_ms: self.track_time_millis,
            genre: self.primary_genre_name,
            ..Song::default()
        };
        if !self.preview_url.is_empty() {
            links::add(
                &mut song.sites,
                Site::Preview {
                    track: Track {
                        source: Source::Preview,
                        id: self.track_id.to_string(),
                        title: song.title.clone(),
                        artist: song.artist.clone(),
                        album: song.album.clone(),
                        dur_ms: PIECE_MS,
                        art: String::new(),
                        genre: song.genre.clone(),
                        link: page.clone(),
                    },
                },
            );
        }
        if let Some(site) = links::site(&page) {
            links::add(&mut song.sites, site);
        }
        Some(
            Row {
                song,
                rank,
                kind,
                ..Row::default()
            }
            .ready(),
        )
    }
}

fn ask(net: &Net, wait: &Wait, path: &str) -> Result<Vec<Item>> {
    let found: Found = net.ask(wait, &format!("{API}/{path}"), None, MAX)?;
    Ok(found.results)
}

/// Las canciones, en el orden en que las pone Apple. Vale a medio escribir.
pub fn songs(net: &Net, wait: &Wait, text: &str, country: &str, limit: u32) -> Result<Vec<Row>> {
    let items = ask(
        net,
        wait,
        &format!(
            "search?term={}&media=music&entity=song&limit={limit}&country={country}",
            encode(text, false)
        ),
    )?;
    let rows = items.into_iter().zip(1..);
    Ok(rows.filter_map(|(item, rank)| item.row(rank)).collect())
}

/// Una canción por su número.
pub fn song(net: &Net, wait: &Wait, id: &str, country: &str) -> Result<Row> {
    one(net, wait, id, country)?.row(1).ok_or_else(gone)
}

fn one(net: &Net, wait: &Wait, id: &str, country: &str) -> Result<Item> {
    let path = format!("lookup?id={}&country={country}", encode(id, false));
    let items = ask(net, wait, &path)?;
    items
        .into_iter()
        .find(|i| i.track_id.to_string() == id)
        .ok_or_else(gone)
}

fn gone() -> Fault {
    Fault::new(Code::NotFound, "Ya no está en Apple Music.")
}

/// Álbumes con ese nombre, y el número con el que se piden sus canciones.
pub fn albums(net: &Net, wait: &Wait, text: &str, country: &str) -> Result<Vec<(AlbumCard, u64)>> {
    let items = ask(
        net,
        wait,
        &format!(
            "search?term={}&media=music&entity=album&limit=25&country={country}",
            encode(text, false)
        ),
    )?;
    Ok(items
        .into_iter()
        .filter(|i| i.collection_id > 0)
        .map(|item| {
            let (title, kind) = album(&item.collection_name);
            let page = links::apple(&item.collection_view_url);
            let card = AlbumCard {
                title: title.into(),
                artist: item.artist_name.clone(),
                kind,
                date: item.release_date.get(..10).unwrap_or_default().into(),
                sites: page.and_then(|p| links::site(&p)).into_iter().collect(),
                ..AlbumCard::default()
            };
            (card, item.collection_id)
        })
        .collect())
}

/// Las canciones de un álbum, en su orden.
pub fn tracks(net: &Net, wait: &Wait, album: u64, country: &str) -> Result<Vec<Row>> {
    let path = format!("lookup?id={album}&entity=song&limit=200&country={country}");
    let items = ask(net, wait, &path)?;
    // El primero es el propio álbum.
    Ok(items.into_iter().filter_map(|i| i.row(1)).collect())
}

/// Un fragmento, y dónde está ahora su sonido: nunca se guarda.
pub fn piece(net: &Net, country: &str, id: &str) -> Result<(Track, Input)> {
    let item = one(net, &Wait::secs(10), id, country)?;
    let url = item.preview_url.clone();
    if !url.starts_with(PIECES) {
        return Err(gone());
    }
    let row = item.row(1).ok_or_else(gone)?;
    let track = row.song.preview().cloned().ok_or_else(gone)?;
    let kind = Kind::Secure;
    Ok((track, Input::Remote(Remote { kind, url })))
}

#[cfg(test)]
mod tests {
    use lily_proto::{Plays, Service};

    use super::*;

    const RAW: &str = r#"{"resultCount":4,"results":[
        {"wrapperType":"track","kind":"song","artistId":262836961,"collectionId":1544494115,"trackId":1544494392,
         "artistName":"Adele","collectionName":"25","trackName":"Hello",
         "trackViewUrl":"https://music.apple.com/us/album/hello/1544494115?i=1544494392&uo=4",
         "previewUrl":"https://audio-ssl.itunes.apple.com/itunes-assets/x/mzaf_1.plus.aac.p.m4a",
         "artworkUrl100":"https://is1-ssl.mzstatic.com/a.jpg","releaseDate":"2015-10-23T07:00:00Z",
         "trackTimeMillis":295502,"primaryGenreName":"Pop","isStreamable":true},
        {"trackId":2,"trackName":"Creep","artistName":"Radiohead","collectionName":"Creep - EP",
         "trackViewUrl":"https://music.apple.com/us/album/creep/1?i=2&uo=4"},
        {"trackId":3,"trackName":"Mala","artistName":"X","trackViewUrl":"https://evil.example/?i=3"},
        {"wrapperType":"collection","collectionId":9,"collectionName":"25 - Single","artistName":"Adele",
         "collectionViewUrl":"https://music.apple.com/us/album/25/9?uo=4","releaseDate":"2015-11-20T08:00:00Z"}
    ]}"#;

    #[test]
    fn songs_bring_their_place_and_their_page() {
        let found: Found = serde_json::from_str(RAW).unwrap();
        let items = found.results.into_iter().zip(1..);
        let rows: Vec<Row> = items.filter_map(|(i, rank)| i.row(rank)).collect();
        assert_eq!(rows.len(), 2);
        let song = &rows[0].song;
        assert_eq!((rows[0].rank, song.year, song.dur_ms), (1, 2015, 295_502));
        assert_eq!(
            song.link(Service::AppleMusic),
            Some((
                "https://music.apple.com/us/album/hello/1544494115?i=1544494392",
                true
            ))
        );
        // El fragmento no se hace pasar por la canción, ni trae su carátula.
        let piece = song.preview().unwrap();
        assert_eq!((piece.id.as_str(), piece.dur_ms), ("1544494392", 30_000));
        assert!(song.art.is_empty() && song.clone().clean().plays == Plays::Preview);
        assert_eq!(
            (rows[1].kind, rows[1].song.album.as_str()),
            (AlbumKind::Ep, "Creep")
        );
        assert!(rows[1].song.preview().is_none());
    }
}
