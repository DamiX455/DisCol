//! Letras de LRCLIB, <https://lrclib.net/docs>: libre y sin clave. Cada una
//! se guarda, así que solo se pide una vez.

use std::ops::Range;

use lily_proto::{
    Answer, Code, Fault, LyricHit, MAX_LYRIC, MAX_OFFSET, Sheet, Song, Source, Track,
};
use serde::Deserialize;

use crate::db::{Db, Lyrics};
use crate::net::{Net, Result, encode};
use crate::sources::Sources;
use crate::text;

const API: &str = "https://lrclib.net/api";
const MAX: u64 = 1 << 20;
/// Letras más largas que esto no son letras.
const MAX_TEXT: usize = 64 << 10;
/// Lo que vale la letra guardada de una canción que suena fuera, en segundos.
const KEPT: i64 = 30 * 86_400;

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
    let l = of_track(net, db, track)?;
    Ok(Answer::Lyrics {
        synced: l.synced,
        plain: l.plain,
        instrumental: l.instrumental,
    })
}

fn missing() -> Fault {
    Fault::new(Code::NotFound, "No hay letra de esta canción.")
}

fn of_track(net: &Net, db: &Db, track: &Track) -> Result<Lyrics> {
    if let Some(saved) = db.lyrics(track) {
        return Ok(saved);
    }
    if track.source == Source::Radio {
        return Err(missing());
    }
    let lyrics = ask(net, (&track.title, &track.artist, track.dur_ms))?;
    // Guardarla es un extra: si el disco falla, se enseña igual.
    let _ = db.save_lyrics(track, &lyrics);
    Ok(lyrics)
}

/// La de una canción por su título, su artista y lo que dura.
fn ask(net: &Net, want: (&str, &str, u64)) -> Result<Lyrics> {
    if want.0.is_empty() {
        return Err(missing());
    }
    let list: Vec<Found> = net.json(
        &format!(
            "{API}/search?track_name={}&artist_name={}",
            encode(&text::title(want.0), false),
            encode(&text::artist(want.1), false)
        ),
        MAX,
    )?;
    Ok(choose(list, want).ok_or_else(missing)?.lyrics())
}

// ---- Con lo que cambió el usuario

/// Con qué nombre se guarda lo de una canción. La que suena aquí se reconoce
/// igual desde el buscador que desde la cola.
fn key(song: &Song) -> String {
    match song.track() {
        Some(t) => format!("{}:{}", t.source.name(), t.id),
        None => format!(
            "{}|{}|{:?}|{}",
            text::artist(&song.artist),
            text::title(&song.title),
            song.version,
            text::fold(&song.note)
        ),
    }
}

/// La letra que hay de una canción, sin nada del usuario.
fn original(sources: &Sources, song: &Song) -> Result<Lyrics> {
    if sources.mock {
        return Ok(crate::mock::lyrics());
    }
    let (net, db) = (&sources.net, &sources.db);
    if let Some(track) = song.track() {
        return of_track(net, db, track);
    }
    let key = format!("letra|{}", key(song));
    if let Some((saved, age)) = db.cached(&key)
        && age < KEPT
        && let Ok(lyrics) = serde_json::from_slice(&saved)
    {
        return Ok(lyrics);
    }
    let lyrics = ask(net, (&song.title, &song.artist, song.dur_ms))?;
    if let Ok(data) = serde_json::to_vec(&lyrics) {
        db.cache(&key, &data);
    }
    Ok(lyrics)
}

pub fn sheet(sources: &Sources, song: &Song) -> Result<Sheet> {
    let mine = sources.db.touched(&key(song));
    let edited = mine.synced.is_some() || mine.plain.is_some();
    let found = match original(sources, song) {
        Ok(found) => found,
        // No hay ninguna, pero el usuario escribió la suya.
        Err(_) if edited => Lyrics::default(),
        Err(fault) => return Err(fault),
    };
    let (synced, theirs) = split(&found.synced);
    let (synced, plain) = match (mine.synced, mine.plain) {
        (Some(synced), Some(plain)) => (synced, plain),
        (Some(synced), None) => {
            let plain = without_times(&synced);
            (synced, plain)
        }
        // Con otras palabras, los tiempos de antes ya no valen.
        (None, Some(plain)) => (String::new(), plain),
        (None, None) if theirs.is_empty() => (synced, found.plain),
        (None, None) => {
            let plain = without_times(&synced);
            (synced, plain)
        }
    };
    Ok(Sheet {
        synced,
        plain,
        translation: mine.translation.unwrap_or(theirs),
        instrumental: found.instrumental && !edited,
        offset_ms: mine.offset_ms,
        edited,
    })
}

/// Lo que llega para cambiar una letra. `None`: eso no cambia.
pub struct Edit {
    pub offset_ms: Option<i32>,
    pub synced: Option<String>,
    pub plain: Option<String>,
    pub translation: Option<String>,
}

pub fn edit(sources: &Sources, song: &Song, edit: Edit) -> Result<Sheet> {
    let unwanted = || {
        Fault::new(
            Code::Invalid,
            "De esa canción no se puede guardar la letra.",
        )
    };
    if song.title.is_empty() || song.track().is_some_and(|t| t.source == Source::Radio) {
        return Err(unwanted());
    }
    let key = key(song);
    let mut mine = sources.db.touched(&key);
    if let Some(ms) = edit.offset_ms {
        mine.offset_ms = ms.clamp(-MAX_OFFSET, MAX_OFFSET);
    }
    for (old, new) in [
        (&mut mine.synced, edit.synced),
        (&mut mine.plain, edit.plain),
        (&mut mine.translation, edit.translation),
    ] {
        if let Some(new) = new {
            let new = tidy(&new)?;
            *old = (!new.is_empty()).then_some(new);
        }
    }
    if mine
        .synced
        .as_ref()
        .is_some_and(|s| !s.lines().any(|l| stamp(l).is_some()))
    {
        return Err(Fault::new(
            Code::Invalid,
            "A esa letra le faltan los tiempos.",
        ));
    }
    sources.db.save_touched(&key, &mine)?;
    // Lo guardado, guardado está, aunque no haya otra letra o falle la red.
    Ok(sheet(sources, song).unwrap_or_else(|_| Sheet {
        offset_ms: mine.offset_ms,
        translation: mine.translation.unwrap_or_default(),
        ..Sheet::default()
    }))
}

/// Un texto escrito a mano: con saltos de línea y nada más raro.
fn tidy(text: &str) -> Result<String> {
    let lines = text.lines().map(|l| {
        let clean: String = l.chars().filter(|c| !c.is_control()).collect();
        clean.trim_end().to_owned()
    });
    let text = lines.collect::<Vec<_>>().join("\n");
    let text = text.trim_matches('\n');
    if text.len() > MAX_LYRIC {
        return Err(Fault::new(Code::Invalid, "Esa letra es demasiado larga."));
    }
    Ok(text.to_owned())
}

/// El tiempo de un verso, «[00:12.30]», y dónde está en la línea.
fn stamp(line: &str) -> Option<Range<usize>> {
    let end = line.find(']')?;
    let time = line.get(1..end).filter(|_| line.starts_with('['))?;
    let (minutes, seconds) = time.split_once(':')?;
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    (digits(minutes) && digits(seconds)).then_some(0..end + 1)
}

/// Aparta la traducción de una letra que ya la trae: cada verso va dos veces
/// con el mismo tiempo, primero el suyo y luego el traducido.
fn split(synced: &str) -> (String, String) {
    let lines: Vec<(&str, &str)> = synced
        .lines()
        .filter_map(|line| Some(line.split_at(stamp(line)?.end)))
        .collect();
    let said = |text: &str| !text.trim().is_empty() && stamp(text).is_none();
    let (mut own, mut other) = (Vec::new(), Vec::new());
    let (mut alone, mut i) = (0, 0);
    while let Some((time, text)) = lines.get(i) {
        own.push(format!("{time}{text}"));
        let next = lines.get(i + 1).filter(|(t, _)| t == time);
        if let Some((_, second)) = next.filter(|(_, second)| said(text) && said(second)) {
            other.push(format!("{time}{second}"));
            i += 1;
        } else if said(text) {
            alone += 1;
        }
        i += 1;
    }
    // Dos o tres repetidos son coros, no una traducción.
    if other.len() < 4 || other.len() * 10 < (other.len() + alone) * 6 {
        return (synced.to_owned(), String::new());
    }
    (own.join("\n"), other.join("\n"))
}

/// La mejor: de la misma canción, con tiempos y con la duración más cercana.
fn choose(list: Vec<Found>, want: (&str, &str, u64)) -> Option<Found> {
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
        let fits = want.2 == 0 || f.ms().abs_diff(want.2) <= 4_000;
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
        let track = ("Río (Official Video)", "Ana", 200_000);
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
        let lyrics = choose(list, track).unwrap().lyrics();
        assert_eq!(lyrics.plain, "sí\ncoro");
        assert!(choose(vec![found("Mar", "Ana", 200., "x", "x")], track).is_none());
        assert!(choose(vec![found("Río", "Ana", 200., "", "")], track).is_none());
    }

    #[test]
    fn a_translation_that_comes_with_the_lyrics_is_told_apart() {
        let both = "[00:01.00]夜に\n[00:01.00]En la noche\n[00:05.00]\n[00:06.00]uno\n[00:06.00]one\n\
                    [00:08.00]dos\n[00:08.00]two\n[00:10.00]tres\n[00:10.00]three\n[00:12.00]oh oh";
        let (own, other) = split(both);
        assert_eq!(
            own,
            "[00:01.00]夜に\n[00:05.00]\n[00:06.00]uno\n[00:08.00]dos\n[00:10.00]tres\n[00:12.00]oh oh"
        );
        assert_eq!(
            other,
            "[00:01.00]En la noche\n[00:06.00]one\n[00:08.00]two\n[00:10.00]three"
        );
        // Una letra normal con un coro a dos voces se queda como está.
        let song = "[ar:Ana]\n[00:01.00]a\n[00:02.00]b\n[00:02.00](b)\n[00:03.00]c\n[00:04.00]d";
        assert_eq!(split(song), (song.into(), String::new()));
        assert_eq!(split("[00:01.00][00:09.00] coro").1, "");
    }

    fn sources() -> Sources {
        let net = std::sync::Arc::new(Net::saved(9));
        Sources::new(net, std::sync::Arc::new(Db::memory()), false)
    }

    fn nothing() -> Edit {
        Edit {
            offset_ms: None,
            synced: None,
            plain: None,
            translation: None,
        }
    }

    #[test]
    fn what_the_user_corrects_stays() {
        let sources = sources();
        let track = song("A", "Río", "Ana");
        let saved = Lyrics {
            synced: "[00:01.00]el rio\n[00:02.00]corre".into(),
            plain: "el rio\ncorre".into(),
            instrumental: false,
        };
        sources.db.save_lyrics(&track, &saved).unwrap();
        let song = Song::from(track);
        let before = sheet(&sources, &song).unwrap();
        assert_eq!(
            (before.plain.as_str(), before.edited),
            ("el rio\ncorre", false)
        );

        let after = edit(
            &sources,
            &song,
            Edit {
                offset_ms: Some(-90_000),
                synced: Some("[00:01.00]el río\r\n[00:02.50]corre\u{7}\r\n\r\n".into()),
                ..nothing()
            },
        )
        .unwrap();
        assert_eq!(after.synced, "[00:01.00]el río\n[00:02.50]corre");
        assert_eq!(
            (after.plain.as_str(), after.edited),
            ("el río\ncorre", true)
        );
        assert_eq!(after.offset_ms, -MAX_OFFSET);
        // La traducción se guarda aparte, y lo demás no cambia.
        let more = Edit {
            translation: Some("the river\nruns".into()),
            ..nothing()
        };
        let after = edit(&sources, &song, more).unwrap();
        assert_eq!(
            (after.translation.as_str(), after.offset_ms),
            ("the river\nruns", -MAX_OFFSET)
        );
        assert!(after.edited);
        // Borrarlo todo devuelve la de antes.
        let back = Edit {
            offset_ms: Some(0),
            synced: Some("  ".into()),
            translation: Some(String::new()),
            ..nothing()
        };
        assert_eq!(edit(&sources, &song, back).unwrap(), before);

        let bad = |text: String| Edit {
            synced: Some(text),
            ..nothing()
        };
        for text in ["sin tiempos".to_owned(), "x".repeat(MAX_LYRIC + 1)] {
            let fault = edit(&sources, &song, bad(text)).unwrap_err();
            assert_eq!(fault.code, Code::Invalid);
        }
        assert_eq!(sheet(&sources, &song).unwrap(), before);
    }

    #[test]
    fn a_song_from_outside_keeps_its_lyrics_too() {
        // Sin red y sin letra: lo que escribe el usuario vale igual.
        let sources = sources();
        let song = Song {
            title: "Karma Police".into(),
            artist: "Radiohead".into(),
            ..Song::default()
        };
        assert!(sheet(&sources, &song).is_err());
        let mine = Edit {
            plain: Some("uno\ndos".into()),
            offset_ms: Some(300),
            ..nothing()
        };
        let saved = edit(&sources, &song, mine).unwrap();
        assert_eq!((saved.plain.as_str(), saved.offset_ms), ("uno\ndos", 300));
        // Escrita de otra manera es la misma canción; el directo, no.
        let same = Song {
            title: "karma police (Remastered)".into(),
            artist: "The Radiohead".into(),
            ..Song::default()
        };
        assert_eq!(sheet(&sources, &same).unwrap(), saved);
        let live = Song {
            version: lily_proto::Version::Live,
            ..song.clone()
        };
        assert!(sheet(&sources, &live).is_err());
        let offset = Edit {
            offset_ms: Some(-20),
            ..nothing()
        };
        assert_eq!(edit(&sources, &live, offset).unwrap().offset_ms, -20);
        assert!(edit(&sources, &Song::default(), nothing()).is_err());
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
