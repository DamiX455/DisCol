//! «Mezclas para esta hora»: se arman aquí, en el equipo, con lo que se oye,
//! lo que gusta y la hora que es. No preguntan ni cuentan nada a nadie, y con
//! los mismos datos salen siempre las mismas. Sin historial son propuestas, y
//! así se dicen.

use std::{cmp::Reverse, collections::HashMap};

use dl_music::proto::{Source, Track};

use super::{Key, catalog::words, key};

/// Las que se enseñan.
pub(super) const SHOWN: usize = 6;
/// Canciones de una mezcla.
pub(super) const SONGS: usize = 24;
/// Con menos canciones propias que estas, la mezcla es una propuesta.
const ENOUGH: usize = 4;
/// Canciones de un mismo artista en una mezcla.
const EACH: usize = 3;
/// Mezclas en las que puede salir una canción.
const TIMES: u8 = 2;

struct Mood {
    /// Los géneros que le tocan, como quedan tras [`words`].
    genres: &'static [&'static str],
    /// A qué horas pega: de la primera a la segunda, sin incluirla.
    hours: &'static [(u32, u32)],
    /// Lo que se busca en las fuentes libres para completarla.
    query: &'static str,
}

/// Su número en la interfaz es la posición más uno: es también su dibujo.
const MOODS: [Mood; 9] = [
    // Noche lenta.
    Mood {
        genres: &[
            "lofi",
            "lo fi",
            "chill",
            "chillout",
            "chillhop",
            "downtempo",
            "trip hop",
            "r b",
            "rnb",
            "soul",
            "bolero",
        ],
        hours: &[(21, 4)],
        query: "lofi",
    },
    // Papel y lluvia.
    Mood {
        genres: &[
            "folk",
            "acoustic",
            "acustica",
            "singer songwriter",
            "cantautor",
            "country",
            "piano",
        ],
        hours: &[(7, 11), (17, 23)],
        query: "acoustic",
    },
    // Costa.
    Mood {
        genres: &[
            "latin",
            "latina",
            "latino",
            "reggae",
            "reggaeton",
            "cumbia",
            "salsa",
            "bachata",
            "merengue",
            "vallenato",
            "bossa nova",
            "samba",
            "surf",
            "afrobeat",
            "afrobeats",
            "tropical",
            "dancehall",
        ],
        hours: &[(11, 20)],
        query: "latin",
    },
    // Horizonte.
    Mood {
        genres: &[
            "soundtrack",
            "banda sonora",
            "cinematic",
            "score",
            "post rock",
            "world",
            "epic",
            "orchestral",
            "new age",
        ],
        hours: &[(6, 9), (17, 21)],
        query: "cinematic",
    },
    // Neón.
    Mood {
        genres: &[
            "electronic",
            "electronica",
            "synthwave",
            "synth pop",
            "synthpop",
            "house",
            "techno",
            "trance",
            "disco",
            "dance",
            "edm",
            "drum bass",
            "drum and bass",
            "dubstep",
            "electropop",
            "future bass",
        ],
        hours: &[(19, 3)],
        query: "synthwave",
    },
    // Sobremesa.
    Mood {
        genres: &[
            "jazz",
            "soul",
            "funk",
            "blues",
            "swing",
            "bossa nova",
            "lounge",
            "bolero",
            "tango",
        ],
        hours: &[(13, 17)],
        query: "jazz",
    },
    // Primer café.
    Mood {
        genres: &["pop", "indie", "alternative", "alternativa"],
        hours: &[(5, 11)],
        query: "indie pop",
    },
    // Impulso.
    Mood {
        genres: &[
            "rock", "metal", "punk", "hardcore", "grunge", "hip hop", "rap", "trap", "drill",
        ],
        hours: &[(8, 13), (16, 21)],
        query: "rock",
    },
    // Enfoque.
    Mood {
        genres: &[
            "ambient",
            "ambiente",
            "classical",
            "clasica",
            "piano",
            "lofi",
            "lo fi",
            "study",
            "instrumental",
            "minimal",
            "baroque",
        ],
        hours: &[(8, 19)],
        query: "ambient",
    },
];

/// Una mezcla para ahora.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Mix {
    /// De 1 a 9.
    pub mood: u8,
    /// Vacía si es una propuesta: sus canciones se buscan al pulsarla.
    pub songs: Vec<Track>,
}

impl Mix {
    /// Sale de lo que se oye, y no de una suposición.
    pub fn own(&self) -> bool {
        !self.songs.is_empty()
    }

    fn at(&self) -> usize {
        usize::from(self.mood.clamp(1, 9)) - 1
    }

    pub fn name(&self) -> &'static str {
        [
            t!("Noche lenta"),
            t!("Papel y lluvia"),
            t!("Costa"),
            t!("Horizonte"),
            t!("Neón"),
            t!("Sobremesa"),
            t!("Primer café"),
            t!("Impulso"),
            t!("Enfoque"),
        ][self.at()]
    }

    pub fn query(&self) -> &'static str {
        MOODS[self.at()].query
    }

    /// De quién es, o a qué suena si es una propuesta.
    pub fn about(&self) -> String {
        if let Some((first, more)) = faces(&self.songs) {
            return if more {
                tf!("{} y más", first)
            } else {
                first.to_owned()
            };
        }
        [
            t!("Lo-fi y soul"),
            t!("Folk y acústica"),
            t!("Latina y reggae"),
            t!("Bandas sonoras"),
            t!("Electrónica"),
            t!("Jazz y blues"),
            t!("Pop e indie"),
            t!("Rock y hip-hop"),
            t!("Ambiente y piano"),
        ][self.at()]
        .to_owned()
    }
}

/// El artista que más sale, y si hay otros.
fn faces(songs: &[Track]) -> Option<(&str, bool)> {
    let mut count: Vec<(String, &str, usize)> = Vec::new();
    for song in songs.iter().filter(|s| !s.artist.is_empty()) {
        let by = words(&song.artist);
        match count.iter_mut().find(|(other, ..)| *other == by) {
            Some((.., n)) => *n += 1,
            None => count.push((by, &song.artist, 1)),
        }
    }
    let most = count.iter().map(|(.., n)| *n).max()?;
    // Entre iguales, el primero.
    let (_, name, _) = count.iter().find(|(.., n)| *n == most)?;
    Some((*name, count.len() > 1))
}

/// Cuánto pega un ánimo a una hora: 2 en la suya, 1 a menos de dos horas.
fn timely(mood: &Mood, hour: u32) -> u32 {
    let far = |(from, to): &(u32, u32)| {
        let long = (to + 24 - from) % 24;
        let past = (hour + 24 - from) % 24;
        if past < long {
            0
        } else {
            // Hasta que empiece otra vez, o desde que acabó.
            (24 - past).min(past - long + 1)
        }
    };
    match mood.hours.iter().map(far).min() {
        Some(0) => 2,
        Some(1 | 2) => 1,
        _ => 0,
    }
}

fn fits(mood: &Mood, genre: &str) -> bool {
    let genre = format!(" {genre} ");
    mood.genres
        .iter()
        .any(|g| genre.contains(&format!(" {g} ")))
}

/// Un número que cambia con el día y la canción: da variedad sin azar.
fn turn(day: u32, text: &str) -> u32 {
    text.bytes()
        .chain(day.to_le_bytes())
        .fold(0x811C_9DC5, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        })
}

/// Una canción que se oye, con lo que pesa.
struct Heard<'a> {
    track: &'a Track,
    genre: String,
    weight: u32,
}

/// Lo que se oye y lo que gusta, sin repetir ni radios. Lo reciente pesa más,
/// y lo que tiene el corazón, bastante más.
fn heard<'a>(played: &'a [Track], liked: &'a [Track]) -> Vec<Heard<'a>> {
    let mut all: Vec<Heard> = Vec::new();
    let mut place: HashMap<Key, usize> = HashMap::new();
    let recent = played.iter().enumerate().map(|(i, track)| {
        let weight = 40u32.saturating_sub(i as u32 / 5).max(10);
        (track, weight)
    });
    for (track, weight) in recent.chain(liked.iter().map(|track| (track, 30))) {
        if matches!(track.source, Source::Radio | Source::Preview) || track.title.is_empty() {
            continue;
        }
        match place.get(&key(track)) {
            Some(i) => all[*i].weight += weight,
            None => {
                place.insert(key(track), all.len());
                all.push(Heard {
                    track,
                    genre: words(&track.genre),
                    weight,
                });
            }
        }
    }
    // Una canción sin género toma el de otra del mismo artista.
    let mut by: HashMap<String, String> = HashMap::new();
    for song in all.iter().filter(|s| !s.genre.is_empty()) {
        by.entry(words(&song.track.artist))
            .or_insert_with(|| song.genre.clone());
    }
    for song in all.iter_mut().filter(|s| s.genre.is_empty()) {
        if let Some(genre) = by.get(&words(&song.track.artist)) {
            song.genre.clone_from(genre);
        }
    }
    all
}

/// Las mezclas para la hora `hour` del día `day` (vale cualquier número que
/// cambie cada día: solo da variedad). `played` va de lo último a lo primero.
pub(super) fn mixes(played: &[Track], liked: &[Track], hour: u32, day: u32) -> Vec<Mix> {
    let all = heard(played, liked);
    let whole: u32 = all.iter().map(|s| s.weight).sum::<u32>().max(1);
    let mut order: Vec<(u32, usize)> = MOODS
        .iter()
        .enumerate()
        .map(|(i, mood)| {
            let mine: u32 = all
                .iter()
                .filter(|s| fits(mood, &s.genre))
                .map(|s| s.weight)
                .sum();
            // La hora manda; lo que se oye decide entre las que pegan.
            let taste = (mine * 100 / whole).min(60);
            let shuffle = turn(day, mood.query) % 12;
            (timely(mood, hour) * 50 + taste + shuffle, i)
        })
        .collect();
    order.sort_by_key(|(score, i)| (Reverse(*score), *i));

    let mut used: HashMap<Key, u8> = HashMap::new();
    order
        .into_iter()
        .take(SHOWN)
        .map(|(_, i)| {
            let mut fit: Vec<&Heard> = all
                .iter()
                .filter(|s| fits(&MOODS[i], &s.genre))
                .filter(|s| used.get(&key(s.track)).is_none_or(|n| *n < TIMES))
                .collect();
            // Lo que más se oye primero, con un giro distinto cada día.
            fit.sort_by_key(|s| Reverse(s.weight + turn(day, &s.track.id) % 25));
            let mut each: HashMap<String, usize> = HashMap::new();
            fit.retain(|s| {
                let n = each.entry(words(&s.track.artist)).or_default();
                *n += 1;
                *n <= EACH
            });
            fit.truncate(SONGS);
            if fit.len() < ENOUGH {
                fit.clear();
            }
            for song in &fit {
                *used.entry(key(song.track)).or_default() += 1;
            }
            Mix {
                mood: i as u8 + 1,
                songs: fit.into_iter().map(|s| s.track.clone()).collect(),
            }
        })
        .collect()
}

/// Lo que se añade al final de una mezcla: lo encontrado fuera que no estaba
/// ya, sin que un artista se la quede.
pub(super) fn fill_up(have: &[Track], found: Vec<Track>) -> Vec<Track> {
    let mut each: HashMap<String, usize> = HashMap::new();
    let mut seen: Vec<Key> = have.iter().map(key).collect();
    for song in have {
        *each.entry(words(&song.artist)).or_default() += 1;
    }
    let mut out = Vec::new();
    for song in found {
        let n = each.entry(words(&song.artist)).or_default();
        let new = !matches!(song.source, Source::Radio | Source::Preview)
            && !song.title.is_empty()
            && *n < EACH
            && !seen.contains(&key(&song));
        if new && have.len() + out.len() < SONGS {
            *n += 1;
            seen.push(key(&song));
            out.push(song);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: usize, artist: &str, genre: &str) -> Track {
        Track {
            source: Source::Audius,
            id: format!("S{id}"),
            title: format!("Canción {id}"),
            artist: artist.into(),
            album: String::new(),
            dur_ms: 180_000,
            art: String::new(),
            genre: genre.into(),
            link: String::new(),
        }
    }

    /// `n` canciones de un género, dos por artista.
    fn shelf(from: usize, n: usize, genre: &str) -> Vec<Track> {
        (from..from + n)
            .map(|i| song(i, &format!("{genre} {}", i / 2), genre))
            .collect()
    }

    fn mood(mixes: &[Mix], n: u8) -> Option<&Mix> {
        mixes.iter().find(|m| m.mood == n)
    }

    #[test]
    fn without_history_they_are_proposals_and_say_so() {
        for hour in 0..24 {
            let all = mixes(&[], &[], hour, 7);
            assert_eq!(all.len(), SHOWN);
            assert!(all.iter().all(|m| !m.own()), "{hour}");
            // Dicen a qué suenan, no de quién son.
            assert!(
                all.iter()
                    .all(|m| !m.about().is_empty() && !m.name().is_empty())
            );
            let mut moods: Vec<u8> = all.iter().map(|m| m.mood).collect();
            moods.sort_unstable();
            moods.dedup();
            assert_eq!(moods.len(), SHOWN);
        }
    }

    #[test]
    fn the_hour_decides_what_comes_first() {
        for day in 0..31 {
            let first = |hour, n| -> Vec<u8> {
                let all = mixes(&[], &[], hour, day);
                all.iter().take(n).map(|m| m.mood).collect()
            };
            // De noche, noche lenta y neón; por la mañana, café.
            let night = first(23, 2);
            assert!(night.contains(&1) && night.contains(&5), "{night:?}");
            assert!(first(9, 5).contains(&7));
            assert!(first(15, 3).contains(&6));
            assert!(!first(15, 6).contains(&1) && !first(3, 3).contains(&6));
        }
    }

    #[test]
    fn a_mood_near_its_hour_still_counts() {
        let night = &MOODS[0];
        assert_eq!([21, 23, 0, 3].map(|h| timely(night, h)), [2; 4]);
        assert_eq!([4, 5, 19, 20].map(|h| timely(night, h)), [1; 4]);
        assert_eq!([6, 12, 18].map(|h| timely(night, h)), [0; 3]);
    }

    #[test]
    fn the_same_data_gives_the_same_mixes() {
        let played = [shelf(0, 30, "Lo-Fi"), shelf(50, 20, "Rock")].concat();
        let liked = shelf(100, 10, "Jazz");
        let one = mixes(&played, &liked, 22, 40);
        assert_eq!(one, mixes(&played, &liked, 22, 40));
        // Otro día, otro orden.
        let mut next = (41..50).map(|day| mixes(&played, &liked, 22, day));
        assert!(next.any(|m| m != one));
    }

    #[test]
    fn what_you_hear_makes_them_yours() {
        let all = mixes(&shelf(0, 12, "Lo-Fi"), &[], 22, 1);
        let night = mood(&all, 1).unwrap();
        assert!(night.own());
        assert_eq!(night.songs.len(), 12);
        assert!(night.about().ends_with(" y más"), "{}", night.about());
        // De lo que no se oye no se presume.
        assert!(!mood(&all, 5).unwrap().own());

        // Tres canciones no dan para una mezcla.
        let few = mixes(&shelf(0, 3, "Lo-Fi"), &[], 22, 1);
        assert!(!mood(&few, 1).unwrap().own());
    }

    #[test]
    fn genres_are_read_as_words_and_borrowed_from_the_artist() {
        let night = &MOODS[0];
        for genre in ["R&B/Soul", "Lo-Fi", "Trip-Hop", "Chillhop"] {
            assert!(fits(night, &words(genre)), "{genre}");
        }
        assert!(fits(&MOODS[7], &words("Hip-Hop/Rap")));
        assert!(fits(&MOODS[4], &words("Drum & Bass")));
        // «Popular» no es pop ni «Rocksteady» es rock.
        assert!(!fits(&MOODS[6], &words("Popular")));
        assert!(!fits(&MOODS[7], &words("Rocksteady")) && !fits(night, ""));

        let mut played = shelf(0, 3, "Jazz");
        for (i, track) in played.iter_mut().enumerate() {
            track.artist = format!("Trío {i}");
        }
        played.push(song(9, "trio 0", ""));
        let all = mixes(&played, &[], 14, 1);
        assert_eq!(mood(&all, 6).unwrap().songs.len(), 4);
    }

    #[test]
    fn radios_pieces_and_repeats_stay_out() {
        let mut played = shelf(0, 8, "Jazz");
        played.extend(shelf(0, 8, "Jazz"));
        let mut radio = song(90, "Radio", "Jazz");
        radio.source = Source::Radio;
        let mut piece = song(91, "Trozo", "Jazz");
        piece.source = Source::Preview;
        played.extend([radio, piece]);
        let all = mixes(&played, &shelf(0, 8, "Jazz"), 14, 1);
        let jazz = mood(&all, 6).unwrap();
        assert_eq!(jazz.songs.len(), 8);
        assert!(jazz.songs.iter().all(|s| s.source == Source::Audius));
    }

    #[test]
    fn nobody_takes_over_a_mix() {
        let played: Vec<Track> = (0..40).map(|i| song(i, "La Misma", "Jazz")).collect();
        let all = mixes(&played, &shelf(50, 10, "Jazz"), 14, 1);
        let jazz = mood(&all, 6).unwrap();
        let same = jazz.songs.iter().filter(|s| s.artist == "La Misma").count();
        assert_eq!(same, EACH);

        // Ni una canción sale en todas: «Piano» y «Lo-Fi» pegan en tres ánimos.
        let both = mixes(&shelf(0, 60, "Lo-Fi piano"), &[], 20, 1);
        let mut seen: HashMap<Key, u8> = HashMap::new();
        for track in both.iter().flat_map(|m| &m.songs) {
            *seen.entry(key(track)).or_default() += 1;
        }
        assert!(!seen.is_empty() && seen.values().all(|n| *n <= TIMES));
        assert!(both.iter().all(|m| m.songs.len() <= SONGS));
    }

    #[test]
    fn hearts_weigh_more_than_a_passing_listen() {
        let mut played = shelf(0, 200, "Jazz");
        for (i, track) in played.iter_mut().enumerate() {
            track.artist = format!("Trío {i}");
        }
        let last = "S199";
        let liked = vec![played[199].clone()];
        let has = |all: &[Mix]| {
            let jazz = mood(all, 6).unwrap();
            jazz.songs.iter().any(|s| s.id == last)
        };
        // Lo oído hace mucho no llega; con el corazón, tampoco pasa siempre a
        // lo de ayer, pero pesa cuatro veces más.
        assert!(!has(&mixes(&played, &[], 14, 1)));
        let all = heard(&played, &liked);
        assert_eq!((all[0].weight, all[199].weight), (40, 40));
        assert_eq!(all[198].weight, 10);
    }

    #[test]
    fn a_mix_is_named_after_who_sings_most() {
        let two = [
            song(1, "Kaia", ""),
            song(2, "Nube 9", ""),
            song(3, "nube 9", ""),
        ];
        assert_eq!(faces(&two), Some(("Nube 9", true)));
        assert_eq!(faces(&two[..1]), Some(("Kaia", false)));
        assert_eq!(faces(&[song(1, "", "")]), None);
        let own = Mix {
            mood: 6,
            songs: two.to_vec(),
        };
        assert_eq!(
            (own.name(), own.about().as_str()),
            ("Sobremesa", "Nube 9 y más")
        );
        // Un ánimo que no existe no rompe nada.
        let odd = Mix {
            mood: 0,
            songs: Vec::new(),
        };
        assert_eq!((odd.name(), odd.query()), ("Noche lenta", "lofi"));
    }

    #[test]
    fn what_is_found_completes_without_repeating() {
        let have = shelf(0, 4, "Jazz");
        let mut found = shelf(2, 4, "Jazz");
        found.extend((20..60).map(|i| song(i, "La Misma", "Jazz")));
        let mut radio = song(70, "Radio", "Jazz");
        radio.source = Source::Radio;
        found.push(radio);
        let more = fill_up(&have, found);
        let ids: Vec<&str> = more.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["S4", "S5", "S20", "S21", "S22"]);
        assert!(fill_up(&shelf(0, SONGS, "Jazz"), shelf(90, 9, "Jazz")).is_empty());
    }
}
