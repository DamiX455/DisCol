//! Letras de LRCLIB, <https://lrclib.net/docs>: libre y sin clave. Cada una
//! se guarda, así que solo se pide una vez.

use lily_proto::{Answer, Code, Fault, LyricHit, Source, Track};
use serde::Deserialize;

use crate::db::{Db, Lyrics};
use crate::net::{Net, Result, encode};
use crate::text;

const API: &str = "https://lrclib.net/api";
const MAX: u64 = 1 << 20;
/// Letras más largas que esto no son letras.
const MAX_TEXT: usize = 64 << 10;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Found {
    track_name: Option<String>,
    artist_name: Option<String>,
    album_name: Option<String>,
    duration: Option<f64>,
    instrumental: Option<bool>,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

impl Found {
    fn ms(&self) -> u64 {
        (self.duration.unwrap_or(0.).clamp(0., 86_400.) * 1000.) as u64
    }

    fn lyrics(self) -> Lyrics {
        let keep = |t: Option<String>| t.filter(|t| t.len() <= MAX_TEXT).unwrap_or_default();
        let synced = keep(self.synced_lyrics);
        let mut plain = keep(self.plain_lyrics);
        if plain.is_empty() {
            plain = without_times(&synced);
        }
        Lyrics {
            synced,
            plain,
            instrumental: self.instrumental.unwrap_or(false),
        }
    }
}

/// «[00:12.3] Hola» → «Hola».
fn without_times(synced: &str) -> String {
    let mut out = String::new();
    for mut line in synced.lines() {
        while let Some((_, rest)) = line.strip_prefix('[').and_then(|l| l.split_once(']')) {
            line = rest;
        }
        out.push_str(line.trim());
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out
}

pub fn get(net: &Net, db: &Db, track: &Track) -> Result<Answer> {
    let answer = |l: Lyrics| Answer::Lyrics {
        synced: l.synced,
        plain: l.plain,
        instrumental: l.instrumental,
    };
    if let Some(saved) = db.lyrics(track) {
        return Ok(answer(saved));
    }
    let missing = || Fault::new(Code::NotFound, "No hay letra de esta canción.");
    if track.source == Source::Radio || track.title.is_empty() {
        return Err(missing());
    }
    let list: Vec<Found> = net.json(
        &format!(
            "{API}/search?track_name={}&artist_name={}",
            encode(&text::title(&track.title), false),
            encode(&text::artist(&track.artist), false)
        ),
        MAX,
    )?;
    let lyrics = choose(list, track).ok_or_else(missing)?.lyrics();
    // Guardarla es un extra: si el disco falla, se enseña igual.
    let _ = db.save_lyrics(track, &lyrics);
    Ok(answer(lyrics))
}

/// La mejor: de la misma canción, con tiempos y con la duración más cercana.
fn choose(list: Vec<Found>, track: &Track) -> Option<Found> {
    let want = (track.title.as_str(), track.artist.as_str(), track.dur_ms);
    let score = |f: &Found| {
        let title = f.track_name.as_deref().unwrap_or_default();
        let artist = f.artist_name.as_deref().unwrap_or_default();
        let same = text::likeness(want, (title, artist, f.ms()));
        let synced = f.synced_lyrics.as_deref().is_some_and(|s| !s.is_empty());
        let plain = f.plain_lyrics.as_deref().is_some_and(|s| !s.is_empty());
        if same < 0.7 || !(synced || plain || f.instrumental == Some(true)) {
            return 0.;
        }
        // Los tiempos solo valen si dura lo mismo.
        let fits = track.dur_ms == 0 || f.ms().abs_diff(track.dur_ms) <= 4_000;
        same + if synced && fits { 0.3 } else { 0. }
    };
    list.into_iter()
        .map(|f| (score(&f), f))
        .filter(|(s, _)| *s > 0.)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, f)| f)
}

/// El verso que contiene `folded` (ya con [`text::fold`]), o el que más
/// palabras suyas tiene.
pub fn line_with(plain: &str, folded: &str) -> String {
    let words: Vec<&str> = folded.split(' ').collect();
    let best = plain
        .lines()
        .map(|line| {
            let f = text::fold(line);
            let exact = usize::from(f.contains(folded)) * 100;
            (
                exact + words.iter().filter(|w| text::contains(&f, w)).count(),
                line,
            )
        })
        .rev()
        .max_by_key(|(score, _)| *score);
    best.filter(|(score, _)| *score > 0)
        .map(|(_, l)| lily_proto::plain(l, 200))
        .unwrap_or_default()
}

/// Busca un trozo de letra: primero en las guardadas y luego en LRCLIB.
///
/// LRCLIB solo busca por título, artista y disco, no dentro de la letra. Se
/// aprovecha que un trozo pegadizo suele llevar el título: se pregunta por
/// él y por sus partes, y solo vale lo que de verdad contiene el trozo.
pub fn search(net: &Net, db: &Db, fragment: &str) -> Result<Answer> {
    let folded = text::fold(&lily_proto::plain(fragment, 200));
    if folded.chars().count() < 4 {
        return Err(Fault::new(
            Code::Invalid,
            "Escribe unas palabras más de la letra.",
        ));
    }
    let mut hits = db.search_lyrics(&folded)?;
    let mut failed = None;
    for question in questions(&folded) {
        if hits.len() >= 8 {
            break;
        }
        match net.json::<Vec<Found>>(&format!("{API}/search?q={}", encode(&question, false)), MAX) {
            Ok(list) => add(&mut hits, list, &folded),
            Err(fault) => {
                failed = Some(fault);
                break;
            }
        }
        // LRCLIB pide una pausa entre peticiones.
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    match failed {
        Some(fault) if hits.is_empty() => Err(fault),
        _ => Ok(Answer::LyricHits { hits }),
    }
}

/// El trozo entero y sus mitades, tres preguntas como mucho.
fn questions(folded: &str) -> Vec<String> {
    let words: Vec<&str> = folded.split(' ').collect();
    let mut list = vec![words[..words.len().min(8)].join(" ")];
    if words.len() >= 4 {
        let half = words.len().div_ceil(2);
        list.push(words[words.len() - half.min(4)..].join(" "));
        list.push(words[..half.min(4)].join(" "));
    }
    list.dedup();
    list
}

fn add(hits: &mut Vec<LyricHit>, list: Vec<Found>, folded: &str) {
    for found in list {
        let ms = found.ms();
        let (title, artist) = (found.track_name.clone(), found.artist_name.clone());
        let album = found.album_name.clone().unwrap_or_default();
        let (Some(title), Some(artist)) = (title, artist) else {
            continue;
        };
        let plain = found.lyrics().plain;
        let whole = text::fold(&plain);
        if !text::contains(&whole, folded) || hits.len() >= 20 {
            continue;
        }
        let key = (text::title(&title), text::artist(&artist));
        if hits
            .iter()
            .any(|h| (text::title(&h.title), text::artist(&h.artist)) == key)
        {
            continue;
        }
        hits.push(LyricHit {
            title: lily_proto::plain(&title, 300),
            artist: lily_proto::plain(&artist, 300),
            album: lily_proto::plain(&album, 300),
            dur_ms: ms,
            line: line_with(&plain, folded),
            track: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::song;

    fn found(title: &str, artist: &str, seconds: f64, synced: &str, plain: &str) -> Found {
        Found {
            track_name: Some(title.into()),
            artist_name: Some(artist.into()),
            album_name: None,
            duration: Some(seconds),
            instrumental: Some(false),
            plain_lyrics: Some(plain.into()),
            synced_lyrics: Some(synced.into()),
        }
    }

    #[test]
    fn picks_the_timed_lyrics_of_the_same_song() {
        let track = song("A", "Río (Official Video)", "Ana");
        let list = vec![
            found("Río", "Otra", 200., "[00:01.00] no", ""),
            found("Río", "Ana", 199., "", "solo texto"),
            found(
                "Rio",
                "Ana",
                201.,
                "[00:01.00] sí\n[00:02.00][00:09.00] coro",
                "",
            ),
            found("Río", "Ana", 260., "[00:01.00] larga", ""),
        ];
        let lyrics = choose(list, &track).unwrap().lyrics();
        assert_eq!(lyrics.plain, "sí\ncoro");
        assert!(choose(vec![found("Mar", "Ana", 200., "x", "x")], &track).is_none());
        assert!(choose(vec![found("Río", "Ana", 200., "", "")], &track).is_none());
    }

    #[test]
    fn a_fragment_must_really_be_in_the_lyrics() {
        let mut hits = Vec::new();
        let list = vec![
            found(
                "Agua clara",
                "Eva",
                180.,
                "",
                "Uno\nEl agua clara, corre\nfin",
            ),
            found(
                "Agua clara",
                "Eva",
                182.,
                "",
                "El agua clara corre (otra vez)",
            ),
            found("Agua", "Leo", 180., "", "Nada que ver"),
        ];
        add(&mut hits, list, &text::fold("agua clara corre"));
        assert_eq!(hits.len(), 1);
        assert_eq!(
            (hits[0].artist.as_str(), hits[0].line.as_str()),
            ("Eva", "El agua clara, corre")
        );
        assert_eq!(questions("a b c"), ["a b c"]);
        assert_eq!(questions("a b c d e f"), ["a b c d e f", "d e f", "a b c"]);
    }
}
