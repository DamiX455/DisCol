//! Música con amigos, sin servidor propio: todo viaja en lo que Discord ya
//! tiene (la actividad, los mensajes y las encuestas), y solo cuando el
//! usuario lo pulsa.
//!
//! Lo que llega de otras personas no se da por bueno: de un mensaje solo se
//! saca una fuente y un identificador con la forma correcta. El título y la
//! carátula los pregunta luego el motor a la propia fuente.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use lily_proto::{Source, Track, plain, valid_id};
use serde_json::{Value, json};

/// Nombre de la actividad.
pub const ACTIVITY: &str = "LilyMusic";
/// Discord no admite un `party.id` más largo.
const MAX_PARTY: usize = 128;
/// Canciones de una lista compartida que se leen de un mensaje.
pub const MAX_SHARED: usize = 20;
/// Discord no admite mensajes más largos, en UTF-16.
const MAX_MESSAGE: usize = 2000;

/// Cómo se comparte lo que suena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Cada uno pone lo suyo; los demás pueden sumarse.
    Listen,
    /// Uno manda y avisa de que pincha para los demás.
    Dj,
    /// «Adivina la canción»: no se dice cuál es.
    Guess,
}

impl Mode {
    fn letter(self) -> &'static str {
        match self {
            Self::Listen => "oye",
            Self::Dj => "dj",
            Self::Guess => "adivina",
        }
    }
}

/// Solo letras, cifras, `-` y `.`; lo demás, en `%XX`. Así un identificador
/// no puede romper el mensaje ni cambiar su formato.
fn encode(id: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.') {
            out.push(b.into());
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn decode(text: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'%' => {
                let pair = [bytes.next()?, bytes.next()?];
                let pair = std::str::from_utf8(&pair).ok()?;
                out.push(u8::from_str_radix(pair, 16).ok()?);
            }
            b if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.') => out.push(b),
            _ => return None,
        }
    }
    String::from_utf8(out).ok()
}

/// Si otra persona puede oír esta canción: la música de tu disco no.
pub fn online(track: &Track) -> bool {
    track.source != Source::Local
}

/// `audius:D7KyD`. `None` para la música del disco.
pub fn token(track: &Track) -> Option<String> {
    online(track).then(|| format!("{}:{}", track.source.name(), encode(&track.id)))
}

/// Una canción a partir de su referencia. Llega sin título: lo da la fuente.
pub fn from_token(token: &str) -> Option<Track> {
    let (source, id) = token.split_once(':')?;
    let source = Source::from_name(source).filter(|s| *s != Source::Local)?;
    let id = decode(id)?;
    valid_id(source, &id).then(|| Track {
        source,
        id,
        title: String::new(),
        artist: String::new(),
        album: String::new(),
        dur_ms: 0,
        art: String::new(),
        genre: String::new(),
        link: String::new(),
    })
}

/// Lo que se publica en la actividad mientras suena algo.
/// `start` es cuándo habría empezado la canción, en milisegundos Unix.
pub fn activity(track: &Track, mode: Mode, start: u64) -> Value {
    let hidden = mode == Mode::Guess;
    let title = if hidden {
        "Adivina la canción".to_owned()
    } else {
        plain(&track.title, 120)
    };
    let mut out = json!({
        "type": 2,
        "name": ACTIVITY,
        "details": if title.chars().count() < 2 { format!("{title} ·") } else { title },
        "timestamps": { "start": start },
    });
    let artist = plain(&track.artist, 120);
    if !hidden && artist.chars().count() >= 2 {
        out["state"] = json!(artist);
    }
    // En una adivinanza, la duración sería una pista.
    if track.dur_ms > 0 && !hidden {
        out["timestamps"]["end"] = json!(start.saturating_add(track.dur_ms));
    }
    if let Some(party) = party(track, mode) {
        out["party"] = json!({ "id": party });
    }
    out
}

fn party(track: &Track, mode: Mode) -> Option<String> {
    let id = format!("lily:{}:{}", mode.letter(), token(track)?);
    (id.len() <= MAX_PARTY).then_some(id)
}

/// Lee el `party.id` de otra persona.
pub fn from_party(id: &str) -> Option<(Mode, Track)> {
    if id.len() > MAX_PARTY {
        return None;
    }
    let (mode, token) = id.strip_prefix("lily:")?.split_once(':')?;
    let mode = [Mode::Listen, Mode::Dj, Mode::Guess]
        .into_iter()
        .find(|m| m.letter() == mode)?;
    Some((mode, from_token(token)?))
}

/// Qué hacer para ir a la par de quien pone la música.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Ya va bien.
    Keep,
    /// Saltar a este momento.
    Seek(u64),
    /// Su canción ya terminó: esperar a la siguiente.
    Wait,
}

/// Compara `pos_ms` con donde debería ir. `start` y `now` son relojes Unix:
/// el del amigo y el de este equipo, que pueden no coincidir del todo.
pub fn keep_up(start: u64, now: u64, dur_ms: u64, pos_ms: u64) -> Step {
    /// Menos desfase que esto no se corrige: el salto se notaría más.
    const SLACK: u64 = 1_500;
    // Una emisora va en directo: no hay nada que ajustar.
    if dur_ms == 0 {
        return Step::Keep;
    }
    let target = now.saturating_sub(start);
    if target >= dur_ms {
        return Step::Wait;
    }
    if target.abs_diff(pos_ms) > SLACK {
        Step::Seek(target)
    } else {
        Step::Keep
    }
}

/// Un título para un mensaje: sin menciones, enlaces ni formato.
pub fn quote(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in plain(text, max).replace("://", ": //").chars() {
        match c {
            '@' => out.push('＠'),
            '#' => out.push('＃'),
            '<' => out.push('‹'),
            '>' => out.push('›'),
            '`' => out.push('\''),
            '*' | '_' | '~' | '|' | '\\' | '[' | ']' => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

/// «Título · Artista», para un mensaje.
fn named(track: &Track, max: usize) -> String {
    let title = quote(&track.title, max);
    let title = if title.is_empty() {
        "Canción sin título".to_owned()
    } else {
        title
    };
    match quote(&track.artist, max) {
        artist if artist.is_empty() => title,
        artist => format!("{title} · {artist}"),
    }
}

/// Lo que un mensaje de LilyMusic lleva dentro.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shared {
    /// Tarjeta de una canción.
    Song(Track),
    /// Una lista entera, con su identificador.
    List { id: String, tracks: Vec<Track> },
    /// Alguien añade a una lista.
    Add { id: String, tracks: Vec<Track> },
}

const SONG: &str = "-# LilyMusic canción ";
const LIST: &str = "-# LilyMusic lista ";
const ADD: &str = "-# LilyMusic añade ";

/// El texto de una tarjeta. La imagen va aparte, como adjunto.
pub fn song_message(track: &Track) -> Option<String> {
    Some(format!("**{}**\n{SONG}{}", named(track, 90), token(track)?))
}

/// Una lista compartida con las canciones que quepan. La música del disco se
/// queda fuera: nadie más podría oírla. Devuelve también cuántas entraron.
pub fn list_message(id: &str, name: &str, tracks: &[Track]) -> Option<(String, usize)> {
    let name = quote(name, 60);
    let mut head = format!("**Lista compartida: {name}**\n");
    let mut tail = format!("{LIST}{id}");
    let mut count = 0;
    for track in tracks {
        let Some(token) = token(track) else { continue };
        let line = format!("{}. {}\n", count + 1, named(track, 50));
        let size = [&head, &tail, &line, &token]
            .iter()
            .map(|s| s.encode_utf16().count())
            .sum::<usize>();
        if count == MAX_SHARED || size + 1 > MAX_MESSAGE {
            break;
        }
        head.push_str(&line);
        tail.push(' ');
        tail.push_str(&token);
        count += 1;
    }
    (count > 0 && list_id(id)).then(|| (head + &tail, count))
}

/// Lo que se envía al pulsar «Añadir» en una lista de otra persona.
pub fn add_message(id: &str, track: &Track) -> Option<String> {
    list_id(id).then_some(())?;
    Some(format!(
        "Añado a la lista: **{}**\n{ADD}{id} {}",
        named(track, 90),
        token(track)?
    ))
}

fn list_id(id: &str) -> bool {
    (4..=12).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Un identificador nuevo para una lista.
pub fn new_list_id(seed: u64) -> String {
    const LETTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    // SplitMix64: reparte bien los bits aunque la semilla sea la hora.
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (0..8)
        .map(|i| char::from(LETTERS[(z >> (i * 5) & 31) as usize]))
        .collect()
}

/// Lee un mensaje de LilyMusic. Solo mira su última línea, y de ella solo
/// referencias bien formadas.
pub fn read(content: &str) -> Option<Shared> {
    if content.len() > 4 * MAX_MESSAGE {
        return None;
    }
    let line = content.trim_end().lines().last()?.trim_end();
    let tracks = |text: &str| -> Vec<Track> {
        let mut out: Vec<Track> = Vec::new();
        for track in text.split(' ').take(MAX_SHARED).filter_map(from_token) {
            if !out.iter().any(|t| t.same(&track)) {
                out.push(track);
            }
        }
        out
    };
    if let Some(token) = line.strip_prefix(SONG) {
        return Some(Shared::Song(from_token(token)?));
    }
    let with_id = |rest: &str| {
        let (id, rest) = rest.split_once(' ')?;
        let tracks = tracks(rest);
        (list_id(id) && !tracks.is_empty()).then(|| (id.to_owned(), tracks))
    };
    if let Some(rest) = line.strip_prefix(LIST) {
        let (id, tracks) = with_id(rest)?;
        return Some(Shared::List { id, tracks });
    }
    let (id, tracks) = with_id(line.strip_prefix(ADD)?)?;
    Some(Shared::Add { id, tracks })
}

/// Lo que dice la primera línea de un mensaje de LilyMusic, sin su formato.
/// Es texto de otra persona: solo se enseña.
pub fn headline(content: &str) -> String {
    let line = content.trim_start().lines().next().unwrap_or_default();
    let line = line
        .split_once("**")
        .and_then(|(_, rest)| rest.rsplit_once("**"))
        .map_or(line, |(inside, _)| inside);
    let mut out = String::new();
    let mut escaped = false;
    for c in line.chars().take(400) {
        if c == '\\' && !escaped {
            escaped = true;
            continue;
        }
        escaped = false;
        out.push(c);
    }
    let out = plain(&out, 160);
    let name = out.strip_prefix("Lista compartida: ").map(str::to_owned);
    name.unwrap_or(out)
}

/// Junta una lista con lo que otros le añadieron, en el orden de la charla.
pub fn gather<'a>(id: &str, messages: impl IntoIterator<Item = &'a str>) -> Vec<Track> {
    const MAX: usize = 200;
    let mut out: Vec<Track> = Vec::new();
    for shared in messages.into_iter().filter_map(read) {
        let (Shared::List { id: list, tracks } | Shared::Add { id: list, tracks }) = shared else {
            continue;
        };
        if list == id {
            for track in tracks {
                if out.len() < MAX && !out.iter().any(|t| t.same(&track)) {
                    out.push(track);
                }
            }
        }
    }
    out
}

/// Cada respuesta de una encuesta de Discord, en UTF-16.
const MAX_ANSWER: usize = 55;

/// Una canción como respuesta de encuesta: una línea sin `|`.
pub fn answer(track: &Track) -> String {
    let title = plain(&track.title, 80).replace('|', "/");
    let artist = plain(&track.artist, 80).replace('|', "/");
    let mut text = if artist.is_empty() {
        title
    } else {
        format!("{title} · {artist}")
    };
    if text.is_empty() {
        text = "Sin título".into();
    }
    while text.encode_utf16().count() > MAX_ANSWER {
        text.pop();
    }
    text.truncate(text.trim_end().len());
    text
}

/// La orden que crea la encuesta nativa, con 2 a 4 canciones distintas.
pub fn vote_command(question: &str, tracks: &[Track]) -> Option<String> {
    let answers: Vec<String> = tracks.iter().map(answer).collect();
    let repeated = (1..answers.len()).any(|i| answers[..i].contains(&answers[i]));
    if !(2..=4).contains(&answers.len()) || repeated {
        return None;
    }
    let question = plain(question, 200).replace('|', "/");
    Some(format!("/encuesta {question} | {}", answers.join(" | ")))
}

/// La más votada; en empate, la primera. `None` si nadie votó.
pub fn winner(votes: &[u32]) -> Option<usize> {
    let best = votes.iter().copied().max().filter(|v| *v > 0)?;
    votes.iter().position(|v| *v == best)
}

/// Gustos resumidos para comparar con un amigo. No lleva nombres: solo un
/// número corto por artista y por género, y su peso.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Taste {
    artists: Vec<(u32, u8)>,
    genres: Vec<(u32, u8)>,
}

const CODE: &str = "LILY1-";
const MAX_ARTISTS: usize = 24;
const MAX_GENRES: usize = 10;

/// FNV-1a del nombre en minúsculas y sin espacios repetidos.
fn mark(name: &str) -> u32 {
    plain(name, 200)
        .to_lowercase()
        .bytes()
        .fold(0x811C_9DC5, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        })
}

impl Taste {
    /// Con lo más escuchado y cuánto, de más a menos.
    pub fn new<'a>(
        artists: impl IntoIterator<Item = (&'a str, u64)>,
        genres: impl IntoIterator<Item = (&'a str, u64)>,
    ) -> Self {
        fn weigh<'a>(list: impl IntoIterator<Item = (&'a str, u64)>, max: usize) -> Vec<(u32, u8)> {
            let mut out: Vec<(u32, u64)> = Vec::new();
            for (name, weight) in list {
                let mark = mark(name);
                if weight > 0 && !name.trim().is_empty() && !out.iter().any(|(m, _)| *m == mark) {
                    out.push((mark, weight));
                }
            }
            out.sort_by_key(|(_, weight)| std::cmp::Reverse(*weight));
            out.truncate(max);
            let top = out.first().map_or(1, |(_, weight)| *weight);
            out.into_iter()
                .map(|(mark, weight)| (mark, (weight.saturating_mul(255) / top).max(1) as u8))
                .collect()
        }
        Self {
            artists: weigh(artists, MAX_ARTISTS),
            genres: weigh(genres, MAX_GENRES),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.artists.is_empty() && self.genres.is_empty()
    }

    /// El código que se copia y se pega.
    pub fn code(&self) -> String {
        let mut bytes = vec![self.artists.len() as u8, self.genres.len() as u8];
        for (mark, weight) in self.artists.iter().chain(&self.genres) {
            bytes.extend(mark.to_le_bytes());
            bytes.push(*weight);
        }
        bytes.push(check(&bytes));
        format!("{CODE}{}", URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn from_code(code: &str) -> Option<Self> {
        let code = code.trim().strip_prefix(CODE)?;
        if code.len() > 400 {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(code).ok()?;
        let (sum, bytes) = bytes.split_last()?;
        let (head, rest) = bytes.split_at_checked(2)?;
        let (artists, genres) = (usize::from(head[0]), usize::from(head[1]));
        if check(bytes) != *sum
            || artists > MAX_ARTISTS
            || genres > MAX_GENRES
            || rest.len() != (artists + genres) * 5
        {
            return None;
        }
        let mut all: Vec<(u32, u8)> = rest
            .as_chunks::<5>()
            .0
            .iter()
            .map(|&[a, b, c, d, weight]| (u32::from_le_bytes([a, b, c, d]), weight))
            .collect();
        let genres = all.split_off(artists);
        Some(Self {
            artists: all,
            genres,
        })
    }

    /// De 0 a 100. Los géneros cuentan algo más que los artistas: dos
    /// personas pueden tener gustos muy parecidos sin repetir ninguno.
    pub fn compare(&self, other: &Self) -> u8 {
        fn alike(a: &[(u32, u8)], b: &[(u32, u8)]) -> Option<f32> {
            if a.is_empty() || b.is_empty() {
                return None;
            }
            let of = |list: &[(u32, u8)], mark: u32| {
                list.iter()
                    .find(|(m, _)| *m == mark)
                    .map_or(0, |(_, w)| u32::from(*w))
            };
            let both: u32 = a.iter().map(|(m, w)| of(b, *m).min(u32::from(*w))).sum();
            let all = a.iter().chain(b).map(|(_, w)| u32::from(*w)).sum::<u32>() - both;
            // La raíz abre la parte baja, donde caen casi todos.
            Some((both as f32 / all.max(1) as f32).sqrt())
        }
        let share = match (
            alike(&self.artists, &other.artists),
            alike(&self.genres, &other.genres),
        ) {
            (Some(a), Some(g)) => a * 0.45 + g * 0.55,
            (Some(one), None) | (None, Some(one)) => one,
            (None, None) => 0.,
        };
        (share * 100.).round() as u8
    }

    /// Cuáles de estos nombres, que son los de quien compara, tiene también
    /// el otro. Los nombres nunca viajan en el código.
    pub fn shares<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
        names
            .into_iter()
            .filter(|name| {
                let mark = mark(name);
                self.artists
                    .iter()
                    .chain(&self.genres)
                    .any(|(m, _)| *m == mark)
            })
            .collect()
    }
}

fn check(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0x5A, |sum: u8, b| sum.rotate_left(1) ^ b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(source: Source, id: &str, title: &str) -> Track {
        Track {
            source,
            id: id.into(),
            title: title.into(),
            artist: "Marea".into(),
            album: String::new(),
            dur_ms: 200_000,
            art: String::new(),
            genre: String::new(),
            link: String::new(),
        }
    }

    #[test]
    fn a_shared_message_says_its_name() {
        let track = song(Source::Audius, "D7KyD", "Lluvia *de* [abril]");
        let text = song_message(&track).unwrap();
        assert_eq!(headline(&text), "Lluvia *de* [abril] · Marea");
        let (text, _) = list_message("abcd2345", "Viaje_1", &[track]).unwrap();
        assert_eq!(headline(&text), "Viaje_1");
        assert_eq!(headline("hola\u{202e}\nadiós"), "hola");
        assert_eq!(headline(""), "");
    }

    #[test]
    fn references_survive_the_trip() {
        for (source, id) in [
            (Source::Audius, "D7KyD"),
            (Source::Jamendo, "1884527"),
            (Source::Archive, "luz_1972/Cara A/01 Mañana.mp3"),
            (Source::Radio, "960761d5-0601-11e8-ae97-52543be04c81"),
        ] {
            let track = song(source, id, "x");
            let token = token(&track).unwrap();
            assert!(token.is_ascii() && !token.contains([' ', '_', '/', '*']));
            assert!(from_token(&token).unwrap().same(&track), "{token}");
        }
        assert!(token(&song(Source::Local, &"a".repeat(32), "x")).is_none());
        for bad in [
            "",
            "audius",
            "audius:",
            "audius:../x",
            "audius:a%2",
            "audius:a%zz",
            "local:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "youtube:dQw4w9WgXcQ",
            "archive:a%2F..%2Fb",
            "jamendo:12;drop",
            "archive:%ff%fe",
        ] {
            assert!(from_token(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn activity_carries_the_song_and_the_clock() {
        let track = song(Source::Audius, "D7KyD", "Luz");
        let a = activity(&track, Mode::Dj, 1000);
        assert_eq!(a["name"], "LilyMusic");
        assert_eq!(a["details"], "Luz");
        assert_eq!(a["timestamps"]["end"], 201_000);
        let (mode, seen) = from_party(a["party"]["id"].as_str().unwrap()).unwrap();
        assert!(mode == Mode::Dj && seen.same(&track));
        // En la adivinanza no se cuela nada que la descubra a simple vista.
        let hidden = activity(&track, Mode::Guess, 1000).to_string();
        assert!(!hidden.contains("Luz") && !hidden.contains("Marea") && !hidden.contains("end"));
        // Lo del disco se dice, pero nadie puede seguirlo.
        let mine = activity(&song(Source::Local, &"a".repeat(32), "Y"), Mode::Listen, 5);
        assert!(mine.get("party").is_none());
        assert_eq!(mine["details"], "Y ·");
        assert!(from_party("lily:dj:youtube:abc").is_none());
        assert!(from_party("spotify:123").is_none());
        assert!(from_party(&format!("lily:oye:archive:{}", "a".repeat(200))).is_none());
    }

    #[test]
    fn following_corrects_only_what_is_heard() {
        assert_eq!(keep_up(1000, 31_000, 200_000, 29_000), Step::Keep);
        assert_eq!(keep_up(1000, 31_000, 200_000, 10_000), Step::Seek(30_000));
        assert_eq!(keep_up(1000, 31_000, 200_000, 50_000), Step::Seek(30_000));
        assert_eq!(keep_up(1000, 900_000, 200_000, 0), Step::Wait);
        assert_eq!(keep_up(1000, 900_000, 0, 5), Step::Keep);
        // Un reloj adelantado no manda a un tiempo negativo.
        assert_eq!(keep_up(9000, 1000, 200_000, 0), Step::Keep);
    }

    #[test]
    fn shared_messages_are_read_back() {
        let a = song(Source::Audius, "D7KyD", "Luz");
        let b = song(Source::Archive, "luz_1972/01.mp3", "Sombra");
        let mine = song(Source::Local, &"a".repeat(32), "Mía");
        let text = song_message(&a).unwrap();
        assert!(matches!(read(&text), Some(Shared::Song(t)) if t.same(&a)));
        assert!(song_message(&mine).is_none());

        let id = new_list_id(7);
        assert!(list_id(&id) && id != new_list_id(8));
        let (text, count) = list_message(&id, "Viaje", &[a.clone(), mine, b.clone()]).unwrap();
        assert_eq!(count, 2);
        let Some(Shared::List { id: seen, tracks }) = read(&text) else {
            panic!("{text}")
        };
        assert_eq!((seen.as_str(), tracks.len()), (id.as_str(), 2));
        assert!(tracks[1].same(&b) && tracks[1].title.is_empty());

        let c = song(Source::Jamendo, "44", "Otra");
        let add = add_message(&id, &c).unwrap();
        let other = add_message(&new_list_id(99), &c).unwrap();
        let all = gather(&id, [text.as_str(), "hola", &other, &add, &add]);
        assert_eq!(all.len(), 3);
        assert!(all[2].same(&c));
    }

    #[test]
    fn hostile_messages_say_nothing() {
        for bad in [
            "",
            "-# LilyMusic canción",
            "-# LilyMusic canción https://malo.example/x.exe",
            "-# LilyMusic lista ABC audius:a",
            "-# LilyMusic lista abcd",
            "-# LilyMusic lista abcd file:///c:/x",
            "-# LilyMusic canción audius:D7KyD\nmira esto",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
        let many = format!("{LIST}abcd{}", " audius:a".repeat(500));
        assert!(matches!(read(&many), Some(Shared::List { tracks, .. }) if tracks.len() == 1));
        assert_eq!(read(&"x".repeat(100_000)), None);
        // Un título ajeno no menciona a nadie ni abre un enlace.
        let evil = quote("@everyone <@123> **a** `b` https://x.y [z](w)\u{202e}", 200);
        assert_eq!(
            evil,
            "＠everyone ‹＠123› \\*\\*a\\*\\* 'b' https: //x.y \\[z\\](w)"
        );
    }

    #[test]
    fn long_lists_fit_in_a_message() {
        let tracks: Vec<Track> = (0..60)
            .map(|i| {
                song(
                    Source::Audius,
                    &format!("Id{i}"),
                    &"Título larguísimo ".repeat(9),
                )
            })
            .collect();
        let (text, count) = list_message("abcd", "Larga", &tracks).unwrap();
        assert!(text.encode_utf16().count() <= MAX_MESSAGE && count >= 10);
        assert!(matches!(read(&text), Some(Shared::List { tracks, .. }) if tracks.len() == count));
    }

    #[test]
    fn votes() {
        let a = song(Source::Audius, "a", "Uno | dos");
        let b = song(Source::Audius, "b", &"largo ".repeat(30));
        let text = vote_command("¿Cuál va ahora?", &[a.clone(), b.clone()]).unwrap();
        assert!(text.starts_with("/encuesta ¿Cuál va ahora? | Uno / dos · Marea | largo"));
        assert_eq!(text.matches('|').count(), 2);
        assert!(answer(&b).encode_utf16().count() <= 55);
        assert!(vote_command("x", std::slice::from_ref(&a)).is_none());
        assert!(vote_command("x", &[a.clone(), a]).is_none());
        assert_eq!(winner(&[1, 3, 3]), Some(1));
        assert_eq!(winner(&[0, 0]), None);
    }

    #[test]
    fn taste_codes() {
        let mine = Taste::new(
            [("Marea", 900), ("Luz", 300), (" ", 5)],
            [("Rock", 800), ("Pop", 100)],
        );
        let code = mine.code();
        assert!(code.starts_with("LILY1-") && code.len() < 260);
        assert_eq!(Taste::from_code(&format!("  {code}\n")).unwrap(), mine);
        assert_eq!(mine.compare(&mine), 100);
        let far = Taste::new([("Nadie", 5)], [("Jazz", 5)]);
        assert_eq!(mine.compare(&far), 0);
        let near = Taste::new([("marea", 10)], [("rock", 10), ("Jazz", 10)]);
        let score = mine.compare(&near);
        assert!((50..100).contains(&score), "{score}");
        assert_eq!(mine.compare(&near), near.compare(&mine));
        assert_eq!(near.shares(["Marea", "Luz", "Rock"]), ["Marea", "Rock"]);
        assert_eq!(mine.compare(&Taste::default()), 0);
        // Un código cambiado, cortado o sin sentido no vale.
        let mut broken = code.clone().into_bytes();
        broken[12] ^= 1;
        assert!(Taste::from_code(std::str::from_utf8(&broken).unwrap()).is_none());
        for bad in ["", "LILY1-", "LILY1-AA", &code[..30], "LILY1-/w8PDw"] {
            assert!(Taste::from_code(bad).is_none(), "{bad}");
        }
        assert!(Taste::from_code(&format!("LILY1-{}", "A".repeat(9999))).is_none());
    }
}
