//! Jamendo: música Creative Commons, <https://developer.jamendo.com/v3.0>.
//! Su API exige un `client_id` propio, gratis: apagado hasta que el usuario
//! ponga el suyo. No se guarda aquí.

use lily_proto::{Code, Fault, Rights, Source, Track};
use serde::Deserialize;

use super::{Hit, rights};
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
    #[serde(default)]
    license_ccurl: Option<String>,
    #[serde(default)]
    releasedate: Option<String>,
    #[serde(default)]
    musicinfo: Option<Info>,
}

#[derive(Deserialize)]
struct Info {
    /// Dos letras; vacío si no canta nadie.
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    tags: Option<Tags>,
}

#[derive(Deserialize)]
struct Tags {
    #[serde(default)]
    genres: Vec<String>,
}

fn ask(net: &Net, key: &str, rest: &str) -> Result<Vec<Item>> {
    let page: Page = net.json(
        &format!(
            "{API}?client_id={}&format=json&audioformat=mp32&include=licenses+musicinfo&{rest}",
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

fn hit_of(item: Item) -> Hit {
    let license = item.license_ccurl.as_deref().and_then(rights::license);
    let (license, url) = license.unwrap_or_default();
    let info = item.musicinfo;
    let (lang, tags) = info.map_or((None, None), |i| (i.lang, i.tags));
    let genre = tags.and_then(|t| t.genres.into_iter().next());
    Hit {
        rights: Rights {
            license,
            url,
            by: item.artist_name.clone(),
        },
        year: super::year(item.releasedate.as_deref().unwrap_or_default()),
        language: lang.unwrap_or_default(),
        ..Hit::from(Track {
            source: Source::Jamendo,
            id: item.id,
            title: item.name,
            artist: item.artist_name,
            album: item.album_name,
            dur_ms: (item.duration.max(0.) * 1000.) as u64,
            art: item.image,
            genre: genre.unwrap_or_default(),
            link: item.shareurl,
        })
    }
}

pub fn search(net: &Net, key: &str, query: &str, limit: u32, page: u32) -> Result<Vec<Hit>> {
    let rest = format!(
        "limit={limit}&offset={}&order=relevance&search={}",
        page * limit,
        encode(query, false)
    );
    Ok(ask(net, key, &rest)?.into_iter().map(hit_of).collect())
}

fn one(net: &Net, key: &str, id: &str) -> Result<Item> {
    ask(net, key, &format!("id={}", encode(id, false)))?
        .into_iter()
        .next()
        .ok_or_else(|| Fault::new(Code::NotFound, "Ya no está en Jamendo."))
}

pub fn track(net: &Net, key: &str, id: &str) -> Result<Hit> {
    one(net, key, id).map(hit_of)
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
            "shareurl":"https://www.jamendo.com/track/1848357","releasedate":"2021-05-07",
            "license_ccurl":"http://creativecommons.org/licenses/by-nc-nd/3.0/",
            "musicinfo":{"vocalinstrumental":"vocal","lang":"es","speed":"high","tags":{"genres":["rock"],"instruments":[]}}}]}"#;
        let list = items(serde_json::from_str(raw).unwrap()).unwrap();
        let hit = hit_of(list.into_iter().next().unwrap()).clean().unwrap();
        let track = hit.track;
        assert_eq!((track.title.as_str(), track.dur_ms), ("Sol", 183_000));
        assert_eq!((track.genre.as_str(), hit.year), ("rock", 2021));
        assert_eq!(
            (hit.language.as_str(), hit.rights.license.as_str()),
            ("es", "CC BY-NC-ND 3.0")
        );
        // Sin los datos de más también vale.
        let raw = r#"{"headers":{"code":0},"results":[{"id":"1","name":"Sol"}]}"#;
        let list = items(serde_json::from_str(raw).unwrap()).unwrap();
        assert!(hit_of(list.into_iter().next().unwrap()).rights.is_empty());
        let raw = r#"{"headers":{"status":"failed","code":5,"error_message":"x"},"results":[]}"#;
        let fault = items(serde_json::from_str(raw).unwrap()).err().unwrap();
        assert_eq!(fault.code, Code::Disabled);
    }
}
