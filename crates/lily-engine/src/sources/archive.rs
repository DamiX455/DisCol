//! Internet Archive: música con licencia Creative Commons o de dominio
//! público. Un «elemento» es un disco o un concierto con varios archivos.

use lily_proto::{Code, Fault, Source, Track};
use serde::Deserialize;

use crate::deck::Input;
use crate::net::{Kind, Net, Result, encode};
use crate::stream::Remote;
use crate::text;

const HOME: &str = "https://archive.org";
/// Discos que se abren en cada búsqueda.
const OPEN: usize = 4;
/// Colecciones con dueño: sellos en línea, Jamendo, Free Music Archive y
/// Musopen. En las subidas de cualquiera (`opensource_audio`) hay discos
/// comerciales marcados como libres sin serlo, así que no se buscan.
const CURATED: &str = "netlabels OR jamendo-albums OR freemusicarchive OR musopen";

#[derive(Deserialize)]
struct Found {
    response: Docs,
}

#[derive(Deserialize)]
struct Docs {
    docs: Vec<Item>,
}

/// Internet Archive da a veces un texto y a veces una lista.
#[derive(Deserialize, Clone, Default)]
#[serde(untagged)]
enum Loose {
    One(String),
    Many(Vec<String>),
    Other(serde::de::IgnoredAny),
    #[default]
    None,
}

impl Loose {
    fn first(self) -> String {
        match self {
            Self::One(s) => s,
            Self::Many(list) => list.into_iter().next().unwrap_or_default(),
            _ => String::new(),
        }
    }
}

#[derive(Deserialize)]
struct Item {
    identifier: String,
    #[serde(default)]
    title: Loose,
    #[serde(default)]
    creator: Loose,
}

#[derive(Deserialize)]
struct Files {
    result: Option<Vec<File>>,
}

#[derive(Deserialize)]
struct File {
    name: String,
    #[serde(default)]
    format: Loose,
    #[serde(default)]
    original: Loose,
    #[serde(default)]
    length: Loose,
    #[serde(default)]
    title: Loose,
    #[serde(default)]
    creator: Loose,
    #[serde(default)]
    artist: Loose,
    #[serde(default)]
    album: Loose,
    #[serde(default)]
    track: Loose,
    #[serde(default)]
    genre: Loose,
    #[serde(default)]
    private: Loose,
}

/// Cuanto más alto, mejor para oír por la red: pesa poco y suena bien.
fn rank(file: &File) -> u32 {
    if !matches!(&file.private, Loose::None) {
        return 0;
    }
    let name = file.name.to_ascii_lowercase();
    let format = file.format.clone().first().to_ascii_lowercase();
    if name.contains("_64kb") || format.starts_with("64kbps") {
        return 1;
    }
    match name.rsplit('.').next() {
        Some("mp3") => 6,
        Some("ogg" | "oga") => 5,
        Some("opus") => 4,
        Some("m4a") => 3,
        Some("flac") if !format.contains("24bit") => 2,
        _ => 0,
    }
}

fn seconds(text: &str) -> f64 {
    // «240.9» o «4:00».
    text.split(':')
        .try_fold(0., |sum, part| {
            Some(sum * 60. + part.trim().parse::<f64>().ok()?)
        })
        .unwrap_or(0.)
}

/// Una canción por original, con su mejor versión, en el orden del disco.
fn pick(item: &str, title: &str, creator: &str, files: Vec<File>) -> Vec<Track> {
    let mut best: Vec<(String, u32, File)> = Vec::new();
    for file in files {
        let score = rank(&file);
        if score == 0 {
            continue;
        }
        let original = match file.original.clone().first() {
            o if o.is_empty() => file.name.clone(),
            o => o,
        };
        let stem = original
            .rsplit_once('.')
            .map_or(original.as_str(), |(s, _)| s)
            .to_owned();
        match best.iter_mut().find(|(s, ..)| *s == stem) {
            Some(entry) if entry.1 < score => {
                // La versión ligera a veces viene sin etiquetas: se heredan.
                let old = std::mem::replace(entry, (stem, score, file)).2;
                let new = &mut entry.2;
                for (a, b) in [
                    (&mut new.title, old.title),
                    (&mut new.length, old.length),
                    (&mut new.track, old.track),
                ] {
                    if matches!(a, Loose::None) {
                        *a = b;
                    }
                }
            }
            Some(_) => {}
            None => best.push((stem, score, file)),
        }
        // Elementos enormes: con esto sobra.
        if best.len() >= 400 {
            break;
        }
    }
    let number = |f: &File| {
        let text = f.track.clone().first();
        text.split('/')
            .next()
            .and_then(|n| n.trim().parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    };
    best.sort_by(|a, b| (number(&a.2), &a.0).cmp(&(number(&b.2), &b.0)));
    best.into_iter()
        .map(|(stem, _, file)| {
            let or = |a: String, b: &str| if a.trim().is_empty() { b.to_owned() } else { a };
            let name = stem.rsplit('/').next().unwrap_or(&stem).replace('_', " ");
            Track {
                source: Source::Archive,
                id: format!("{item}/{}", file.name),
                title: or(file.title.first(), &name),
                artist: or(or(file.artist.first(), &file.creator.first()), creator),
                album: or(file.album.first(), title),
                dur_ms: (seconds(&file.length.first()).clamp(0., 864_000.) * 1000.) as u64,
                art: art(item),
                genre: file.genre.first(),
                link: format!("{HOME}/details/{item}"),
            }
        })
        .collect()
}

pub fn art(id: &str) -> String {
    format!("{HOME}/services/img/{}", id.split('/').next().unwrap_or(id))
}

/// La búsqueda: solo palabras, sin los símbolos del buscador.
fn question(query: &str) -> String {
    let words = text::fold(query);
    let words = words
        .split_whitespace()
        .take(8)
        .collect::<Vec<_>>()
        .join(" AND ");
    format!(
        "(title:({words}) OR creator:({words}) OR subject:({words})) AND mediatype:audio \
         AND licenseurl:(*creativecommons* OR *publicdomain*) AND collection:({CURATED})"
    )
}

pub fn search(net: &Net, query: &str, limit: u32, page: u32) -> Result<Vec<Track>> {
    if text::fold(query).is_empty() {
        return Ok(Vec::new());
    }
    let url = format!(
        "{HOME}/advancedsearch.php?q={}&fl%5B%5D=identifier&fl%5B%5D=title&fl%5B%5D=creator\
         &sort%5B%5D=downloads+desc&rows={OPEN}&page={}&output=json",
        encode(&question(query), false),
        page + 1,
    );
    let found: Found = net.json(&url, 512 << 10)?;
    let items = found.response.docs;
    let each = (limit as usize).div_ceil(items.len().max(1)).max(3);
    let wanted = text::fold(query);
    let mut tracks = Vec::new();
    // De una en una: es un servicio gratuito y sin prisas.
    for item in items {
        let (title, creator) = (item.title.first(), item.creator.first());
        let Ok(mut list) = open(net, &item.identifier, &title, &creator) else {
            continue;
        };
        // Primero las canciones que llevan lo buscado en el título.
        list.sort_by_key(|t| !wanted.split(' ').all(|w| text::fold(&t.title).contains(w)));
        tracks.extend(list.into_iter().take(each));
    }
    tracks.truncate(limit as usize);
    Ok(tracks)
}

fn open(net: &Net, item: &str, title: &str, creator: &str) -> Result<Vec<Track>> {
    let files: Files = net.json(
        &format!("{HOME}/metadata/{}/files", encode(item, false)),
        4 << 20,
    )?;
    Ok(pick(item, title, creator, files.result.unwrap_or_default()))
}

pub fn tracks(net: &Net, id: &str) -> Result<Vec<Track>> {
    #[derive(Deserialize)]
    struct Meta {
        result: Option<Item2>,
    }
    #[derive(Deserialize)]
    struct Item2 {
        #[serde(default)]
        title: Loose,
        #[serde(default)]
        creator: Loose,
    }
    let item = id.split('/').next().unwrap_or(id);
    let meta: Meta = net.json(
        &format!("{HOME}/metadata/{}/metadata", encode(item, false)),
        512 << 10,
    )?;
    let (title, creator) = meta
        .result
        .map_or_else(Default::default, |m| (m.title.first(), m.creator.first()));
    let mut list = open(net, item, &title, &creator)?;
    if id.contains('/') {
        list.retain(|t| t.id == id);
    }
    if list.is_empty() {
        return Err(Fault::new(
            Code::NotFound,
            "Ya no está en Internet Archive.",
        ));
    }
    Ok(list)
}

pub fn input(net: &Net, id: &str) -> Result<Input> {
    // Un disco entero: suena su primera canción.
    let id = match id.contains('/') {
        true => id.to_owned(),
        false => tracks(net, id)?.swap_remove(0).id,
    };
    Ok(Input::Remote(Remote {
        kind: Kind::Secure,
        url: format!("{HOME}/download/{}", encode(&id, true)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_song_per_original_in_album_order() {
        let raw = r#"{"result":[
            {"name":"02-b.flac","source":"original","format":"Flac","title":"Dos","track":"2/3","length":"100.5","creator":["Eva","Leo"]},
            {"name":"02-b.mp3","source":"derivative","format":"VBR MP3","original":"02-b.flac"},
            {"name":"02-b_64kb.mp3","format":"64Kbps MP3","original":"02-b.flac"},
            {"name":"02-b.png","format":"PNG","original":"02-b.flac"},
            {"name":"01-a.mp3","format":"VBR MP3","title":"Uno","track":"1","length":"4:00","size":12},
            {"name":"03-c.mp3","format":"VBR MP3","private":"true"},
            {"name":"04_sin_datos.ogg","format":"Ogg Vorbis"},
            {"name":"disco.torrent","format":"Archive BitTorrent"}
        ]}"#;
        let files: Files = serde_json::from_str(raw).unwrap();
        let tracks = pick("Disco1", "Mi disco", "Ana", files.result.unwrap());
        let short: Vec<_> = tracks
            .iter()
            .map(|t| (t.id.as_str(), t.title.as_str(), t.artist.as_str(), t.dur_ms))
            .collect();
        assert_eq!(
            short,
            [
                ("Disco1/01-a.mp3", "Uno", "Ana", 240_000),
                ("Disco1/02-b.mp3", "Dos", "Ana", 100_500),
                ("Disco1/04_sin_datos.ogg", "04 sin datos", "Ana", 0),
            ]
        );
        assert!(
            tracks
                .iter()
                .all(|t| t.album == "Mi disco" && t.clone().clean().is_some())
        );
    }

    #[test]
    fn search_cannot_be_rewritten() {
        let q = question("piano) OR mediatype:movies AND (x");
        assert!(
            q.starts_with("(title:(piano AND or AND mediatype AND movies AND and AND x) OR"),
            "{q}"
        );
        let item: Item =
            serde_json::from_str(r#"{"identifier":"x","title":["A","B"],"creator":7}"#).unwrap();
        assert_eq!(
            (item.title.first(), item.creator.first()),
            ("A".into(), String::new())
        );
    }
}
