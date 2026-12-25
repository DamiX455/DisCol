//! Internet Archive: música con licencia Creative Commons o de dominio
//! público, y los conciertos que sus grupos dejan compartir. Un «elemento» es
//! un disco o un concierto con varios archivos.

use lily_proto::{Code, Fault, Rights, Source, Track, Version};
use serde::Deserialize;

use super::{Hit, rights, seconds};
use crate::deck::Input;
use crate::net::{Kind, Net, Result, encode};
use crate::stream::Remote;
use crate::text;

const HOME: &str = "https://archive.org";
/// Discos y conciertos que se abren en cada búsqueda.
const OPEN: usize = 3;
const OPEN_LIVE: usize = 2;
/// Colecciones con dueño: sellos en línea, Jamendo, Free Music Archive y
/// Musopen. En las subidas de cualquiera (`opensource_audio`) hay discos
/// comerciales marcados como libres sin serlo, así que no se buscan.
const CURATED: &str = "netlabels OR jamendo-albums OR freemusicarchive OR musopen";
/// Discos de pizarra. En Estados Unidos, lo grabado hasta 1925 es de dominio
/// público desde el 1 de enero de 2026: lo posterior no se busca.
const OLD: &str = "78rpm OR georgeblood";
const OLD_UNTIL: u16 = 1925;
/// Live Music Archive: conciertos de grupos que dieron permiso por escrito
/// para compartirlos sin ánimo de lucro.
const LIVE: &str = "etree";
/// Los que solo se oyen en su página: aquí no suenan.
const THERE: &str = "stream_only";
const LIVE_LICENSE: (&str, &str) = (
    "Live Music Archive, non-commercial",
    "https://help.archive.org/help/live-music-archive-etree-org/",
);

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
    Number(u32),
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

    fn year(&self) -> u16 {
        match self {
            Self::Number(n) => super::year(&n.to_string()),
            Self::One(s) => super::year(s),
            Self::Many(list) => list.first().map_or(0, |s| super::year(s)),
            _ => 0,
        }
    }

    fn has(&self, word: &str) -> bool {
        match self {
            Self::One(s) => s == word,
            Self::Many(list) => list.iter().any(|s| s == word),
            _ => false,
        }
    }
}

/// Un elemento, como sale en la búsqueda y en su ficha.
#[derive(Deserialize, Default)]
struct Item {
    #[serde(default)]
    identifier: String,
    #[serde(default)]
    title: Loose,
    #[serde(default)]
    creator: Loose,
    #[serde(default)]
    collection: Loose,
    #[serde(default)]
    licenseurl: Loose,
    #[serde(default)]
    year: Loose,
    #[serde(default)]
    date: Loose,
}

impl Item {
    fn live(&self) -> bool {
        self.collection.has(LIVE)
    }

    fn year(&self) -> u16 {
        match self.year.year() {
            0 => self.date.year(),
            year => year,
        }
    }

    fn rights(&self) -> Rights {
        let by = self.creator.clone().first();
        let license = rights::license(&self.licenseurl.clone().first());
        let old = OLD.split(" OR ").any(|c| self.collection.has(c));
        let (license, url) = match license {
            Some(license) => license,
            None if self.live() => (LIVE_LICENSE.0.into(), LIVE_LICENSE.1.into()),
            None if old && (1..=OLD_UNTIL).contains(&self.year()) => {
                ("Public domain (US)".into(), String::new())
            }
            None => return Rights::default(),
        };
        Rights { license, url, by }
    }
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
                title: tidy(or(file.title.first(), &name)),
                artist: tidy(or(or(file.artist.first(), &file.creator.first()), creator)),
                album: or(file.album.first(), title),
                dur_ms: (seconds(&file.length.first()).clamp(0., 864_000.) * 1000.) as u64,
                art: art(item),
                genre: file.genre.first(),
                link: format!("{HOME}/details/{item}"),
            }
        })
        .collect()
}

/// Sin las marcas de quien grabó: «Scarlet Begonias ->» se junta con la
/// siguiente, y «The Band\» tiene un despiste.
fn tidy(text: String) -> String {
    let short = text.trim_end_matches([' ', '-', '>', '*', '\\']);
    if short.is_empty() {
        text
    } else {
        short.to_owned()
    }
}

pub fn art(id: &str) -> String {
    format!("{HOME}/services/img/{}", id.split('/').next().unwrap_or(id))
}

/// La búsqueda: solo palabras, sin los símbolos del buscador.
fn words(query: &str) -> String {
    let words = text::fold(query);
    let words: Vec<&str> = words.split_whitespace().take(8).collect();
    words.join(" AND ")
}

fn question(query: &str) -> String {
    let words = words(query);
    format!(
        "((title:({words}) OR creator:({words}) OR subject:({words})) AND mediatype:audio \
         AND licenseurl:(*creativecommons* OR *publicdomain*) AND collection:({CURATED})) \
         OR ((title:({words}) OR creator:({words})) AND mediatype:audio \
         AND collection:({OLD}) AND year:[1890 TO {OLD_UNTIL}])"
    )
}

fn items(net: &Net, question: &str, rows: usize, page: u32) -> Result<Vec<Item>> {
    let fields = [
        "identifier",
        "title",
        "creator",
        "collection",
        "licenseurl",
        "year",
        "date",
    ];
    let fields: String = fields.iter().map(|f| format!("&fl%5B%5D={f}")).collect();
    let url = format!(
        "{HOME}/advancedsearch.php?q={}{fields}&sort%5B%5D=downloads+desc&rows={rows}\
         &page={}&output=json",
        encode(question, false),
        page + 1,
    );
    let found: Found = net.json(&url, 512 << 10)?;
    Ok(found.response.docs)
}

/// De un concierto, las canciones que se buscan. El título del concierto solo
/// dice el grupo y el sitio: sus canciones están en la descripción.
fn asked(wanted: &str, creator: &str, list: &mut Vec<Hit>) {
    let creator = text::fold(creator);
    let left: Vec<&str> = wanted
        .split(' ')
        .filter(|w| !text::contains(&creator, w))
        .collect();
    if !left.is_empty() {
        list.retain(|h| {
            let title = text::fold(&h.track.title);
            left.iter().all(|w| title.contains(w))
        });
    }
}

pub fn search(net: &Net, query: &str, limit: u32, page: u32) -> Result<Vec<Hit>> {
    let wanted = text::fold(query);
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let mut found = items(net, &question(query), OPEN, page)?;
    let live = format!(
        "({}) AND mediatype:{LIVE} AND NOT collection:{THERE}",
        words(query)
    );
    // Los conciertos son un extra: sin ellos vale lo demás.
    found.extend(items(net, &live, OPEN_LIVE, page).unwrap_or_default());
    let each = (limit as usize).div_ceil(found.len().max(1)).max(3);
    let mut hits = Vec::new();
    // De una en una: es un servicio gratuito y sin prisas.
    for item in found {
        let Ok(mut list) = open(net, &item) else {
            continue;
        };
        if item.live() {
            asked(&wanted, &item.creator.clone().first(), &mut list);
        }
        // Primero las canciones que llevan lo buscado en el título.
        list.sort_by_key(|h| {
            let title = text::fold(&h.track.title);
            !wanted.split(' ').all(|w| title.contains(w))
        });
        hits.extend(list.into_iter().take(each));
    }
    hits.truncate(limit as usize);
    Ok(hits)
}

fn open(net: &Net, item: &Item) -> Result<Vec<Hit>> {
    let id = &item.identifier;
    let files: Files = net.json(
        &format!("{HOME}/metadata/{}/files", encode(id, false)),
        4 << 20,
    )?;
    let (title, creator) = (item.title.clone().first(), item.creator.clone().first());
    let mut tracks = pick(id, &title, &creator, files.result.unwrap_or_default());
    let mut names = std::collections::HashSet::new();
    // Una pizarra está grabada con varias agujas: la misma cara, varias veces.
    if OLD.split(" OR ").any(|c| item.collection.has(c)) {
        tracks.retain(|t| names.insert(text::fold(&t.title)));
    }
    let (rights, year) = (item.rights(), item.year());
    let version = item.live().then_some(Version::Live);
    let hits = tracks.into_iter().map(|track| Hit {
        rights: rights.clone(),
        version,
        year,
        ..Hit::from(track)
    });
    Ok(hits.collect())
}

pub fn tracks(net: &Net, id: &str) -> Result<Vec<Hit>> {
    #[derive(Deserialize)]
    struct Meta {
        result: Option<Item>,
    }
    let name = id.split('/').next().unwrap_or(id);
    let meta: Meta = net.json(
        &format!("{HOME}/metadata/{}/metadata", encode(name, false)),
        512 << 10,
    )?;
    let item = Item {
        identifier: name.into(),
        ..meta.result.unwrap_or_default()
    };
    let mut list = open(net, &item)?;
    if id.contains('/') {
        list.retain(|h| h.track.id == id);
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
        false => tracks(net, id)?.swap_remove(0).track.id,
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
            {"name":"01-a.mp3","format":"VBR MP3","title":"Uno ->","creator":"Ana\\","track":"1","length":"4:00","size":12},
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
            q.starts_with("((title:(piano AND or AND mediatype AND movies AND and AND x) OR"),
            "{q}"
        );
        // Ni un paréntesis de más.
        assert_eq!(q.matches('(').count(), q.matches(')').count());
        let item: Item =
            serde_json::from_str(r#"{"identifier":"x","title":["A","B"],"creator":7}"#).unwrap();
        assert_eq!(
            (item.title.first(), item.creator.first()),
            ("A".into(), String::new())
        );
    }

    #[test]
    fn each_shelf_has_its_own_permission() {
        let read = |raw: &str| serde_json::from_str::<Item>(raw).unwrap();
        let live = read(
            r#"{"identifier":"tsp2007-06-19","title":"The Band Live at X on 2007-06-19","creator":"The Band",
                "collection":["Band","etree"],"date":"2007-06-19T00:00:00Z"}"#,
        );
        assert!(live.live());
        assert_eq!(live.year(), 2007);
        assert_eq!(live.rights().license, "Live Music Archive, non-commercial");
        let old = |year: &str| {
            read(&format!(
                r#"{{"identifier":"78_x","title":"Over There","creator":"Enrico Caruso","collection":["georgeblood","78rpm"],"year":{year}}}"#
            ))
        };
        assert_eq!(old("1918").rights().license, "Public domain (US)");
        assert_eq!(old("\"1918\"").rights().license, "Public domain (US)");
        // Lo que aún tiene dueño no lleva permiso.
        assert!(old("1948").rights().is_empty());
        let free = read(
            r#"{"identifier":"n","creator":["Ana","Eva"],"collection":"netlabels","licenseurl":"http://creativecommons.org/licenses/by/3.0/"}"#,
        );
        assert_eq!(
            (free.rights().license.as_str(), free.rights().by.as_str()),
            ("CC BY 3.0", "Ana")
        );

        // De un concierto, solo la canción que se busca.
        let hit = |title: &str| {
            Hit::from(Track {
                title: title.into(),
                ..crate::db::tests::song("a", "", "The Band")
            })
        };
        let songs = || vec![hit("Intro"), hit("Disarm"), hit("Zero")];
        let mut list = songs();
        asked("disarm the band", "The Band", &mut list);
        assert_eq!(list.len(), 1);
        let mut list = songs();
        asked("the band", "The Band", &mut list);
        assert_eq!(list.len(), 3);
    }
}
