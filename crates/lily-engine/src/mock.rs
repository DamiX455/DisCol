//! `--mock`: el motor entero sin red y sin sonido, con canciones inventadas,
//! para construir y probar la interfaz. La biblioteca vive en memoria.

use lily_proto::{LyricHit, Source, Track};

use crate::db::{Db, LocalFile, Lyrics};
use crate::lists::{Read, Wanted};

const SONGS: [(&str, &str, &str, &str, u64); 10] = [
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
        link: if source == Source::Local {
            String::new()
        } else {
            "https://example.com/".into()
        },
    }
}

/// Siempre hay resultados; «nada» no da ninguno.
pub fn search(source: Source, query: &str, limit: u32, page: u32) -> Vec<Track> {
    if query == "nada" || page > 2 {
        return Vec::new();
    }
    let from = (page * limit) as usize + source as usize * 2;
    (from..from + limit.min(10) as usize)
        .map(|i| track(source, i))
        .collect()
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
            track: track(Source::Local, i),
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
