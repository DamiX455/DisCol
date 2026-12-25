//! Traer listas públicas de Deezer, Spotify y Apple Music. Solo se leen los
//! nombres de las canciones, de lo que cualquiera ve sin cuenta; el sonido
//! sale de las fuentes de Lily.
//!
//! - Deezer: su API pública.
//! - Spotify: la página normal de la lista, que solo trae las primeras 30.
//!   La página para incrustar tiene más, pero su `robots.txt` pide que los
//!   programas no la lean, así que no se toca.
//! - Apple Music: la página normal de la lista.

use lily_proto::{Code, Fault, Import, Missing, Source, Track};
use serde_json::Value;

use crate::lists::{MAX_IMPORT, Read, Wanted};
use crate::net::{Kind, Net, Result, encode};
use crate::sources::{Hit, Sources};
use crate::text;

const MAX_PAGE: u64 = 3 << 20;

#[derive(Debug, PartialEq)]
enum Link {
    Deezer(String),
    /// Enlace corto de Deezer, que lleva al de verdad.
    Short(String),
    Spotify(String),
    Apple(String),
}

/// Reconoce el enlace. La dirección que se pide se escribe aquí desde cero:
/// lo pegado solo aporta el identificador.
fn link(url: &str) -> Result<Link> {
    let bad = || {
        Fault::new(
            Code::Unsupported,
            "Pega el enlace de una lista pública de Deezer, Spotify o Apple Music.",
        )
    };
    let url = url.trim();
    let host = crate::net::host(url).ok_or_else(bad)?.to_ascii_lowercase();
    let path = url.split_once("://").map_or("", |(_, r)| r);
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let parts: Vec<&str> = path.split('/').skip(1).filter(|p| !p.is_empty()).collect();
    let after = |word: &str| {
        let i = parts.iter().position(|p| *p == word)?;
        parts.get(i + 1).copied()
    };
    let word =
        |s: &str| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric());
    match host.as_str() {
        "www.deezer.com" | "deezer.com" => after("playlist")
            .filter(|id| id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit()))
            .map(|id| Link::Deezer(id.into())),
        "link.deezer.com" => parts
            .last()
            .filter(|id| word(id))
            .map(|id| Link::Short((*id).into())),
        "open.spotify.com" => after("playlist")
            .filter(|id| word(id))
            .map(|id| Link::Spotify(id.into())),
        "music.apple.com" => {
            let (country, id) = (
                parts.first().copied().unwrap_or_default(),
                parts.last().copied().unwrap_or_default(),
            );
            let good = country.len() == 2
                && country.bytes().all(|b| b.is_ascii_lowercase())
                && parts.contains(&"playlist")
                && id.starts_with("pl.")
                && id.len() <= 80
                && id[3..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-');
            good.then(|| Link::Apple(format!("{country}/playlist/{id}")))
        }
        _ => None,
    }
    .ok_or_else(bad)
}

pub fn read_link(net: &Net, url: &str) -> Result<Read> {
    let mut read = match link(url)? {
        Link::Deezer(id) => deezer(net, &id)?,
        Link::Short(id) => {
            let response = net.open(
                Kind::Secure,
                &format!("https://link.deezer.com/s/{id}"),
                &[],
                Some(std::time::Duration::from_secs(12)),
            )?;
            let real = ureq::ResponseExt::get_uri(&response).to_string();
            drop(response);
            match link(&real)? {
                Link::Deezer(id) => deezer(net, &id)?,
                _ => return Err(private()),
            }
        }
        Link::Spotify(id) => {
            let page = net.bytes(
                Kind::Secure,
                &format!("https://open.spotify.com/playlist/{id}"),
                MAX_PAGE,
            )?;
            spotify(&String::from_utf8_lossy(&page)).ok_or_else(private)?
        }
        Link::Apple(path) => {
            let page = net.bytes(
                Kind::Secure,
                &format!("https://music.apple.com/{path}"),
                MAX_PAGE,
            )?;
            apple(&String::from_utf8_lossy(&page)).ok_or_else(private)?
        }
    };
    read.songs.retain(|s| !s.title.is_empty());
    read.songs.truncate(MAX_IMPORT);
    if read.songs.is_empty() {
        return Err(private());
    }
    read.total = read.total.max(read.songs.len() as u32);
    Ok(read)
}

fn private() -> Fault {
    Fault::new(
        Code::NotFound,
        "Esa lista es privada, está vacía o su página no enseña las canciones.",
    )
}

fn song(title: &Value, artist: String, ms: u64) -> Wanted {
    Wanted {
        title: lily_proto::plain(title.as_str().unwrap_or_default(), 300),
        artist: lily_proto::plain(&artist, 300),
        dur_ms: ms,
        ..Default::default()
    }
}

fn deezer(net: &Net, id: &str) -> Result<Read> {
    let id = encode(id, false);
    let head: Value = net.json(
        &format!("https://api.deezer.com/playlist/{id}?limit=1"),
        1 << 20,
    )?;
    let mut read = Read {
        name: lily_proto::plain(head["title"].as_str().unwrap_or_default(), 120),
        total: head["nb_tracks"].as_u64().unwrap_or(0).min(100_000) as u32,
        songs: Vec::new(),
    };
    drop(head);
    while read.songs.len() < MAX_IMPORT {
        let url = format!(
            "https://api.deezer.com/playlist/{id}/tracks?limit=100&index={}",
            read.songs.len()
        );
        let page: Value = net.json(&url, 1 << 20)?;
        let songs = deezer_page(&page);
        let more = songs.len() == 100;
        read.songs.extend(songs);
        if !more {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(read)
}

fn deezer_page(page: &Value) -> Vec<Wanted> {
    let list = page["data"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    list.iter()
        .map(|t| {
            let artist = t["artist"]["name"].as_str().unwrap_or_default().to_owned();
            song(
                &t["title"],
                artist,
                t["duration"].as_u64().unwrap_or(0).min(86_400) * 1000,
            )
        })
        .collect()
}

/// Lo que hay dentro de `<script … id="nombre" …>`.
fn script<'a>(page: &'a str, id: &str) -> Option<&'a str> {
    let at = page.find(&format!("id=\"{id}\""))?;
    let rest = &page[at..];
    let start = rest.find('>')? + 1;
    let end = rest[start..].find("</script>")? + start;
    Some(rest[start..end].trim())
}

fn spotify(page: &str) -> Option<Read> {
    let data: Value = serde_json::from_slice(&base64(script(page, "initialState")?)?).ok()?;
    let lists = data["entities"]["items"].as_object()?;
    let list = lists
        .iter()
        .find(|(key, _)| key.starts_with("spotify:playlist:"))?
        .1;
    let content = &list["content"];
    let songs = content["items"]
        .as_array()?
        .iter()
        .map(|item| {
            // El formato nuevo y el de antes.
            let new = &item["itemV3"]["data"];
            let old = &item["itemV2"]["data"];
            let names = |list: &Value, path: &str| {
                let names: Vec<&str> = list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|a| a.pointer(path)?.as_str())
                    .collect();
                names.join(", ")
            };
            if new.is_object() {
                let id = &new["identityTrait"];
                let seconds = new["consumptionExperienceTrait"]["duration"]["seconds"]
                    .as_u64()
                    .unwrap_or(0);
                song(
                    &id["name"],
                    names(&id["contributors"]["items"], "/name"),
                    seconds.min(86_400) * 1000,
                )
            } else {
                let ms = old["trackDuration"]["totalMilliseconds"]
                    .as_u64()
                    .unwrap_or(0);
                song(
                    &old["name"],
                    names(&old["artists"]["items"], "/profile/name"),
                    ms.min(86_400_000),
                )
            }
        })
        .collect();
    Some(Read {
        name: lily_proto::plain(list["name"].as_str().unwrap_or_default(), 120),
        total: content["totalCount"].as_u64().unwrap_or(0).min(100_000) as u32,
        songs,
    })
}

fn apple(page: &str) -> Option<Read> {
    let data: Value = serde_json::from_str(script(page, "serialized-server-data")?).ok()?;
    // Antes era una lista y ahora un objeto: se buscan las canciones dentro.
    let mut songs = Vec::new();
    let mut name = String::new();
    let sections = data
        .pointer("/data/0/data/sections")
        .or_else(|| data.pointer("/0/data/sections"))?
        .as_array()?;
    for item in sections
        .iter()
        .flat_map(|s| s["items"].as_array().into_iter().flatten())
    {
        let kind = item["id"].as_str().unwrap_or_default();
        if kind.starts_with("track-lockup") {
            let artist = item["artistName"].as_str().unwrap_or_default().to_owned();
            songs.push(song(
                &item["title"],
                artist,
                item["duration"].as_u64().unwrap_or(0).min(86_400_000),
            ));
        } else if name.is_empty() && kind.starts_with("playlist-detail-header") {
            name = lily_proto::plain(item["title"].as_str().unwrap_or_default(), 120);
        }
    }
    if name.is_empty() {
        name = data
            .pointer("/data/0/data/sections/0/items/0/title")
            .and_then(Value::as_str)
            .map(|n| lily_proto::plain(n, 120))
            .unwrap_or_default();
    }
    Some(Read {
        name,
        total: songs.len() as u32,
        songs,
    })
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut n) = (0u32, 0);
    for b in text
        .bytes()
        .filter(|b| *b != b'=' && !b.is_ascii_whitespace())
    {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

/// Canciones que se buscan también en Internet Archive, que es más lento.
const SLOW: usize = 25;

/// Busca cada canción en las fuentes activas, sin prisa: son servicios
/// gratuitos. `progress` recibe cuántas van.
pub fn matching(sources: &Sources, read: Read, progress: impl Fn(u32, u32)) -> Import {
    let total = read.songs.len() as u32;
    let mut import = Import {
        name: read.name,
        total: read.total,
        read: total,
        ..Default::default()
    };
    let active = sources.active();
    let mut slow = 0;
    let mut down: Vec<(Source, u32)> = Vec::new();
    for (i, want) in read.songs.into_iter().enumerate() {
        let known = known(sources, &want);
        let online = known.is_none();
        let found = known.or_else(|| {
            for source in [
                Source::Local,
                Source::Audius,
                Source::Jamendo,
                Source::Archive,
            ] {
                let failures = down.iter().find(|d| d.0 == source).map_or(0, |d| d.1);
                // Una fuente que falla tres veces seguidas ya no se molesta.
                if !active.contains(&source) || failures >= 3 {
                    continue;
                }
                if source == Source::Archive {
                    slow += 1;
                    if slow > SLOW {
                        continue;
                    }
                }
                match look(sources, source, &want) {
                    Ok(found) => {
                        down.retain(|d| d.0 != source);
                        if found.is_some() {
                            return found;
                        }
                    }
                    Err(_) => match down.iter_mut().find(|d| d.0 == source) {
                        Some(d) => d.1 += 1,
                        None => down.push((source, 1)),
                    },
                }
            }
            None
        });
        match found {
            Some(track) => import.found.push(track),
            None => import.missing.push(Missing {
                title: want.title,
                artist: want.artist,
            }),
        }
        progress(i as u32 + 1, total);
        if online && !sources.mock {
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
    }
    import
}

/// La canción exacta, si el archivo la nombra y se puede usar.
fn known(sources: &Sources, want: &Wanted) -> Option<Track> {
    if let Some(track) = &want.track {
        return match track.source {
            Source::Local => sources.db.local(&track.id).ok().map(|l| l.0),
            _ => {
                let mut track = track.clone();
                // Los datos del archivo pueden mentir: mandan los guardados.
                if let Some(saved) = sources.db.known(track.source, &track.id) {
                    track = saved;
                }
                Some(track)
            }
        };
    }
    sources.db.local_by_path(want.path.as_deref()?)
}

fn look(sources: &Sources, source: Source, want: &Wanted) -> Result<Option<Track>> {
    let question = format!(
        "{} {}",
        text::artist(&want.artist),
        text::title(&want.title)
    );
    let question = question.trim();
    if question.is_empty() {
        return Ok(None);
    }
    let list = sources.hits(source, question, 10, 0)?;
    Ok(best(want, list))
}

fn best(want: &Wanted, list: Vec<Hit>) -> Option<Track> {
    list.into_iter()
        // Una subida sin verificar que se llama igual puede no ser esa.
        .filter(|h| h.sure)
        .map(|h| {
            let score = text::likeness(
                (&want.title, &want.artist, want.dur_ms),
                (&h.track.title, &h.track.artist, h.track.dur_ms),
            );
            (score, h.track)
        })
        .filter(|(score, _)| *score >= 0.7)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, t)| t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_rebuilt_from_scratch() {
        let ok = |url: &str| link(url).ok();
        assert_eq!(
            ok("https://www.deezer.com/es/playlist/908622995?x=1"),
            Some(Link::Deezer("908622995".into()))
        );
        assert_eq!(
            ok(" https://link.deezer.com/s/30aBc "),
            Some(Link::Short("30aBc".into()))
        );
        assert_eq!(
            ok("https://open.spotify.com/intl-es/playlist/37i9dQZF1DXcBWIGoYBM5M?si=ab"),
            Some(Link::Spotify("37i9dQZF1DXcBWIGoYBM5M".into()))
        );
        assert_eq!(
            ok("https://music.apple.com/co/playlist/exitos/pl.f4d106fed2bd41149aaacabb233eb5eb"),
            Some(Link::Apple(
                "co/playlist/pl.f4d106fed2bd41149aaacabb233eb5eb".into()
            ))
        );
        for bad in [
            "https://www.youtube.com/playlist?list=PL1",
            "https://open.spotify.com/track/1",
            "https://evil.com/playlist/1",
            "https://open.spotify.com.evil.com/playlist/1",
            "https://x@open.spotify.com/playlist/1",
            "file:///c:/x",
            "https://www.deezer.com/playlist/1%2f..",
            "https://music.apple.com/us/playlist/x/pl.a/../b",
            "",
        ] {
            assert!(link(bad).is_err(), "{bad}");
        }
    }

    fn encode64(text: &str) -> String {
        const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        text.as_bytes()
            .chunks(3)
            .map(|c| {
                let n = c.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b)) << (8 * (3 - c.len()));
                (0..4)
                    .map(|i| {
                        if i <= c.len() {
                            SET[(n >> (18 - 6 * i)) as usize & 63] as char
                        } else {
                            '='
                        }
                    })
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn reads_what_each_page_shows() {
        let state = r#"{"entities":{"items":{"spotify:playlist:1":{"name":"Éxitos","content":{"totalCount":50,"items":[
            {"itemV3":{"data":{"consumptionExperienceTrait":{"duration":{"seconds":199}},
              "identityTrait":{"name":"Río","contributors":{"items":[{"name":"Ana"},{"name":"Eva"}]}}}}},
            {"itemV2":{"data":{"name":"Mar","trackDuration":{"totalMilliseconds":180500},
              "artists":{"items":[{"profile":{"name":"Leo"}}]}}}},
            {"itemV3":{"data":{}}}]}}}}}"#;
        let page = format!(
            "<html><script id=\"initialState\" type=\"text/plain\">{}</script>",
            encode64(state)
        );
        let read = spotify(&page).unwrap();
        assert_eq!((read.name.as_str(), read.total), ("Éxitos", 50));
        assert_eq!(
            (read.songs[0].artist.as_str(), read.songs[0].dur_ms),
            ("Ana, Eva", 199_000)
        );
        assert_eq!(
            (read.songs[1].title.as_str(), read.songs[1].dur_ms),
            ("Mar", 180_500)
        );
        assert!(spotify("<html></html>").is_none());
        assert!(spotify("<script id=\"initialState\">***</script>").is_none());

        let page = r#"<script type="application/json" id="serialized-server-data">{"data":[{"data":{"sections":[
            {"items":[{"id":"playlist-detail-header-section - pl.1","title":"Hoy"}]},
            {"items":[{"id":"track-lockup - pl.1 - 9","title":"Sol","artistName":"Ana","duration":208810},
                      {"id":"otra-cosa","title":"No"}]}]}}]}</script>"#;
        let read = apple(page).unwrap();
        assert_eq!((read.name.as_str(), read.songs.len()), ("Hoy", 1));
        assert_eq!(
            (read.songs[0].artist.as_str(), read.songs[0].dur_ms),
            ("Ana", 208_810)
        );

        let page = serde_json::json!({"data": [{"title": "Luz", "duration": 100, "artist": {"name": "Ana"}}]});
        assert_eq!(deezer_page(&page)[0].dur_ms, 100_000);
        assert!(deezer_page(&serde_json::json!({"error": {"code": 800}})).is_empty());
    }

    #[test]
    fn the_wrong_song_is_worse_than_none() {
        use crate::db::tests::song as track;
        let want = Wanted {
            title: "Río".into(),
            artist: "Ana".into(),
            dur_ms: 200_000,
            ..Default::default()
        };
        let list = vec![
            track("1", "Río", "Otra").into(),
            track("2", "Río (Remix)", "Ana").into(),
            track("3", "Rio", "Ana").into(),
        ];
        assert_eq!(best(&want, list).unwrap().id, "3");
        assert!(best(&want, vec![track("1", "Río", "Otra").into()]).is_none());
        // La subió cualquiera, con su nombre en el título.
        let upload = Hit {
            sure: false,
            ..track("4", "Ana - Río", "Fan").into()
        };
        let checked = Hit {
            sure: true,
            ..upload.clone()
        };
        assert!(best(&want, vec![upload]).is_none());
        assert_eq!(best(&want, vec![checked]).unwrap().id, "4");
    }
}
