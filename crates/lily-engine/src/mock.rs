//! `--mock`: el motor entero sin red y sin sonido, con canciones inventadas,
//! para construir y probar la interfaz. La biblioteca vive en memoria.

use lily_proto::{
    Album, AlbumCard, AlbumKind, Artist, ArtistCard, Credit, Found, Fresh, ListCard, LyricHit,
    PEAKS, Rights, Role, Service, Site, Song, Source, Track, What,
};

use crate::catalog::links::{self, Kind};
use crate::catalog::merge::{Ask, Row};
use crate::catalog::{Haul, Lane};
use crate::db::{Db, LocalFile, Lyrics};
use crate::lists::{Read, Wanted};
use crate::sources::Hit;
use crate::text::fold;

type Line = (&'static str, &'static str, &'static str, &'static str, u64);

const SONGS: [Line; 10] = [
    ("Luz de neón", "Marea Alta", "Ciudad", "Electrónica", 214),
    ("Café con lluvia", "Nube Lenta", "Tardes", "Lo-fi", 142),
    ("Paper Moons", "The Hollow Pines", "Northbound", "Folk", 251),
    ("Cumbia del patio", "Los del Cerro", "Fiesta", "Cumbia", 198),
    ("Sin señal", "Marea Alta", "Ciudad", "Electrónica", 187),
    (
        "Preludio de invierno",
        "Clara Ibáñez",
        "Estudios",
        "Clásica",
        305,
    ),
    ("Ruido blanco", "Kilómetro Cero", "Garaje", "Rock", 226),
    (
        "Un título larguísimo que no cabe en la tarjeta y hay que recortar con cuidado",
        "Nombre De Grupo Interminable Y Sus Amigos",
        "",
        "Pop",
        263,
    ),
    ("夜のドライブ", "Hoshi", "Tokyo", "City pop", 238),
    ("Domingo", "Nube Lenta", "Tardes", "Lo-fi", 95),
];

const LETRA: &str = "[00:02.00]Se enciende la ciudad\n[00:06.00]con luz de neón\n[00:10.00]y nadie ve pasar\n\
[00:14.00]a mi corazón\n[00:20.00]\n[00:24.00]Vuelve a sonar\n[00:28.00]la misma canción\n[00:32.00]que no sé olvidar";

fn track(source: Source, i: usize) -> Track {
    let (title, artist, album, genre, seconds) = SONGS[i % SONGS.len()];
    let radio = source == Source::Radio;
    let id = match source {
        Source::Archive => format!("discol-prueba/{i:02}.mp3"),
        Source::Radio => format!("00000000-0000-4000-8000-{i:012}"),
        Source::Local => format!("{i:032x}"),
        Source::Jamendo => format!("{}", 1000 + i),
        Source::Audius => format!("prueba{i}"),
        Source::Ccmixter => format!("{}", 2000 + i),
        Source::Commons => format!("{}", 3000 + i),
        Source::Funkwhale => format!("{}", 4000 + i),
        Source::Preview => format!("{}", 5000 + i),
    };
    Track {
        source,
        id,
        title: if radio {
            format!("Radio {genre}")
        } else {
            title.into()
        },
        artist: if radio {
            "Colombia".into()
        } else {
            artist.into()
        },
        album: if radio { String::new() } else { album.into() },
        dur_ms: if radio { 0 } else { seconds * 1000 },
        art: String::new(),
        genre: genre.into(),
        link: match source {
            Source::Local => String::new(),
            Source::Preview => format!("{}us/song/{}", Service::AppleMusic.home(), 5000 + i),
            _ => "https://example.com/".into(),
        },
    }
}

/// Con su licencia, que en las de prueba es siempre la misma.
pub fn hit(track: Track) -> Hit {
    let free = !matches!(track.source, Source::Local | Source::Radio);
    let rights = Rights {
        license: "CC BY 4.0".into(),
        url: "https://creativecommons.org/licenses/by/4.0/".into(),
        by: track.artist.clone(),
    };
    Hit {
        rights: if free { rights } else { Rights::default() },
        ..Hit::from(track)
    }
}

/// Siempre hay resultados; «nada» no da ninguno.
pub fn search(source: Source, query: &str, limit: u32, page: u32) -> Vec<Hit> {
    if query == "nada" || page > 2 {
        return Vec::new();
    }
    let from = (page * limit) as usize + source as usize * 2;
    (from..from + limit.min(10) as usize)
        .map(|i| hit(track(source, i)))
        .collect()
}

// ---- El catálogo

/// Un identificador inventado, siempre el mismo.
fn id(kind: u32, i: usize) -> String {
    format!("{kind:08x}-0000-4000-8000-{i:012x}")
}

/// La primera que comparte con `i` su artista o su disco.
fn first(i: usize, part: impl Fn(&Line) -> &'static str) -> usize {
    let wanted = part(&SONGS[i]);
    SONGS.iter().position(|s| part(s) == wanted).unwrap_or(i)
}

fn exact(service: Service, path: &str) -> Site {
    Site::Outside {
        service,
        url: format!("{}{path}", service.home()),
        exact: true,
    }
}

/// Una canción comercial: aquí no suena.
fn sold(i: usize) -> Song {
    let i = i % SONGS.len();
    let (title, artist, album, genre, seconds) = SONGS[i];
    let mut sites = Vec::new();
    if i.is_multiple_of(2) {
        sites.push(exact(Service::Spotify, &format!("track/{i:022}")));
    }
    // Dos con fragmento, si están encendidos.
    if (6..8).contains(&i) {
        sites.push(Site::Preview {
            track: Track {
                dur_ms: 30_000,
                ..track(Source::Preview, i)
            },
        });
    }
    Song {
        id: id(1, i),
        title: title.into(),
        artist: artist.into(),
        artist_id: id(2, first(i, |s| s.1)),
        album: album.into(),
        album_id: if album.is_empty() {
            String::new()
        } else {
            id(3, first(i, |s| s.2))
        },
        year: 1990 + 4 * i as u16,
        dur_ms: seconds * 1000,
        genre: genre.into(),
        isrc: format!("XXMCK26{i:05}"),
        sites,
        ..Song::default()
    }
}

/// De todo un poco, se busque lo que se busque: comerciales, una de ellas que
/// también suena aquí, un remix, un directo, la versión de otro y una sin
/// verificar.
pub fn haul(lane: Lane, ask: &Ask) -> Haul {
    let mut haul = Haul::default();
    let kind = ask.query.kind;
    if ask.text == "nada" {
        return haul;
    }
    match (lane, kind) {
        (Lane::Free(Source::Audius), What::List) => {
            haul.lists = ["Para la lluvia", "De noche", "Correr"]
                .iter()
                .enumerate()
                .map(|(i, name)| ListCard {
                    source: Source::Audius,
                    id: format!("lista{i}"),
                    name: (*name).into(),
                    owner: "Nube Lenta".into(),
                    count: 10,
                })
                .collect();
        }
        (Lane::Free(source), _) => {
            let mut hit = hit(track(source, 0));
            // Así pasa el filtro de lo buscado, sea lo que sea.
            hit.track.album.clone_from(&ask.text);
            let song = |i: usize, title: &str, artist: &str| {
                let (name, by, .., seconds) = SONGS[i];
                let mut hit = hit.clone();
                hit.track.id = track(source, i).id;
                hit.track.title = format!("{name}{title}");
                hit.track.artist = if artist.is_empty() { by } else { artist }.into();
                hit.track.dur_ms = seconds * 1000;
                hit.rights.by.clone_from(&hit.track.artist);
                hit
            };
            let hits = match source {
                Source::Audius => vec![song(0, "", ""), song(4, " (Remix de prueba)", "")],
                Source::Archive => vec![song(2, " (Live)", "")],
                Source::Funkwhale => vec![Hit {
                    sure: false,
                    ..song(6, "", "")
                }],
                Source::Commons => vec![song(9, "", ""), song(5, "", "Dúo del Norte")],
                _ => Vec::new(),
            };
            haul.rows = hits.into_iter().map(Row::from).collect();
        }
        (_, What::Artist) => {
            let cards = (0..SONGS.len()).filter(|i| first(*i, |s| s.1) == *i);
            haul.artists = cards.map(|i| (1. - i as f32 * 0.05, person(i))).collect();
        }
        (_, What::Album) => {
            haul.albums = (0..6).map(|i| (1. - i as f32 * 0.05, record(i))).collect();
        }
        _ => {
            let rows = (0..SONGS.len()).map(|i| Row {
                rank: 1 + i as u32,
                listens: 1_000_000 >> i,
                ..Row::from(sold(i))
            });
            haul.rows = rows.collect();
        }
    }
    haul
}

fn person(i: usize) -> ArtistCard {
    ArtistCard {
        id: id(2, i),
        name: SONGS[i].1.into(),
        note: if i == 0 { "grupo de prueba" } else { "" }.into(),
        country: "CO".into(),
        art: String::new(),
    }
}

/// Un disco inventado, cada uno de una clase y de una fecha.
fn record(i: usize) -> AlbumCard {
    const KINDS: [AlbumKind; 6] = [
        AlbumKind::Album,
        AlbumKind::Single,
        AlbumKind::Ep,
        AlbumKind::Live,
        AlbumKind::Compilation,
        AlbumKind::Remix,
    ];
    let song = sold(i);
    AlbumCard {
        id: id(3, i % SONGS.len()),
        title: if song.album.is_empty() {
            song.title
        } else {
            song.album
        },
        artist: song.artist,
        artist_id: song.artist_id,
        kind: KINDS[i % KINDS.len()],
        date: format!("20{:02}-0{}-15", 26 - i, 1 + i % 9),
        ..AlbumCard::default()
    }
}

/// Un enlace pegado.
pub fn linked(kind: Kind) -> Found {
    let mut found = Found {
        total: 1,
        from_link: true,
        ..Found::default()
    };
    match kind {
        Kind::Artist => found.artists = vec![person(0)],
        Kind::Album => found.albums = vec![record(0)],
        _ => found.songs = vec![sold(0)],
    }
    found
}

/// Lo que falta de una canción: en qué más sitios está.
pub fn complete(song: &mut Song) {
    let name = fold(&song.title);
    if let Some(i) = SONGS.iter().position(|s| fold(s.0) == name) {
        for site in [
            exact(Service::YoutubeMusic, &format!("watch?v=prueba{i:05}")),
            exact(Service::Deezer, &format!("track/{i}")),
        ] {
            links::add(&mut song.sites, site);
        }
    }
}

/// La página de un artista: todas las canciones de prueba, como si fueran suyas.
pub fn artist(name: &str) -> Artist {
    let known = |s: &Line| fold(s.1) == fold(name);
    let i = SONGS.iter().position(known).unwrap_or(0);
    let card = person(i);
    let mut top = Vec::from_iter((0..SONGS.len()).map(|n| Song {
        artist: card.name.clone(),
        artist_id: card.id.clone(),
        ..sold(n)
    }));
    for n in [1, 4] {
        let site = Site::Here {
            track: track(Source::Audius, n),
            rights: hit(track(Source::Audius, n)).rights,
        };
        links::add(&mut top[n].sites, site);
    }
    Artist {
        photo_by: "Fotógrafa de Prueba · CC BY-SA 4.0".into(),
        genres: vec![SONGS[i].3.into(), "Indie".into()],
        top,
        albums: (0..6)
            .map(|n| AlbumCard {
                artist: card.name.clone(),
                artist_id: card.id.clone(),
                ..record(n)
            })
            .collect(),
        card,
        ..Artist::default()
    }
}

pub fn album(title: &str) -> Album {
    let known = |s: &Line| fold(s.2) == fold(title);
    let i = SONGS.iter().position(known).unwrap_or(0);
    let card = AlbumCard {
        kind: AlbumKind::Album,
        ..record(i)
    };
    let credit = |role, names: &[&str]| Credit {
        role,
        names: names.iter().map(|n| (*n).into()).collect(),
    };
    Album {
        label: "Discos de Prueba".into(),
        genres: vec![SONGS[i].3.into()],
        songs: (0..SONGS.len())
            .map(|n| Song {
                artist: card.artist.clone(),
                album: card.title.clone(),
                album_id: card.id.clone(),
                ..sold(n)
            })
            .collect(),
        credits: vec![
            credit(Role::Writer, &["Ana Prueba", "Luis Ejemplo"]),
            credit(Role::Producer, &["Eva Muestra"]),
            credit(Role::Mix, &["Eva Muestra"]),
        ],
        errors: Vec::new(),
        card,
    }
}

pub fn fresh() -> Fresh {
    Fresh {
        week: (0..9).map(record).collect(),
        yours: (0..3).map(record).collect(),
        errors: Vec::new(),
    }
}

/// Una onda inventada, distinta para cada canción y siempre la misma: solo la
/// ve quien prueba la interfaz.
pub fn wave(track: &Track) -> Vec<u8> {
    let seed = track.id.bytes().fold(7., |s, b| s * 1.3 + f32::from(b)) % 50.;
    let level = |i: usize| {
        let x = i as f32 / PEAKS as f32;
        let slow = (x * 9. + seed).sin() * 0.25 + 0.65;
        let fast = (x * 131. + seed * 3.).sin() * (x * 57.).cos();
        ((slow + fast * 0.2) * (x * 20.).min(1.) * 255.).clamp(4., 255.) as u8
    };
    (0..PEAKS).map(level).collect()
}

/// Un poco de todo: historial de este mes, favoritas, una carpeta con música
/// y dos listas, una con repetidas.
pub fn library() -> Db {
    let db = Db::memory();
    let songs: Vec<Track> = (0..SONGS.len()).map(|i| track(Source::Audius, i)).collect();
    let now = crate::db::unix();
    for (i, song) in songs.iter().cycle().take(40).enumerate() {
        let _ = db.add_play(song, now - i as i64 * 5_000, song.dur_ms);
    }
    for song in &songs[..4] {
        let _ = db.favorite(song, true);
    }
    let files: Vec<LocalFile> = (0..SONGS.len())
        .map(|i| LocalFile {
            hit: track(Source::Local, i).into(),
            path: format!("C:\\Música\\{i:02}.mp3").into(),
            modified: 0,
        })
        .collect();
    if let Ok(folder) = db.add_folder("C:\\Música") {
        let _ = db.save_local(folder, &files);
    }
    let _ = db.create_playlist("Para conducir", &songs);
    let repeated: Vec<Track> = [0, 1, 2, 0, 3, 1]
        .into_iter()
        .map(|i| {
            track(
                if i == 1 {
                    Source::Jamendo
                } else {
                    Source::Audius
                },
                i,
            )
        })
        .collect();
    let _ = db.create_playlist("Con repetidas", &repeated);
    let _ = db.save_lyrics(&songs[0], &lyrics());
    db
}

pub fn lyrics() -> Lyrics {
    let plain = LETRA
        .lines()
        .filter_map(|l| l.split_once(']'))
        .map(|(_, t)| t)
        .collect::<Vec<_>>()
        .join("\n");
    Lyrics {
        synced: LETRA.into(),
        plain,
        instrumental: false,
    }
}

pub fn lyric_hits() -> Vec<LyricHit> {
    let song = track(Source::Audius, 0);
    vec![LyricHit {
        title: song.title.clone(),
        artist: song.artist.clone(),
        album: song.album.clone(),
        dur_ms: song.dur_ms,
        line: "con luz de neón".into(),
        track: Some(song),
    }]
}

pub fn list() -> Read {
    let song = |title: &str, artist: &str| Wanted {
        title: title.into(),
        artist: artist.into(),
        ..Default::default()
    };
    let mut songs: Vec<Wanted> = SONGS.iter().map(|s| song(s.0, s.1)).collect();
    songs.push(song("Esta no está", "En Ninguna Fuente"));
    Read {
        name: "Lista de prueba".into(),
        total: 15,
        songs,
    }
}
