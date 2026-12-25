//! MusicBrainz, la base de datos libre de la música, sin clave:
//! <https://musicbrainz.org/doc/MusicBrainz_API>, una pregunta por segundo. Su
//! servidor contesta muchas veces que está ocupado: se insiste mientras quede
//! tiempo, y nada de lo que se enseña depende solo de él.

use std::collections::HashMap;
use std::fmt;

use lily_proto::{
    Album, AlbumCard, AlbumKind, ArtistCard, Code, Credit, Fault, Filters, Role, Site, Song,
    Version, valid_mbid,
};
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::links::{self, Kind};
use super::merge::{Row, place};
use super::{genre, kind, listen};
use crate::net::{Net, Result, Wait, encode};
use crate::sources::year;
use crate::text::{self, fold};

const API: &str = "https://musicbrainz.org/ws/2";
const MAX: u64 = 4 << 20;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Named {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct Who {
    name: String,
    #[serde(default)]
    joinphrase: Option<String>,
    artist: Named,
}

/// «Luis Fonsi feat. Daddy Yankee», su primer artista y quién es.
fn credit(list: Vec<Who>) -> (String, String, String) {
    let mut all = String::new();
    for who in &list {
        all.push_str(&who.name);
        all.push_str(who.joinphrase.as_deref().unwrap_or_default());
    }
    let (lead, id) = list
        .into_iter()
        .next()
        .map_or_else(Default::default, |w| (w.name, w.artist.id));
    (all, lead, id)
}

#[derive(Deserialize)]
struct Tag {
    #[serde(default)]
    count: i64,
    name: String,
}

/// Los más votados primero.
fn tags(mut list: Vec<Tag>) -> Vec<String> {
    list.retain(|t| t.count > 0);
    list.sort_by_key(|t| -t.count);
    list.into_iter().map(|t| t.name).take(12).collect()
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "kebab-case", default)]
struct Group {
    id: String,
    title: String,
    primary_type: Option<String>,
    #[serde(deserialize_with = "some")]
    secondary_types: Vec<String>,
    first_release_date: Option<String>,
    #[serde(deserialize_with = "some")]
    artist_credit: Vec<Who>,
    #[serde(deserialize_with = "some")]
    genres: Vec<Tag>,
}

/// Una lista que a veces llega como `null`.
pub fn some<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    from: D,
) -> std::result::Result<Vec<T>, D::Error> {
    Ok(Option::deserialize(from)?.unwrap_or_default())
}

impl Group {
    fn kind(&self) -> AlbumKind {
        kind(
            self.primary_type.as_deref(),
            self.secondary_types.first().map(String::as_str),
        )
    }

    fn card(self) -> Option<AlbumCard> {
        let kind = self.kind();
        let (artist, _, artist_id) = credit(self.artist_credit);
        valid_mbid(&self.id).then(|| AlbumCard {
            title: self.title,
            artist,
            artist_id,
            kind,
            date: self.first_release_date.unwrap_or_default(),
            art: format!("caa:rg:{}", self.id),
            id: self.id,
            sites: Vec::new(),
        })
    }
}

/// Los discos donde está una canción, resumidos según llegan: el de verdad, y
/// si todos son de una clase. Una muy conocida está en cientos.
#[derive(Default)]
struct Discs {
    best: Option<((u8, String), Group, String)>,
    count: usize,
    live: usize,
    remix: usize,
    mixed: usize,
}

impl<'de> Deserialize<'de> for Discs {
    fn deserialize<D: Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        struct Release {
            #[serde(default)]
            id: String,
            status: Option<String>,
            date: Option<String>,
            release_group: Option<Group>,
        }
        struct Fold;
        impl<'de> Visitor<'de> for Fold {
            type Value = Discs;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("los discos de una canción")
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Discs, A::Error> {
                let mut discs = Discs::default();
                while let Some(release) = seq.next_element::<Release>()? {
                    let Some(group) = release.release_group else {
                        continue;
                    };
                    let is = |what: &str| group.secondary_types.iter().any(|t| t == what);
                    discs.count += 1;
                    discs.live += usize::from(is("Live"));
                    discs.remix += usize::from(is("Remix"));
                    discs.mixed += usize::from(is("DJ-mix"));
                    let kind = place(group.kind());
                    let official = release.status.is_none_or(|s| s == "Official");
                    let date = release.date.filter(|d| !d.is_empty());
                    let place = (
                        kind + if official { 0 } else { 10 },
                        date.unwrap_or("9999".into()),
                    );
                    if discs.best.as_ref().is_none_or(|(best, ..)| place < *best) {
                        discs.best = Some((place, group, release.id));
                    }
                }
                Ok(discs)
            }
        }
        from.deserialize_seq(Fold)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Recording {
    id: String,
    title: String,
    length: Option<u64>,
    video: Option<bool>,
    disambiguation: Option<String>,
    #[serde(default, deserialize_with = "some")]
    isrcs: Vec<String>,
    #[serde(default, deserialize_with = "some")]
    tags: Vec<Tag>,
    #[serde(default, deserialize_with = "some")]
    genres: Vec<Tag>,
    #[serde(default, deserialize_with = "some")]
    artist_credit: Vec<Who>,
    first_release_date: Option<String>,
    #[serde(default)]
    releases: Discs,
    #[serde(default, deserialize_with = "some")]
    relations: Vec<Relation>,
}

impl Recording {
    fn row(self) -> Option<Row> {
        if self.video == Some(true) || !valid_mbid(&self.id) {
            return None;
        }
        let discs = self.releases;
        let all = |n: usize| n > 0 && n == discs.count;
        // El original también sale en discos en directo y en recopilatorios:
        // solo es un directo si todos lo son.
        let version = if all(discs.live) {
            Version::Live
        } else if all(discs.remix) {
            Version::Remix
        } else if all(discs.mixed) {
            Version::Other
        } else {
            Version::Original
        };
        let (artist, lead, artist_id) = credit(self.artist_credit);
        let (kind, album, album_id) = discs
            .best
            .map_or_else(Default::default, |(_, g, _)| (g.kind(), g.title, g.id));
        let tags = tags(if self.genres.is_empty() {
            self.tags
        } else {
            self.genres
        });
        Some(
            Row {
                song: Song {
                    id: self.id,
                    title: self.title,
                    artist,
                    artist_id,
                    album,
                    year: year(&self.first_release_date.unwrap_or_default()),
                    dur_ms: self.length.unwrap_or(0),
                    art: if album_id.is_empty() {
                        String::new()
                    } else {
                        format!("caa:rg:{album_id}")
                    },
                    album_id,
                    version,
                    note: self.disambiguation.unwrap_or_default(),
                    isrc: self.isrcs.into_iter().next().unwrap_or_default(),
                    genre: genre(tags.iter().map(String::as_str)),
                    ..Song::default()
                },
                lead,
                kind,
                tags,
                ..Row::default()
            }
            .ready(),
        )
    }
}

/// Las canciones que se llaman así, sin saber aún cuáles se oyen más.
pub fn songs(net: &Net, wait: &Wait, text: &str, filters: &Filters) -> Result<Vec<Row>> {
    let query = question(text, filters);
    let plain = if query == text { "&dismax=true" } else { "" };
    found(
        net,
        wait,
        &format!("query={}{plain}", encode(&query, false)),
    )
}

fn found(net: &Net, wait: &Wait, query: &str) -> Result<Vec<Row>> {
    #[derive(Deserialize)]
    struct Found {
        #[serde(default)]
        recordings: Vec<Recording>,
    }
    let url = format!("{API}/recording?{query}&limit=100&fmt=json");
    let found: Found = net.ask(wait, &url, None, MAX)?;
    let rows = found.recordings.into_iter();
    Ok(rows.filter_map(Recording::row).collect())
}

/// Las de un artista, sin directos ni discos piratas.
pub fn songs_of(net: &Net, wait: &Wait, artist: &str) -> Result<Vec<Row>> {
    found(
        net,
        wait,
        &format!(
            "query={}",
            encode(
                &format!("arid:{artist} AND status:official AND NOT secondarytype:live"),
                false
            )
        ),
    )
}

/// Con filtros, la pregunta lleva los que MusicBrainz entiende. `text` ya
/// viene sin signos: no puede colar nada en ella.
fn question(text: &str, f: &Filters) -> String {
    let mut query = text.to_owned();
    if f.year_from > 0 || f.year_to > 0 {
        let to = if f.year_to > 0 {
            f.year_to.to_string()
        } else {
            "*".into()
        };
        query = format!("({query}) AND firstreleasedate:[{} TO {to}]", f.year_from);
    }
    let genre = fold(&f.genre);
    if !genre.is_empty() {
        query = format!("({query}) AND tag:\"{genre}\"");
    }
    query
}

/// Los artistas que se llaman así.
pub fn artists(net: &Net, wait: &Wait, text: &str) -> Result<Vec<ArtistCard>> {
    #[derive(Deserialize)]
    struct Found {
        #[serde(default)]
        artists: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        id: String,
        name: String,
        country: Option<String>,
        disambiguation: Option<String>,
    }
    let url = format!(
        "{API}/artist?query={}&dismax=true&limit=50&fmt=json",
        encode(text, false)
    );
    let found: Found = net.ask(wait, &url, None, MAX)?;
    let list = found.artists.into_iter().filter(|a| valid_mbid(&a.id));
    Ok(list
        .map(|a| ArtistCard {
            id: a.id,
            name: a.name,
            note: a.disambiguation.unwrap_or_default(),
            country: a.country.unwrap_or_default(),
            art: String::new(),
        })
        .collect())
}

fn groups(net: &Net, wait: &Wait, path: &str) -> Result<Vec<AlbumCard>> {
    #[derive(Deserialize)]
    struct Found {
        #[serde(default, rename = "release-groups")]
        groups: Vec<Group>,
    }
    let url = format!("{API}/release-group?{path}&limit=100&fmt=json");
    let found: Found = net.ask(wait, &url, None, MAX)?;
    Ok(found.groups.into_iter().filter_map(Group::card).collect())
}

/// Los álbumes que se llaman así, o de quien se llama así.
pub fn albums(net: &Net, wait: &Wait, text: &str) -> Result<Vec<AlbumCard>> {
    groups(
        net,
        wait,
        &format!("query={}&dismax=true", encode(text, false)),
    )
}

/// El álbum con ese título y ese artista.
pub fn album_named(net: &Net, wait: &Wait, title: &str, artist: &str) -> Result<AlbumCard> {
    let (want, by) = (text::title(title), text::artist(artist));
    let query = format!("releasegroup:({want}) AND artist:({by})");
    let list = groups(net, wait, &format!("query={}", encode(&query, false)))?;
    let same = |c: &AlbumCard| text::title(&c.title) == want && text::artist(&c.artist) == by;
    list.into_iter()
        .filter(same)
        // Entre el álbum y el sencillo que se llama igual, el álbum.
        .min_by_key(|c| c.kind != AlbumKind::Album)
        .ok_or_else(|| Fault::new(Code::NotFound, "No se encontró ese álbum."))
}

/// Quiénes son unos álbumes de los que solo se sabe el nombre, y su carátula:
/// todos en una pregunta.
pub fn identify(net: &Net, wait: &Wait, cards: &mut [AlbumCard]) -> Result<()> {
    let names = |c: &AlbumCard| (text::title(&c.title), text::artist(&c.artist));
    let asked: Vec<String> = cards
        .iter()
        .take(16)
        .map(names)
        .filter(|(title, by)| !title.is_empty() && !by.is_empty())
        .map(|(title, by)| format!("(releasegroup:\"{title}\" AND artistname:\"{by}\")"))
        .collect();
    if asked.is_empty() {
        return Ok(());
    }
    let query = encode(&asked.join(" OR "), false);
    let list = groups(net, wait, &format!("query={query}"))?;
    for card in cards {
        let same = list.iter().filter(|c| names(c) == names(card));
        if let Some(found) = same.min_by_key(|c| c.kind != card.kind) {
            card.id.clone_from(&found.id);
            card.artist_id.clone_from(&found.artist_id);
            card.art.clone_from(&found.art);
        }
    }
    Ok(())
}

/// Todo lo que ha sacado un artista, sin lo que otros sacaron con lo suyo.
pub fn discography(net: &Net, wait: &Wait, artist: &str) -> Result<Vec<AlbumCard>> {
    let path = format!("artist={artist}&release-group-status=website-default");
    let mut list = groups(net, wait, &path)?;
    // Van de cien en cien, y alguno ha sacado más.
    if list.len() >= 90 {
        let more = groups(net, wait, &format!("{path}&offset=100"));
        list.extend(more.unwrap_or_default());
    }
    list.sort_by(|a, b| b.date.cmp(&a.date));
    Ok(list)
}

/// Lo que sacaron unos artistas entre dos fechas.
pub fn news(
    net: &Net,
    wait: &Wait,
    artists: &[String],
    from: &str,
    to: &str,
) -> Result<Vec<AlbumCard>> {
    let names: Vec<String> = artists
        .iter()
        .map(|a| text::artist(a))
        .filter(|a| !a.is_empty())
        .map(|a| format!("artistname:\"{a}\""))
        .collect();
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let query = format!(
        "({}) AND firstreleasedate:[{from} TO {to}]",
        names.join(" OR ")
    );
    let list = groups(net, wait, &format!("query={}", encode(&query, false)))?;
    Ok(listen::of_artists(&list, artists))
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Relation {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    ended: bool,
    url: Option<Url>,
    artist: Option<Named>,
    work: Option<Work>,
    recording: Option<Named>,
    release: Option<Named>,
}

#[derive(Deserialize)]
struct Url {
    resource: String,
}

#[derive(Deserialize)]
struct Work {
    #[serde(default, deserialize_with = "some")]
    relations: Vec<Relation>,
}

/// Los enlaces que siguen abiertos.
fn sites(relations: &[Relation]) -> Vec<Site> {
    let mut list = Vec::new();
    let open = relations.iter().filter(|r| !r.ended);
    for url in open.filter_map(|r| r.url.as_ref()) {
        if let Some(site) = links::site(&url.resource) {
            links::add(&mut list, site);
        }
    }
    list
}

/// Lo que se sabe de un artista, y su país.
pub fn artist(net: &Net, wait: &Wait, id: &str) -> Result<(listen::About, String)> {
    #[derive(Deserialize)]
    struct Item {
        name: String,
        country: Option<String>,
        #[serde(default, deserialize_with = "some")]
        genres: Vec<Tag>,
        #[serde(default, deserialize_with = "some")]
        relations: Vec<Relation>,
    }
    let url = format!("{API}/artist/{id}?inc=url-rels+genres&fmt=json");
    let item: Item = net.ask(wait, &url, None, MAX)?;
    let wiki = item.relations.iter().find(|r| r.kind == "wikidata");
    let about = listen::About {
        name: item.name,
        genres: tags(item.genres),
        sites: sites(&item.relations),
        wikidata: wiki
            .and_then(|r| r.url.as_ref())
            .map(|u| listen::wikidata(&u.resource))
            .unwrap_or_default(),
    };
    Ok((about, item.country.unwrap_or_default()))
}

/// Dónde está una canción: sus enlaces en cada servicio.
pub fn links_of(net: &Net, wait: &Wait, id: &str) -> Result<Vec<Site>> {
    #[derive(Deserialize)]
    struct Item {
        #[serde(default, deserialize_with = "some")]
        relations: Vec<Relation>,
    }
    let url = format!("{API}/recording/{id}?inc=url-rels&fmt=json");
    let item: Item = net.ask(wait, &url, None, MAX)?;
    Ok(sites(&item.relations))
}

/// Qué hay en un enlace de otro servicio: el identificador de su canción, su
/// artista o su edición.
pub fn at_link(net: &Net, wait: &Wait, what: Kind, urls: &[String]) -> Result<String> {
    #[derive(Deserialize)]
    struct Item {
        #[serde(default, deserialize_with = "some")]
        relations: Vec<Relation>,
    }
    let rels = match what {
        Kind::Song => "recording-rels",
        Kind::Artist => "artist-rels",
        _ => "release-rels",
    };
    let gone = || Fault::new(Code::NotFound, "Ese enlace no está en el catálogo.");
    for url in urls {
        let url = encode(url, false);
        let found = net.ask::<Item>(
            wait,
            &format!("{API}/url?resource={url}&inc={rels}&fmt=json"),
            None,
            MAX,
        );
        let item = match found {
            Err(fault) if fault.code == Code::NotFound => continue,
            found => found?,
        };
        let there = item.relations.into_iter().find_map(|r| match what {
            Kind::Song => r.recording,
            Kind::Artist => r.artist,
            _ => r.release,
        });
        if let Some(id) = there.map(|n| n.id).filter(|id| valid_mbid(id)) {
            return Ok(id);
        }
    }
    Err(gone())
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Release {
    id: String,
    title: String,
    date: Option<String>,
    release_group: Option<Group>,
    #[serde(default, deserialize_with = "some")]
    artist_credit: Vec<Who>,
    #[serde(default, deserialize_with = "some")]
    label_info: Vec<LabelInfo>,
    #[serde(default, deserialize_with = "some")]
    media: Vec<Medium>,
    #[serde(default, deserialize_with = "some")]
    relations: Vec<Relation>,
}

#[derive(Deserialize)]
struct LabelInfo {
    label: Option<Named>,
}

#[derive(Deserialize)]
struct Medium {
    #[serde(default, deserialize_with = "some")]
    tracks: Vec<Line>,
}

#[derive(Deserialize)]
struct Line {
    length: Option<u64>,
    recording: Recording,
}

/// Una edición entera: sus canciones, en orden, y quién la hizo.
pub fn release(net: &Net, wait: &Wait, id: &str) -> Result<(Album, Vec<Row>)> {
    let url = format!(
        "{API}/release/{id}?inc=recordings+artist-credits+isrcs+recording-level-rels+work-rels\
         +work-level-rels+artist-rels+url-rels+release-groups+genres+labels&fmt=json"
    );
    Ok(read(net.ask(wait, &url, None, MAX)?))
}

/// Alguna edición de un álbum, si no se sabe cuál.
pub fn release_of(net: &Net, wait: &Wait, album: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct Found {
        #[serde(default)]
        releases: Vec<Named>,
    }
    let url = format!("{API}/release?release-group={album}&status=official&limit=1&fmt=json");
    let found: Found = net.ask(wait, &url, None, MAX)?;
    let mut list = found.releases.into_iter().map(|r| r.id);
    list.find(|id| valid_mbid(id))
        .ok_or_else(|| Fault::new(Code::NotFound, "Ese álbum aún no tiene canciones."))
}

fn read(release: Release) -> (Album, Vec<Row>) {
    let (artist, lead, artist_id) = credit(release.artist_credit);
    let group = release.release_group.unwrap_or_default();
    let kind = group.kind();
    let date = group
        .first_release_date
        .or(release.date)
        .unwrap_or_default();
    let mut people = People::default();
    people.add(&release.relations);
    let genres = tags(group.genres);
    let art = format!("caa:r:{}", release.id);
    let mut rows = Vec::new();
    for line in release.media.into_iter().flat_map(|m| m.tracks) {
        people.add(&line.recording.relations);
        let sites = sites(&line.recording.relations);
        let Some(mut row) = line.recording.row() else {
            continue;
        };
        let song = &mut row.song;
        if song.artist.is_empty() {
            (song.artist, song.artist_id) = (artist.clone(), artist_id.clone());
            row.lead.clone_from(&lead);
        }
        (song.album, song.album_id) = (group.title.clone(), group.id.clone());
        song.art.clone_from(&art);
        if song.dur_ms == 0 {
            song.dur_ms = line.length.unwrap_or(0);
        }
        if song.year == 0 {
            song.year = year(&date);
        }
        song.sites = sites;
        row.kind = kind;
        rows.push(row.ready());
    }
    let label = release.label_info.into_iter().find_map(|l| l.label);
    let album = Album {
        card: AlbumCard {
            title: if group.title.is_empty() {
                release.title
            } else {
                group.title
            },
            id: group.id,
            artist,
            artist_id,
            kind,
            date,
            art,
            sites: sites(&release.relations),
        },
        label: label.map(|l| l.name).unwrap_or_default(),
        genres,
        credits: people.list(),
        ..Album::default()
    };
    (album, rows)
}

/// Quién hizo qué, y en cuántas canciones.
#[derive(Default)]
struct People(HashMap<(Role, String), (usize, usize)>);

impl People {
    fn add(&mut self, relations: &[Relation]) {
        for relation in relations {
            if let Some(work) = &relation.work {
                self.add(&work.relations);
            }
            let (Some(role), Some(artist)) = (role(&relation.kind), &relation.artist) else {
                continue;
            };
            let place = self.0.len();
            let key = (role, artist.name.clone());
            self.0.entry(key).or_insert((0, place)).0 += 1;
        }
    }

    fn list(self) -> Vec<Credit> {
        let mut all: Vec<_> = self.0.into_iter().collect();
        all.sort_by_key(|((role, _), (count, place))| (*role, usize::MAX - count, *place));
        let mut credits: Vec<Credit> = Vec::new();
        for ((role, name), _) in all {
            match credits.last_mut() {
                Some(last) if last.role == role => {
                    if last.names.len() < 12 {
                        last.names.push(name);
                    }
                }
                _ => credits.push(Credit {
                    role,
                    names: vec![name],
                }),
            }
        }
        credits
    }
}

fn role(kind: &str) -> Option<Role> {
    Some(match kind {
        "writer" | "composer" | "lyricist" | "librettist" => Role::Writer,
        "producer" => Role::Producer,
        "mix" => Role::Mix,
        "mastering" => Role::Master,
        "recording" | "engineer" | "sound" => Role::Recording,
        "arranger" | "orchestrator" | "instrument arranger" | "vocal arranger" => Role::Arranger,
        "instrument" | "vocal" | "performer" | "performing orchestra" | "conductor" => {
            Role::Performer
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3";

    fn song(releases: &str, more: &str) -> Option<Row> {
        let raw = format!(
            r#"{{"id":"{ID}","score":100,"title":"Karma Police","length":262133,{more}
                "artist-credit":[{{"name":"Radiohead","joinphrase":" feat. ","artist":{{"id":"a74b1b7f-71a5-4011-9441-d0b5e4122711","name":"Radiohead"}}}},
                                 {{"name":"Otro","artist":{{"id":"x","name":"Otro"}}}}],
                "first-release-date":"1997-05-21","isrcs":["GBAYE9701368"],
                "tags":[{{"count":1,"name":"seen live"}},{{"count":4,"name":"alternative rock"}},{{"count":0,"name":"jazz"}}],
                "releases":[{releases}]}}"#
        );
        serde_json::from_str::<Recording>(&raw).unwrap().row()
    }

    fn disc(id: u8, status: &str, date: &str, primary: &str, secondary: &str) -> String {
        format!(
            r#"{{"id":"r","title":"D{id}","status":"{status}","date":"{date}",
                "release-group":{{"id":"0000000{id}-0000-4000-8000-000000000000","title":"D{id}","primary-type":"{primary}",
                "secondary-types":[{secondary}]}}}}"#
        )
    }

    #[test]
    fn the_real_album_is_chosen_among_many() {
        let discs = [
            disc(1, "Official", "1990-01-01", "Album", "\"Compilation\""),
            disc(2, "Bootleg", "1996-01-01", "Album", ""),
            disc(3, "Official", "1997-05-21", "Album", ""),
            disc(4, "Official", "1997-08-25", "Single", ""),
            disc(5, "Official", "2001-11-12", "Album", "\"Live\""),
            r#"{"id":"r","title":"Sin grupo"}"#.into(),
        ];
        let row = song(&discs.join(","), "").unwrap();
        let s = &row.song;
        assert_eq!((s.album.as_str(), row.kind), ("D3", AlbumKind::Album));
        assert_eq!(s.art, "caa:rg:00000003-0000-4000-8000-000000000000");
        assert_eq!(
            (s.artist.as_str(), row.lead.as_str()),
            ("Radiohead feat. Otro", "Radiohead")
        );
        assert_eq!((s.year, s.version), (1997, Version::Original));
        assert_eq!((s.genre.as_str(), row.tags.len()), ("alternative rock", 2));
        // Un vídeo no es una canción.
        assert!(song("", r#""video":true,"#).is_none());
        assert_eq!(song("", "").unwrap().song.art, "");
    }

    #[test]
    fn live_only_if_every_disc_is() {
        let live = disc(5, "Official", "2001-11-12", "Album", "\"Live\"");
        assert_eq!(song(&live, "").unwrap().song.version, Version::Live);
        let both = [live, disc(3, "Official", "1997-05-21", "Album", "")].join(",");
        assert_eq!(song(&both, "").unwrap().song.version, Version::Original);
        let note = r#""disambiguation":"live, 2001-06-04: Pinkpop","#;
        assert_eq!(song(&both, note).unwrap().song.version, Version::Live);
    }

    #[test]
    fn filters_go_in_the_question() {
        let mut f = Filters::default();
        assert_eq!(question("karma police", &f), "karma police");
        (f.year_from, f.genre) = (1990, "Trip-Hop\" OR x".into());
        assert_eq!(
            question("karma police", &f),
            "((karma police) AND firstreleasedate:[1990 TO *]) AND tag:\"trip hop or x\""
        );
    }

    #[test]
    fn an_album_says_who_made_it() {
        let raw = r#"{"id":"0fd7b9f9-5921-42c1-bb90-1a3f76b7b628","title":"Disco (Deluxe)","date":"1998",
            "artist-credit":[{"name":"Ana","joinphrase":"","artist":{"id":"cc2c9c3c-b7bc-4b8b-84d8-4fbd8779e493","name":"Ana"}}],
            "release-group":{"id":"5537624c-3d2f-4f5c-8099-df916082c85c","title":"Disco","primary-type":"Album","secondary-types":[],
              "first-release-date":"1997-05-21","genres":[{"name":"rock","count":3}]},
            "label-info":[{"label":null},{"label":{"id":"x","name":"Un Sello"}}],
            "relations":[{"type":"mastering","target-type":"artist","artist":{"id":"m","name":"Marta"}},
                         {"type":"free streaming","ended":true,"url":{"resource":"https://open.spotify.com/album/1"}},
                         {"type":"free streaming","ended":false,"url":{"resource":"https://www.deezer.com/album/6"}}],
            "media":[{"tracks":[
              {"position":1,"title":"Uno","length":1000,"recording":{"id":"9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3","title":"Uno","length":null,
                "isrcs":[],"genres":[],"relations":[
                  {"type":"producer","target-type":"artist","artist":{"id":"n","name":"Nigel"}},
                  {"type":"photography","target-type":"artist","artist":{"id":"p","name":"Nadie"}},
                  {"type":"performance","target-type":"work","work":{"id":"w","relations":[
                     {"type":"composer","artist":{"id":"t","name":"Tomás"}},{"type":"lyricist","artist":{"id":"e","name":"Eva"}}]}}]}},
              {"position":2,"title":"Dos","recording":{"id":"9f9cf187-d6f9-437f-9d98-d59cdbd52757","title":"Dos","relations":[
                  {"type":"performance","target-type":"work","work":{"relations":[{"type":"writer","artist":{"id":"e","name":"Eva"}}]}}]}}]}]}"#;
        let (album, rows) = read(serde_json::from_str(raw).unwrap());
        assert_eq!(
            (album.card.title.as_str(), album.label.as_str()),
            ("Disco", "Un Sello")
        );
        assert_eq!(
            (album.card.date.as_str(), album.genres.len()),
            ("1997-05-21", 1)
        );
        assert_eq!(album.card.sites.len(), 1);
        let credits: Vec<_> = album
            .credits
            .iter()
            .map(|c| (c.role, c.names.join(",")))
            .collect();
        assert_eq!(
            credits,
            [
                (Role::Writer, "Eva,Tomás".into()),
                (Role::Producer, "Nigel".into()),
                (Role::Master, "Marta".into())
            ]
        );
        assert_eq!(rows.len(), 2);
        let one = &rows[0].song;
        assert_eq!(
            (one.dur_ms, one.year, one.artist.as_str()),
            (1000, 1997, "Ana")
        );
        assert_eq!(one.album_id, "5537624c-3d2f-4f5c-8099-df916082c85c");
    }
}
