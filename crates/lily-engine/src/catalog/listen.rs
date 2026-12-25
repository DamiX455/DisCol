//! ListenBrainz, de la misma fundación que MusicBrainz y sin clave:
//! <https://listenbrainz.readthedocs.io>, una pregunta por segundo. Dice qué
//! se oye en el mundo y completa lo que falta de una canción. Su laboratorio
//! (`labs`) pone el identificador a una canción por su título y su artista;
//! puede cambiar sin avisar, así que nada depende solo de él. Lo que contesta
//! «you need to provide an Auth token» no se usa: lo más oído de un artista, sus
//! discos más oídos y `metadata/lookup`.

use std::collections::HashMap;

use lily_proto::{AlbumCard, AlbumKind, Service, Site, Song, Version, valid_mbid};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::brainz::some;
use super::merge::Row;
use super::{links, version};
use crate::net::{Net, Result, Wait};
use crate::sources::year;
use crate::text;

const API: &str = "https://api.listenbrainz.org/1";
const LABS: &str = "https://labs.api.listenbrainz.org";
const MAX: u64 = 4 << 20;

/// Clave de la carátula de una edición, si tiene.
fn art(release: Option<String>) -> String {
    let release = release.filter(|r| valid_mbid(r));
    release.map(|r| format!("caa:r:{r}")).unwrap_or_default()
}

/// Cuánto se oyen unos artistas, álbumes o canciones.
pub fn popular(net: &Net, wait: &Wait, what: &str, ids: &[String]) -> Result<HashMap<String, u64>> {
    #[derive(Deserialize)]
    struct Count {
        #[serde(
            alias = "artist_mbid",
            alias = "recording_mbid",
            alias = "release_group_mbid"
        )]
        id: String,
        total_listen_count: Option<u64>,
    }
    let mut all = HashMap::new();
    // Mil de una vez, como mucho.
    for ids in ids.chunks(1_000) {
        let body = json!({ format!("{}_mbids", what.replace('-', "_")): ids }).to_string();
        let url = format!("{API}/popularity/{what}");
        let counts: Vec<Count> = net.ask(wait, &url, Some(&body), MAX)?;
        let known = counts.into_iter();
        all.extend(known.filter_map(|c| Some((c.id, c.total_listen_count?))));
    }
    Ok(all)
}

/// Apunta cuánto se oye cada canción.
pub fn popularity(net: &Net, wait: &Wait, rows: &mut [Row]) -> Result<()> {
    let ids: Vec<String> = rows.iter().map(|r| r.song.id.clone()).collect();
    let ids: Vec<String> = ids.into_iter().filter(|id| !id.is_empty()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let counts = popular(net, wait, "recording", &ids)?;
    for row in rows {
        row.listens = counts.get(&row.song.id).copied().unwrap_or(row.listens);
    }
    Ok(())
}

/// Pone a cada canción su identificador, por su título y su artista. Solo vale
/// si es la misma versión.
pub fn identify(net: &Net, wait: &Wait, rows: &mut [Row]) -> Result<()> {
    #[derive(Deserialize)]
    struct Match {
        index: usize,
        artist_credit_name: Option<String>,
        recording_name: Option<String>,
        recording_mbid: Option<String>,
        #[serde(default, deserialize_with = "some")]
        artist_mbids: Vec<String>,
    }
    let mut asked = Vec::new();
    let mut body = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let song = &row.song;
        if !song.id.is_empty() || row.name.is_empty() || song.artist.is_empty() {
            continue;
        }
        // «Tema (feat. Alguien)» no lo encuentra; «Tema», sí.
        let original = song.version == Version::Original;
        let title = if original { &row.name } else { &song.title };
        // Con varios artistas, a veces está solo a nombre del primero; y con
        // algo entre paréntesis, a veces sin ello.
        let first = lead(&song.artist);
        let alone = (first != song.artist).then_some((&first, title));
        let short = (original && row.short != row.name).then_some((&first, &row.short));
        for (artist, title) in [Some((&song.artist, title)), alone, short]
            .into_iter()
            .flatten()
        {
            asked.push(i);
            body.push(json!({ "artist_credit_name": artist, "recording_name": title }));
        }
    }
    if body.is_empty() {
        return Ok(());
    }
    let url = format!("{LABS}/acr-lookup/json");
    let body = serde_json::Value::from(body).to_string();
    let matches: Vec<Match> = net.ask(wait, &url, Some(&body), MAX)?;
    for found in matches {
        let Some(row) = asked.get(found.index).and_then(|i| rows.get_mut(*i)) else {
            continue;
        };
        let (Some(title), Some(id)) = (found.recording_name, found.recording_mbid) else {
            continue;
        };
        let artist = found.artist_credit_name.unwrap_or_default();
        let read = version::read(&title, &artist, "");
        let theirs =
            text::sings(&artist, &row.by) || text::sings(&row.song.artist, &text::artist(&artist));
        let named = row.named(&read.name);
        let same = named && read.version == row.song.version && read.tag == row.tag;
        let same = same && theirs;
        if row.song.id.is_empty() && same && valid_mbid(&id) {
            row.song.id = id;
            row.song.artist_id = found.artist_mbids.into_iter().next().unwrap_or_default();
            row.lead = lead(&artist);
        }
    }
    Ok(())
}

/// El primero de «Luis Fonsi feat. Daddy Yankee», como se escribe.
fn lead(artist: &str) -> String {
    let marks = [
        " feat. ",
        " ft. ",
        " featuring ",
        " & ",
        ", ",
        " x ",
        " with ",
        " y ",
    ];
    let end = marks.iter().filter_map(|m| artist.find(m)).min();
    artist[..end.unwrap_or(artist.len())].to_owned()
}

// Casi cualquier dato puede llegar como `null`.
#[derive(Deserialize)]
struct Details {
    artist: Option<Credit>,
    recording: Option<Recording>,
    release: Option<Release>,
}

#[derive(Deserialize, Default)]
struct Credit {
    name: Option<String>,
    #[serde(default, deserialize_with = "some")]
    artists: Vec<Named>,
}

#[derive(Deserialize)]
struct Named {
    artist_mbid: String,
    name: Option<String>,
}

#[derive(Deserialize, Default)]
struct Recording {
    first_release_date: Option<String>,
    #[serde(default, deserialize_with = "some")]
    isrcs: Vec<String>,
    length: Option<u64>,
    name: Option<String>,
    #[serde(default, deserialize_with = "some")]
    url_rels: Vec<Link>,
}

#[derive(Deserialize)]
struct Link {
    url: Option<String>,
}

#[derive(Deserialize)]
struct Release {
    name: Option<String>,
    release_group_mbid: Option<String>,
    caa_release_mbid: Option<String>,
    year: Option<u16>,
}

/// Completa las que ya tienen identificador: de quién es, año, disco, carátula
/// y enlaces.
pub fn details(net: &Net, wait: &Wait, rows: &mut [Row]) -> Result<()> {
    let ids: Vec<&str> = rows.iter().map(|r| r.song.id.as_str()).collect();
    let ids: Vec<&str> = ids.into_iter().filter(|id| !id.is_empty()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let body = json!({ "recording_mbids": ids, "inc": "artist release" }).to_string();
    let url = format!("{API}/metadata/recording/");
    let mut all: HashMap<String, Details> = net.ask(wait, &url, Some(&body), MAX)?;
    for row in rows {
        // Se pudo encontrar por su nombre corto: si no dura lo mismo, es otra.
        let known = all.get(&row.song.id).and_then(|d| d.recording.as_ref());
        if row.short != row.name
            && let Some(known) = known
        {
            let read = version::read(known.name.as_deref().unwrap_or_default(), "", "");
            let (mine, theirs) = (row.song.dur_ms, known.length.unwrap_or(0));
            let far = mine > 0 && theirs > 0 && mine.abs_diff(theirs) > 5_000;
            if far && read.name == row.short {
                (row.song.id, row.song.artist_id) = Default::default();
                row.listens = 0;
                continue;
            }
        }
        // Si dos filas son la misma, basta con completar una: luego se unen.
        let Some(found) = all.remove(&row.song.id) else {
            continue;
        };
        let (song, more) = (&mut row.song, found.recording.unwrap_or_default());
        let by = found.artist.unwrap_or_default();
        if song.title.is_empty() {
            song.title = more.name.unwrap_or_default();
        }
        if song.artist.is_empty() {
            song.artist = by.name.unwrap_or_default();
        }
        if let Some(first) = by.artists.into_iter().next() {
            row.lead = first.name.unwrap_or_default();
            song.artist_id = first.artist_mbid;
        }
        match year(&more.first_release_date.unwrap_or_default()) {
            0 => {}
            year => song.year = year,
        }
        if song.isrc.is_empty() {
            song.isrc = more.isrcs.into_iter().next().unwrap_or_default();
        }
        if song.dur_ms == 0 {
            song.dur_ms = more.length.unwrap_or(0);
        }
        for link in more.url_rels {
            if let Some(site) = link.url.as_deref().and_then(links::site) {
                links::add(&mut song.sites, site);
            }
        }
        if let Some(release) = found.release {
            if let Some(id) = release.release_group_mbid.filter(|id| valid_mbid(id)) {
                let name = release.name.unwrap_or_default();
                // «Es un sencillo» se dijo de otro disco.
                if text::title(&name) != text::title(&song.album) {
                    row.kind = AlbumKind::Album;
                }
                (song.album, song.album_id) = (name, id);
            }
            if song.art.is_empty() {
                song.art = art(release.caa_release_mbid);
            }
            if song.year == 0 {
                song.year = release.year.unwrap_or(0);
            }
        }
    }
    Ok(())
}

/// Pone el enlace exacto de Spotify o de Apple Music a las que no lo tienen.
pub fn exact(
    net: &Net,
    wait: &Wait,
    songs: &mut [&mut Song],
    service: Service,
    country: &str,
) -> Result<()> {
    #[derive(Deserialize)]
    struct Ids {
        recording_mbid: String,
        #[serde(
            default,
            alias = "spotify_track_ids",
            alias = "apple_music_track_ids",
            deserialize_with = "some"
        )]
        ids: Vec<String>,
    }
    let what = match service {
        Service::Spotify => "spotify-id-from-mbid",
        Service::AppleMusic => "apple-music-id-from-mbid",
        _ => return Ok(()),
    };
    let missing = |s: &Song| !s.id.is_empty() && s.link(service).is_none_or(|(_, exact)| !exact);
    let body: Vec<_> = songs
        .iter()
        .filter(|s| missing(s))
        .map(|s| json!({ "recording_mbid": s.id }))
        .collect();
    if body.is_empty() {
        return Ok(());
    }
    let body = serde_json::Value::from(body).to_string();
    let list: Vec<Ids> = net.ask(wait, &format!("{LABS}/{what}/json"), Some(&body), MAX)?;
    let ids: HashMap<String, Vec<String>> = list
        .into_iter()
        .map(|i| (i.recording_mbid, i.ids))
        .collect();
    for song in songs {
        // Con varios, el último es el de la edición de siempre.
        let Some(id) = ids.get(&song.id).and_then(|ids| ids.last()) else {
            continue;
        };
        let page = match service {
            Service::Spotify => format!("https://open.spotify.com/track/{id}"),
            _ => format!(
                "https://music.apple.com/{}/song/{id}",
                country.to_ascii_lowercase()
            ),
        };
        if let Some(site) = links::site(&page) {
            links::add(&mut song.sites, site);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Tag {
    #[serde(default)]
    count: i64,
    tag: String,
    /// Solo lo llevan los géneros de verdad.
    genre_mbid: Option<IgnoredAny>,
}

/// Los géneros, de más a menos votado.
fn genres(mut tags: Vec<Tag>) -> Vec<String> {
    tags.retain(|t| t.genre_mbid.is_some() && t.count > 0);
    tags.sort_by_key(|t| -t.count);
    let mut list: Vec<String> = Vec::new();
    for tag in tags {
        if !list.contains(&tag.tag) {
            list.push(tag.tag);
        }
    }
    list
}

/// Lo que salió en los últimos días, con el identificador de su artista.
pub fn fresh(net: &Net, wait: &Wait, days: u32) -> Result<Vec<AlbumCard>> {
    #[derive(Deserialize)]
    struct Page {
        payload: Payload,
    }
    #[derive(Deserialize)]
    struct Payload {
        releases: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        artist_credit_name: String,
        #[serde(default, deserialize_with = "some")]
        artist_mbids: Vec<String>,
        caa_release_mbid: Option<String>,
        release_date: Option<String>,
        release_group_mbid: Option<String>,
        release_group_primary_type: Option<String>,
        release_group_secondary_type: Option<String>,
        release_name: String,
    }
    let url = format!("{API}/explore/fresh-releases/?days={days}&past=true&future=false");
    let page: Page = net.ask(wait, &url, None, MAX)?;
    let mut list: Vec<AlbumCard> = Vec::new();
    for item in page.payload.releases {
        let kind = super::kind(
            item.release_group_primary_type.as_deref(),
            item.release_group_secondary_type.as_deref(),
        );
        let (Some(id), Some(artist)) = (item.release_group_mbid, item.artist_mbids.first()) else {
            continue;
        };
        // El mismo disco sale varias veces: en vinilo, en CD…
        if !valid_mbid(&id) || !valid_mbid(artist) || list.iter().any(|c| c.id == id) {
            continue;
        }
        list.push(AlbumCard {
            id,
            title: item.release_name,
            artist: item.artist_credit_name,
            artist_id: artist.clone(),
            kind,
            date: item.release_date.unwrap_or_default(),
            art: art(item.caa_release_mbid),
            sites: Vec::new(),
        });
    }
    Ok(list)
}

/// Lo que se sabe de un artista.
#[derive(Default, Serialize, Deserialize)]
pub struct About {
    pub name: String,
    pub genres: Vec<String>,
    pub sites: Vec<Site>,
    /// «Q44190».
    pub wikidata: String,
}

pub fn artist(net: &Net, wait: &Wait, id: &str) -> Result<About> {
    #[derive(Deserialize)]
    struct Item {
        name: String,
        rels: Option<HashMap<String, serde_json::Value>>,
        tag: Option<Tags>,
    }
    #[derive(Deserialize, Default)]
    struct Tags {
        #[serde(default, deserialize_with = "some")]
        artist: Vec<Tag>,
    }
    let url = format!("{API}/metadata/artist/?artist_mbids={id}&inc=artist%20tag");
    let list: Vec<Item> = net.ask(wait, &url, None, MAX)?;
    let Some(item) = list.into_iter().next() else {
        return Ok(About::default());
    };
    let mut about = About {
        name: item.name,
        genres: genres(item.tag.unwrap_or_default().artist),
        ..About::default()
    };
    for (what, url) in item.rels.iter().flatten() {
        let Some(url) = url.as_str() else { continue };
        if what == "wikidata" {
            about.wikidata = wikidata(url);
        } else if let Some(site) = links::site(url) {
            links::add(&mut about.sites, site);
        }
    }
    Ok(about)
}

/// «https://www.wikidata.org/wiki/Q44190» → «Q44190».
pub fn wikidata(url: &str) -> String {
    let code = url.rsplit('/').next().unwrap_or_default();
    let digits = code.strip_prefix('Q').unwrap_or_default();
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        code.to_owned()
    } else {
        String::new()
    }
}

/// La tarjeta de un álbum y la edición de la que sacar sus canciones.
pub fn album(net: &Net, wait: &Wait, id: &str) -> Result<(AlbumCard, String)> {
    #[derive(Deserialize)]
    struct Item {
        artist: Option<Credit>,
        release_group: Option<Group>,
    }
    #[derive(Deserialize)]
    struct Group {
        caa_release_mbid: Option<String>,
        date: Option<String>,
        name: Option<String>,
        #[serde(rename = "type")]
        kind: Option<String>,
    }
    let url =
        format!("{API}/metadata/release_group/?release_group_mbids={id}&inc=artist%20release");
    let mut all: HashMap<String, Item> = net.ask(wait, &url, None, MAX)?;
    let gone = || lily_proto::Fault::new(lily_proto::Code::NotFound, "No se encontró ese álbum.");
    let item = all.remove(id).ok_or_else(gone)?;
    let group = item.release_group.ok_or_else(gone)?;
    let release = group.caa_release_mbid.filter(|r| valid_mbid(r));
    let by = item.artist.unwrap_or_default();
    let artist = by.name.unwrap_or_default();
    let first = by.artists.into_iter().next();
    let artist_id = first.map(|a| a.artist_mbid).unwrap_or_default();
    let card = AlbumCard {
        id: id.into(),
        title: group.name.unwrap_or_default(),
        artist,
        artist_id,
        kind: super::kind(group.kind.as_deref(), None),
        date: group.date.unwrap_or_default(),
        art: art(release.clone()),
        sites: Vec::new(),
    };
    Ok((card, release.unwrap_or_default()))
}

/// Los de una lista de álbumes que son de alguno de esos artistas.
pub fn of_artists(cards: &[AlbumCard], artists: &[String]) -> Vec<AlbumCard> {
    let wanted: Vec<String> = artists.iter().map(|a| text::artist(a)).collect();
    let mine = |c: &&AlbumCard| wanted.contains(&text::artist(&c.artist));
    cards.iter().filter(mine).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_empty_answers_are_read() {
        // Recortado de una respuesta de verdad: sin códigos llega `null`.
        let raw = r#"{"0a1b2c3d-0000-4000-8000-000000000001":{
            "artist":{"artist_credit_id":1,"name":"Adele","artists":[
                {"artist_mbid":"cc2c9c3c-b7bc-4b8b-84d8-4fbd8779e493","begin_year":1988,"join_phrase":"","name":"Adele","rels":{},"type":"Person"}]},
            "recording":{"first_release_date":"2015-10-23","isrcs":null,"length":295000,"name":"Hello","rels":[]},
            "release":{"caa_id":null,"caa_release_mbid":null,"mbid":"x","name":"25","release_group_mbid":null,"year":null}},
          "0a1b2c3d-0000-4000-8000-000000000002":{"artist":null,"recording":null,"release":null}}"#;
        let all: HashMap<String, Details> = serde_json::from_str(raw).unwrap();
        let one = &all["0a1b2c3d-0000-4000-8000-000000000001"];
        let recording = one.recording.as_ref().unwrap();
        assert_eq!(
            (recording.length, recording.isrcs.len()),
            (Some(295_000), 0)
        );
        assert_eq!(one.artist.as_ref().unwrap().artists.len(), 1);
        assert!(
            all["0a1b2c3d-0000-4000-8000-000000000002"]
                .release
                .is_none()
        );
    }

    #[test]
    fn genres_and_names() {
        let tags: Vec<Tag> = serde_json::from_str(
            r#"[{"count":2,"tag":"seen live"},{"count":3,"tag":"rock","genre_mbid":"x"},
                {"count":9,"tag":"alternative rock","genre_mbid":"y"},{"count":0,"tag":"jazz","genre_mbid":"z"}]"#,
        )
        .unwrap();
        assert_eq!(genres(tags), ["alternative rock", "rock"]);
        assert_eq!(lead("Luis Fonsi feat. Daddy Yankee"), "Luis Fonsi");
        assert_eq!(lead("Radiohead"), "Radiohead");
        assert_eq!(wikidata("https://www.wikidata.org/wiki/Q44190"), "Q44190");
        assert_eq!(wikidata("https://www.wikidata.org/wiki/Q4<x>"), "");
        assert_eq!(
            super::super::kind(Some("Album"), Some("Live")),
            AlbumKind::Live
        );
    }
}
