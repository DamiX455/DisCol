//! LilyMusic con datos inventados, sin motor ni red: para ver cada pantalla
//! en la app falsa (`DL_MOCK_MUSICA`). Los títulos y los nombres no existen.

use dl_music::proto::{
    Album, AlbumCard, AlbumKind, Artist, ArtistCard, Credit, Found, Fresh, Import, LyricHit,
    Missing, Playlist, Queue, Repeat, Role, Service, Site, Song, Source, Stats, Status, Top,
    TopTrack, Track, Version,
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};

use super::super::Phase;
use super::*;
use crate::{Lily, LilyFind, LilyFriend, LilyPrefs, LilyScore};

const SONGS: [(&str, &str, &str, &str, u64, Source); 9] = [
    (
        "Luz de luna",
        "Marea Alta",
        "Orillas",
        "Lo-fi",
        187,
        Source::Audius,
    ),
    ("Norte", "Aurora Vélez", "Mapas", "Pop", 214, Source::Audius),
    (
        "Papel y tinta",
        "Trío Olmo",
        "Tres",
        "Jazz",
        252,
        Source::Archive,
    ),
    (
        "Barcos",
        "Los del Patio",
        "Verano corto",
        "Rock",
        201,
        Source::Jamendo,
    ),
    (
        "La puerta",
        "Kaia",
        "Adentro",
        "Electrónica",
        176,
        Source::Audius,
    ),
    (
        "Hierro dulce",
        "Hierro",
        "Fragua",
        "Metal",
        268,
        Source::Archive,
    ),
    (
        "Domingo",
        "Marea Alta",
        "Orillas",
        "Lo-fi",
        143,
        Source::Local,
    ),
    (
        "Nieve en la calle",
        "Aurora Vélez",
        "Mapas",
        "Folk",
        231,
        Source::Local,
    ),
    (
        "Estación sur",
        "Kaia",
        "Adentro",
        "Electrónica",
        195,
        Source::Audius,
    ),
];
const RADIOS: [(&str, &str); 4] = [
    ("Radio Marea", "Colombia · Lo-fi"),
    ("Jazz de noche", "Francia · Jazz"),
    ("Onda Clara", "España · Clásica"),
    ("Sótano 9", "Alemania · Electrónica"),
];
const VERSES: &str = "[01:04.00]Se apagan las farolas una a una
[01:08.00]y el mar repite lo que no dijimos
[01:12.00]guardo tu voz en un papel doblado
[01:17.00]por si mañana vuelve a hacer frío
[01:22.00]
[01:25.00]Luz de luna, quédate un minuto
[01:29.50]que la ciudad aún no se despierta
[01:34.00]y yo tampoco";

const NOTES: &str = "[01:04.00]The streetlights go out one by one
[01:08.00]and the sea repeats what we never said
[01:12.00]I keep your voice in a folded paper
[01:17.00]in case tomorrow is cold again
[01:25.00]Moonlight, stay for one minute
[01:29.50]the city is not awake yet
[01:34.00]and neither am I";

fn sample(i: usize) -> Track {
    let (title, artist, album, genre, secs, source) = SONGS[i % SONGS.len()];
    Track {
        source,
        id: match source {
            Source::Local => format!("{i:032x}"),
            Source::Archive => format!("muestra_{i}/cara.mp3"),
            _ => format!("{}", 1000 + i),
        },
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        dur_ms: secs * 1000,
        art: String::new(),
        genre: genre.into(),
        link: String::new(),
    }
}

fn station(i: usize) -> Track {
    let (title, artist) = RADIOS[i % RADIOS.len()];
    Track {
        source: Source::Radio,
        id: format!("960761d5-0601-11e8-ae97-52543be04c{i:02x}"),
        title: title.into(),
        artist: artist.into(),
        album: String::new(),
        dur_ms: 0,
        genre: "Jazz".into(),
        ..sample(0)
    }
}

/// Una portada inventada: dos colores en diagonal y un disco.
fn cover(i: usize, side: u32) -> Pixels {
    const COLORS: [[[u8; 3]; 2]; 6] = [
        [[232, 118, 92], [70, 38, 120]],
        [[74, 163, 224], [24, 34, 92]],
        [[240, 196, 120], [120, 52, 60]],
        [[120, 210, 170], [18, 66, 84]],
        [[190, 120, 240], [52, 22, 90]],
        [[230, 230, 236], [60, 62, 76]],
    ];
    let [a, b] = COLORS[i % COLORS.len()];
    let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(side, side);
    let s = side as f32;
    for (n, p) in out.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((n as u32 % side) as f32 / s, (n as u32 / side) as f32 / s);
        let far = ((x - 0.62).powi(2) + (y - 0.4).powi(2)).sqrt();
        let t = if far < 0.24 { 0.12 } else { (x + y) / 2. };
        let mix = |i: usize| (f32::from(a[i]) * (1. - t) + f32::from(b[i]) * t) as u8;
        *p = Rgb8Pixel::new(mix(0), mix(1), mix(2));
    }
    Pixels::Rgb(out)
}

/// El nombre de una portada del catálogo.
fn art(i: usize) -> String {
    format!("muestra:{}", i % 6)
}

fn top(name: &str, minutes: u64) -> Top {
    Top {
        name: name.into(),
        plays: minutes as u32 / 3,
        listened_ms: minutes * 60_000,
    }
}

impl Music {
    pub(in crate::music) fn demo_art(i: usize, side: u32) -> Pixels {
        cover(i, side)
    }

    /// `mode`: isla, visita, asomo, inicio, buscar, verso, biblioteca, lista,
    /// importar, cola, sonando, ambiente, editor, letra, sonido, resumen,
    /// amigos, artista, album, buscador, cine, karaoke, puntos, pausa,
    /// conectando, falta, mini o ajustes0…ajustes5.
    pub(in crate::music) fn demo(&mut self, mode: &str) {
        let all: Vec<Track> = (0..SONGS.len()).map(sample).collect();
        // Las de las canciones y las de los álbumes del catálogo.
        let discs = (0..6).map(|i| art_of(&art(i)));
        self.pages.covers.have = all
            .iter()
            .cloned()
            .enumerate()
            .chain(discs.enumerate())
            .map(|(i, track)| {
                let pixels = cover(i, 96);
                Cover {
                    key: key(&track),
                    image: pixels.image(),
                    tint: dominant(&pixels),
                    side: 96,
                    bytes: pixels.as_bytes().len(),
                }
            })
            .collect();
        self.set_phase(Phase::Ready);
        self.index = None;
        self.queue_changed(Queue {
            tracks: all.clone(),
            index: Some(1),
            shuffle: false,
            repeat: Repeat::Off,
        });
        self.now = Some(all[1].clone());
        self.liked = true;
        self.playing = mode != "pausa";
        self.status = if mode == "conectando" {
            Status::Loading
        } else {
            Status::Playing
        };
        self.playing &= mode != "conectando";
        (self.pos_ms, self.dur_ms) = (74_000, 214_000);
        self.since = std::time::Instant::now();
        let big = cover(1, 480);
        let tint = dominant(&big);
        self.both(|g| {
            g.set_art(big.image());
            g.set_tint(tint);
        });

        let total = all.len();
        self.put(RECENT, all.clone(), total);
        self.put(
            STATIONS,
            (0..RADIOS.len()).map(station).collect(),
            RADIOS.len(),
        );
        self.put(RESULTS, all.clone(), total);
        self.put(SHELF, all.clone(), 128);
        self.put(LIST, all.clone(), 24);
        self.pages.lists = [
            ("Domingo despacio", 24, 92),
            ("Para el coche", 61, 245),
            ("Piano y lluvia", 12, 58),
            ("Estudiar", 40, 151),
        ]
        .iter()
        .enumerate()
        .map(|(i, (name, count, minutes))| Playlist {
            id: i as i64 + 1,
            name: (*name).into(),
            count: *count,
            dur_ms: minutes * 60_000,
        })
        .collect();
        self.pages.open = Some(1);
        self.show_lists();
        self.show_hits(vec![
            LyricHit {
                title: all[0].title.clone(),
                artist: all[0].artist.clone(),
                album: String::new(),
                dur_ms: 0,
                line: "Luz de luna, quédate un minuto".into(),
                track: Some(all[0].clone()),
            },
            LyricHit {
                title: "La luna en el patio".into(),
                artist: "Los del Patio".into(),
                album: String::new(),
                dur_ms: 0,
                line: String::new(),
                track: None,
            },
        ]);
        self.imported(Import {
            name: "Viaje al sur".into(),
            total: 84,
            read: 30,
            found: all[..4].to_vec(),
            missing: (0..26)
                .map(|i| Missing {
                    title: format!("Canción comercial {}", i + 1),
                    artist: "Artista conocido".into(),
                })
                .collect(),
            playlist: None,
        });
        self.pages.month = Some(this_month());
        self.show_month(&Stats {
            year: 2026,
            month: 12,
            plays: 482,
            listened_ms: 1_872 * 60_000,
            tracks: 210,
            artists: 96,
            days: 21,
            top_tracks: all
                .iter()
                .enumerate()
                .map(|(i, track)| TopTrack {
                    track: track.clone(),
                    plays: 40 - 4 * i as u32,
                    listened_ms: 1,
                })
                .collect(),
            top_artists: vec![
                top("Marea Alta", 260),
                top("Aurora Vélez", 182),
                top("Kaia", 130),
                top("Trío Olmo", 65),
            ],
            top_genres: vec![
                top("Lo-fi", 720),
                top("Rock", 480),
                top("Jazz", 300),
                top("Folk", 120),
            ],
            hours: (0..24)
                .map(|h: u64| (h * h * 37 % 61 + if h > 16 { 60 } else { 0 }) * 60_000)
                .collect(),
        });
        self.demo_friends();
        self.demo_catalog(&all);
        self.show();
        self.sample_words(VERSES, NOTES);
        self.demo_page(mode);
        self.changed();
    }

    /// Lo que contestaría el catálogo a «luna», y las páginas de Kaia.
    fn demo_catalog(&mut self, all: &[Track]) {
        let out = |list: &[(Service, bool)]| -> Vec<Site> {
            let link = |(service, exact): &(Service, bool)| Site::Outside {
                service: *service,
                url: format!("{}search/luna", service.home()),
                exact: *exact,
            };
            list.iter().map(link).collect()
        };
        let here = |i: usize, version, year| Song {
            version,
            year,
            art: art(i),
            ..Song::from(all[i].clone())
        };
        let shop = |i: usize, title: &str, artist: &str, version, sites: Vec<Site>| Song {
            title: title.into(),
            artist: artist.into(),
            year: 2023,
            dur_ms: 208_000,
            version,
            art: art(i),
            sites,
            ..Song::default()
        };
        let disc = |i: usize, title: &str, artist: &str, kind, date: &str| AlbumCard {
            title: title.into(),
            artist: artist.into(),
            kind,
            date: date.into(),
            art: art(i),
            sites: out(&[(Service::Spotify, true), (Service::Deezer, false)]),
            ..AlbumCard::default()
        };
        let person = |i: usize, name: &str, country: &str| ArtistCard {
            name: name.into(),
            country: country.into(),
            art: art(i),
            ..ArtistCard::default()
        };
        use {AlbumKind as Kind, Service as To, Version as Is};
        let everywhere = out(&To::ALL.map(|service| (service, service != To::AppleMusic)));
        let found = Found {
            songs: vec![
                here(0, Is::Original, 2024),
                Song {
                    title: "Luz de luna (en vivo)".into(),
                    note: "Teatro del Mar".into(),
                    ..here(0, Is::Live, 2025)
                },
                shop(4, "Luna llena", "Kaia", Is::Original, everywhere.clone()),
                shop(
                    2,
                    "Hijo de la luna",
                    "Trío Olmo",
                    Is::Cover,
                    out(&[(To::Spotify, false)]),
                ),
                Song {
                    title: "luna (sped up)".into(),
                    artist: "nubeluz_77".into(),
                    doubt: true,
                    ..here(6, Is::SpedUp, 0)
                },
            ],
            artists: vec![person(1, "Luna Roja", "AR"), person(0, "Marea Alta", "CO")],
            albums: vec![
                disc(3, "Luna", "Nube 9", Kind::Album, "2025"),
                disc(5, "Lunares", "Los del Patio", Kind::Ep, "2021"),
            ],
            total: 128,
            full: 34,
            ..Found::default()
        };
        let artist = Artist {
            card: person(4, "Kaia", "CO"),
            photo_by: "Ana Ruiz, CC BY-SA 4.0".into(),
            genres: vec!["electronic".into(), "synth-pop".into()],
            top: vec![
                here(4, Is::Original, 2026),
                here(8, Is::Original, 2026),
                shop(4, "Luna llena", "Kaia", Is::Original, everywhere.clone()),
            ],
            albums: vec![
                disc(4, "Adentro", "Kaia", Kind::Album, "2026-11-20"),
                disc(3, "Órbita", "Kaia", Kind::Ep, "2024"),
                disc(1, "Primer viaje", "Kaia", Kind::Single, "2022"),
            ],
            sites: everywhere,
            errors: Vec::new(),
        };
        let credit = |role, names: &[&str]| Credit {
            role,
            names: names.iter().map(|name| (*name).into()).collect(),
        };
        let album = Album {
            card: disc(4, "Adentro", "Kaia", Kind::Album, "2026-11-20"),
            label: "Marea Discos".into(),
            songs: artist.top.clone(),
            credits: vec![
                credit(Role::Writer, &["Kaia", "Nube 9"]),
                credit(Role::Producer, &["Nube 9"]),
                credit(Role::Mix, &["Aurora Vélez"]),
            ],
            ..Album::default()
        };
        let fresh = Fresh {
            week: vec![
                disc(5, "Ruido blanco", "Hierro", Kind::Album, "2026-12-22"),
                disc(
                    2,
                    "Café a las seis",
                    "Los del Patio",
                    Kind::Single,
                    "2026-12-19",
                ),
            ],
            yours: vec![disc(1, "Sur", "Aurora Vélez", Kind::Ep, "2026-12-04")],
            errors: Vec::new(),
        };
        self.demo_finder(all, found, artist, album, fresh);
    }

    fn demo_friends(&self) {
        let friend =
            |name: &str, title: &str, artist: &str, mode, can_follow, following| LilyFriend {
                name: name.into(),
                initials: name.chars().take(1).collect::<String>().into(),
                avatar: Default::default(),
                title: title.into(),
                artist: artist.into(),
                mode,
                can_follow,
                following,
            };
        let friends = vec![
            friend("Ana", "Norte", "Aurora Vélez", 1, true, true),
            friend("Beto", "Papel y tinta", "Trío Olmo", 0, true, false),
            friend("Cira", "Una canción", "En otro sitio", 0, false, false),
        ];
        let scores = [("Ana", 7), ("Beto", 4), ("Cira", 1)]
            .map(|(name, points)| LilyScore {
                name: name.into(),
                points,
            })
            .to_vec();
        self.main(|g| {
            g.set_friends(ModelRc::new(VecModel::from(friends)));
            g.set_scores(ModelRc::new(VecModel::from(scores)));
            g.set_chat_name("Ana".into());
            g.set_sharing(true);
            g.set_my_code("LILY1-muestra".into());
            g.set_match(73);
            g.set_match_note("En común: Marea Alta, Kaia, Lo-fi, Rock".into());
            g.set_game(2);
            g.set_game_left(18);
            g.set_game_note("Canción 2 de 8".into());
            g.set_query("luna".into());
        });
    }

    fn demo_page(&mut self, mode: &str) {
        let page = [
            "inicio",
            "buscar",
            "biblioteca",
            "lista",
            "importar",
            "cola",
            "sonando",
            "letra",
            "sonido",
            "resumen",
            "amigos",
            "artista",
            "album",
        ]
        .iter()
        .position(|name| *name == mode);
        match mode {
            "isla" => return,
            "visita" => {
                self.playing = false;
                self.show();
                return self.greet();
            }
            "asomo" => return self.peek_out(),
            "buscador" => return self.toggle_finder(),
            "mini" => {
                self.prefs.mini = true;
                return self.open_mini();
            }
            "cine" | "karaoke" | "puntos" => {
                self.main(|g| {
                    g.set_karaoke(mode != "cine");
                    g.set_cinema(true);
                    if mode == "puntos" {
                        g.set_points(8420);
                        g.set_stars(4);
                        g.set_best_streak(7);
                        g.set_lines_good(11);
                        g.set_lines_sung(14);
                        g.set_sing_state(2);
                    }
                });
                return self.verse(true);
            }
            "falta" => self.set_phase(Phase::Missing),
            _ => {}
        }
        if let Some(tab) = mode.strip_prefix("ajustes") {
            let tab = tab.parse().unwrap_or(0);
            if let Some(w) = self.w.upgrade() {
                w.global::<LilyPrefs>().set_tab(tab);
                w.global::<crate::Settings>().set_shown(true);
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    w.global::<crate::Settings>().invoke_go(20);
                });
            }
            return;
        }
        self.opened();
        if let Some(w) = self.w.upgrade().filter(|_| mode == "verso") {
            w.global::<LilyFind>().set_kind(5);
        }
        self.main(|g: &Lily<'_>| {
            g.set_page(match page {
                Some(page) => page as i32,
                None if mode == "verso" => 1,
                None if mode == "ambiente" => 13,
                None => 6,
            });
        });
        self.verse(true);
        if mode == "editor" {
            self.words_act("edit", 1, "");
        }
    }
}
