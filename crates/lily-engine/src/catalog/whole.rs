//! El catálogo entero, sin red: un servidor de este equipo contesta con lo que
//! contestaron los servicios de verdad el 25 de diciembre de 2026, recortado.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lily_proto::{Album, Answer, Artist, Found, Plays, Query, Service, Song, Version, What};

use super::merge::Row;
use super::{Catalog, listen};
use crate::db::Db;
use crate::net::{Net, Wait};
use crate::sources::Sources;

const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const KARMA: &str = "9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3";

macro_rules! saved {
    ($name:literal) => {
        Say::Json(include_str!(concat!(
            "../../pruebas/catalogo/",
            $name,
            ".json"
        )))
    };
}

#[derive(Clone, Copy)]
enum Say {
    Json(&'static str),
    /// Un error, siempre.
    Down(u16),
    /// La primera vez dice que está ocupado.
    Busy(&'static str),
    /// Lo contesta, pero tarde.
    Slow(Duration, &'static str),
}

type Rules = Vec<(&'static str, Say)>;

/// Todo internet. A cada petición se le contesta con la primera regla cuyo
/// texto lleva dentro.
struct Web {
    catalog: Arc<Catalog>,
    rules: Arc<Mutex<Rules>>,
    asked: Arc<Mutex<Vec<String>>>,
}

fn usual() -> Rules {
    vec![
        ("itunes.apple.com/search", saved!("apple")),
        ("acr-lookup", saved!("nombres")),
        ("popularity/recording", saved!("oidas")),
        ("metadata/recording", saved!("datos")),
        ("metadata/artist", saved!("artista")),
        ("spotify-id-from-mbid", saved!("spotify")),
        ("ws/2/recording?query", saved!("musicbrainz")),
        ("ws/2/url?resource", saved!("enlace")),
        ("api.audius.co", saved!("audius")),
        ("archive.org", Say::Json(r#"{"response":{"docs":[]}}"#)),
        ("commons.wikimedia.org", Say::Json("{}")),
        ("open.audio", Say::Json("{}")),
    ]
}

fn reply(mut socket: TcpStream, rules: &Mutex<Rules>, asked: &Mutex<Vec<String>>) -> Option<()> {
    let mut lines = BufReader::new(socket.try_clone().ok()?);
    let (mut line, mut size) = (String::new(), 0);
    lines.read_line(&mut line).ok()?;
    let path = line.split(' ').nth(1)?.trim_start_matches('/').to_owned();
    loop {
        line.clear();
        lines.read_line(&mut line).ok()?;
        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            size = n.trim().parse().ok()?;
        }
        if line.trim().is_empty() {
            break;
        }
    }
    lines.take(size).read_to_end(&mut Vec::new()).ok()?;
    let say = {
        let mut rules = rules.lock().unwrap();
        let rule = rules.iter_mut().find(|(at, _)| path.contains(at));
        rule.map_or(Say::Down(404), |(_, say)| {
            let now = *say;
            if let Say::Busy(text) = now {
                *say = Say::Json(text);
            }
            now
        })
    };
    asked.lock().unwrap().push(path);
    let (status, text) = match say {
        Say::Json(text) => (200, text),
        Say::Down(status) => (status, ""),
        Say::Busy(_) => (503, ""),
        Say::Slow(time, text) => {
            std::thread::sleep(time);
            (200, text)
        }
    };
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        text.len()
    );
    socket.write_all(head.as_bytes()).ok()?;
    socket.write_all(text.as_bytes()).ok()
}

/// Con `changes` por delante de lo de siempre.
fn web(changes: &[(&'static str, Say)]) -> Web {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let net = Arc::new(Net::saved(listener.local_addr().unwrap().port()));
    let rules = Arc::new(Mutex::new([changes, &usual()].concat()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (all, log) = (rules.clone(), asked.clone());
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let (socket, all, log) = (socket.unwrap(), all.clone(), log.clone());
            std::thread::spawn(move || reply(socket, &all, &log));
        }
    });
    let sources = Sources::new(net, Arc::new(Db::memory()), false);
    Web {
        catalog: Arc::new(Catalog::new(Arc::new(sources))),
        rules,
        asked,
    }
}

fn words(text: &str) -> Query {
    Query {
        text: text.into(),
        ..Query::default()
    }
}

impl Web {
    /// Lo encontrado, y lo que se fue enseñando antes.
    fn find(&self, text: &str) -> (Found, Vec<Found>) {
        let told = RefCell::new(Vec::new());
        self.catalog.turn(1);
        let tell = |f| told.borrow_mut().push(f);
        let Ok(Answer::Catalog(found)) = self.catalog.search(1, words(text), &tell) else {
            panic!()
        };
        (found, told.into_inner())
    }

    fn asked(&self, what: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|path| path.contains(what)).count()
    }
}

fn down(found: &[lily_proto::Down]) -> Vec<&str> {
    let mut who: Vec<&str> = found.iter().map(|d| d.who.as_str()).collect();
    who.sort_unstable();
    who
}

#[test]
fn one_row_with_all_its_places() {
    let Say::Json(text) = saved!("musicbrainz") else {
        panic!()
    };
    // Y MusicBrainz, a la segunda.
    let web = web(&[("ws/2/recording?query", Say::Busy(text))]);
    let (found, told) = web.find("karma police");
    assert!(found.errors.is_empty(), "{:?}", found.errors);
    assert!(web.asked("ws/2/recording?query") >= 2);

    let first = &found.songs[0];
    let short = (
        first.title.as_str(),
        first.artist.as_str(),
        first.album.as_str(),
        first.year,
    );
    assert_eq!(short, ("Karma Police", "Radiohead", "OK Computer", 1997));
    assert_eq!(
        (first.version, first.plays),
        (Version::Original, Plays::Link)
    );
    assert_eq!(
        (first.id.as_str(), first.artist_id.as_str()),
        (KARMA, RADIOHEAD)
    );
    assert!(first.art.starts_with("caa:r") && first.isrc.starts_with("GB"));
    for service in Service::ALL {
        assert!(
            first.link(service).is_some_and(|(_, exact)| exact),
            "{service:?}"
        );
    }
    // Una sola fila, y las de otros dicen que son otra cosa.
    assert_eq!(
        found
            .songs
            .iter()
            .filter(|s| s.artist == "Radiohead")
            .count(),
        1
    );
    let song = |artist: &str| found.songs.iter().find(|s| s.artist == artist).unwrap();
    for artist in [
        "Pierce the Veil",
        "Vitamin String Quartet",
        "John Vanderslice",
    ] {
        assert_eq!(song(artist).version, Version::Cover, "{artist}");
    }
    assert_eq!(song("Citizen Cope").version, Version::Live);
    // Lo que alguien subió con ese nombre suena entero, pero no pasa por ella.
    let here: Vec<&Song> = found
        .songs
        .iter()
        .filter(|s| s.plays == Plays::Full)
        .collect();
    assert!(here.len() >= 3);
    for song in &here {
        assert!(!song.track().unwrap().link.is_empty());
        assert_ne!(song.artist, "Radiohead");
    }
    assert_eq!(
        found.full as usize,
        here.iter().filter(|s| !s.doubt).count()
    );
    // Con lo primero que llegó ya había algo que enseñar.
    assert!(
        told.iter()
            .any(|f| f.songs.iter().any(|s| s.artist == "Radiohead"))
    );

    // Lo mismo otra vez sale de lo guardado.
    let before = (
        web.asked("musicbrainz.org"),
        web.asked("audius"),
        web.asked("itunes"),
    );
    let (again, _) = web.find("Karma  Police");
    assert_eq!(again.songs[0], found.songs[0]);
    let after = (
        web.asked("musicbrainz.org"),
        web.asked("audius"),
        web.asked("itunes"),
    );
    assert_eq!(before, after);

    // Con los fragmentos encendidos, se dice que solo es un trozo.
    web.catalog.config(None, None, None, Some(true)).unwrap();
    let (found, _) = web.find("karma police");
    assert_eq!(found.songs[0].plays, Plays::Preview);
    assert!(found.songs[0].preview().is_some_and(|t| t.dur_ms == 30_000));
}

#[test]
fn a_shorter_name_is_the_same_song_only_if_it_lasts_the_same() {
    // Las dos se guardaron sin lo que llevan entre paréntesis.
    let web = web(&[
        (
            "acr-lookup",
            Say::Json(
                r#"[{"index":1,"artist_credit_name":"Rosalía","recording_name":"Malamente",
                     "recording_mbid":"00000000-0000-4000-8000-000000000001","artist_mbids":[]},
                    {"index":3,"artist_credit_name":"Nine Inch Nails","recording_name":"Hurt",
                     "recording_mbid":"00000000-0000-4000-8000-000000000002","artist_mbids":[]},
                    {"index":4,"artist_credit_name":"Nine Inch Nails","recording_name":"Hurt",
                     "recording_mbid":"00000000-0000-4000-8000-000000000002","artist_mbids":[]}]"#,
            ),
        ),
        (
            "metadata/recording",
            Say::Json(
                r#"{"00000000-0000-4000-8000-000000000001":{"recording":{"name":"Malamente","length":150000}},
                    "00000000-0000-4000-8000-000000000002":{"recording":{"name":"Hurt","length":373000,
                     "first_release_date":"1994-03-08"}}}"#,
            ),
        ),
    ]);
    let row = |title: &str, artist: &str, seconds: u64| {
        Row::from(Song {
            title: title.into(),
            artist: artist.into(),
            dur_ms: seconds * 1000,
            ..Song::default()
        })
    };
    let mut rows = [
        row("MALAMENTE (Cap.1: Augurio)", "ROSALÍA", 150),
        row("Hurt (Quiet)", "Nine Inch Nails", 305),
        row("Hurt", "Nine Inch Nails", 373),
    ];
    let (net, wait) = (web.catalog.net(), Wait::secs(5));
    listen::identify(net, &wait, &mut rows).unwrap();
    assert!(rows.iter().all(|r| !r.song.id.is_empty()));
    listen::details(net, &wait, &mut rows).unwrap();
    assert!(!rows[0].song.id.is_empty() && rows[1].song.id.is_empty());
    // Y los datos que no eran suyos quedan para la que sí es.
    assert_eq!(rows[2].song.year, 1994);
}

#[test]
fn the_others_answer_when_some_fall() {
    let web = web(&[
        ("musicbrainz.org", Say::Down(500)),
        ("listenbrainz.org", Say::Down(502)),
        ("archive.org", Say::Json("<html>no es lo que se esperaba")),
    ]);
    let began = Instant::now();
    let (found, _) = web.find("karma police");
    assert!(began.elapsed() < Duration::from_secs(4));
    assert_eq!(
        down(&found.errors),
        ["Internet Archive", "ListenBrainz", "MusicBrainz"]
    );
    assert_eq!(found.songs[0].artist, "Radiohead");
    assert!(found.songs.iter().any(|s| s.plays == Plays::Full));

    // Lo que quedó a medias no se guarda: cuando vuelven, sale entero.
    *web.rules.lock().unwrap() = usual();
    let (found, _) = web.find("karma police");
    assert!(found.errors.is_empty(), "{:?}", found.errors);
    assert_eq!(found.songs[0].id, KARMA);
    assert!(found.songs[0].link(Service::Spotify).unwrap().1);
}

#[test]
fn switched_off_it_asks_nobody_outside() {
    let web = web(&[]);
    web.catalog.config(Some(false), None, None, None).unwrap();
    let (found, _) = web.find("karma police");
    assert!(found.errors.is_empty() && !found.songs.is_empty());
    assert!(found.songs.iter().all(|s| s.plays == Plays::Full));
    let song = found.songs[0].clone();
    assert!(web.catalog.artist(RADIOHEAD, "Marea").is_ok());
    for refused in [
        web.catalog.artist(RADIOHEAD, ""),
        web.catalog.album("", "OK Computer", "Radiohead"),
        web.catalog.fresh(7),
    ] {
        assert_eq!(refused.unwrap_err().code, lily_proto::Code::Disabled);
    }
    web.catalog.song(song.clone());
    web.catalog.open_link(song, Service::Spotify).unwrap();
    for who in ["musicbrainz", "listenbrainz", "apple", "wikidata"] {
        assert_eq!(web.asked(who), 0, "{who}");
    }
    assert!(web.asked("audius") > 0);
}

#[test]
fn a_new_search_stops_the_old_one() {
    let late = Duration::from_secs(3);
    let web = web(&[
        ("itunes.apple.com", Say::Slow(late, "{}")),
        ("musicbrainz.org", Say::Slow(late, "{}")),
    ]);
    let search = |id: u64, text: &str| {
        let (catalog, query) = (web.catalog.clone(), words(text));
        std::thread::spawn(move || {
            let began = Instant::now();
            (catalog.search(id, query, &|_| {}), began.elapsed())
        })
    };
    // Una letra detrás de otra: por las primeras no se pregunta a nadie.
    web.catalog.turn(1);
    let first = search(1, "kar");
    std::thread::sleep(Duration::from_millis(60));
    web.catalog.turn(2);
    let second = search(2, "karma pol");
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(
        (web.asked("term=kar&"), web.asked("term=karma%20pol&")),
        (0, 1)
    );
    web.catalog.turn(3);
    for old in [first, second] {
        let (answer, took) = old.join().unwrap();
        assert!(matches!(answer, Ok(Answer::Cancelled)), "{answer:?}");
        assert!(took < Duration::from_millis(1_500), "{took:?}");
    }
}

#[test]
fn a_pasted_link_brings_its_song_first() {
    let web = web(&[]);
    let (found, _) = web.find("https://open.spotify.com/track/63OQupATfueTdZMWTxW03A?si=x");
    assert!(found.from_link);
    let first = &found.songs[0];
    assert_eq!(
        (first.id.as_str(), first.artist.as_str()),
        (KARMA, "Radiohead")
    );
    let link = first.link(Service::Spotify);
    assert_eq!(
        link,
        Some((
            "https://open.spotify.com/track/63OQupATfueTdZMWTxW03A",
            true
        ))
    );
    // Uno que no está no se inventa.
    web.rules
        .lock()
        .unwrap()
        .insert(0, ("ws/2/url", Say::Down(404)));
    let query = words("https://open.spotify.com/track/0000000000000000000000");
    let fault = web.catalog.search(1, query, &|_| {}).unwrap_err();
    assert_eq!(fault.code, lily_proto::Code::NotFound);
}

#[test]
fn an_artist_without_musicbrainz() {
    let web = web(&[("musicbrainz.org", Say::Down(500))]);
    let Ok(Answer::Artist(page)) = web.catalog.artist("", "radiohead") else {
        panic!()
    };
    let Artist {
        card,
        top,
        albums,
        errors,
        genres,
        ..
    } = page;
    assert_eq!(
        (card.id.as_str(), card.name.as_str()),
        (RADIOHEAD, "Radiohead")
    );
    assert!(genres.iter().any(|g| g == "rock"), "{genres:?}");
    assert_eq!((top[0].id.as_str(), top[0].plays), (KARMA, Plays::Link));
    assert!(
        top.iter()
            .all(|s| s.artist_id == RADIOHEAD || s.artist == "Radiohead")
    );
    // Sin su lista de discos, los de sus canciones.
    assert_eq!(albums[0].title, "OK Computer");
    assert_eq!(down(&errors), ["MusicBrainz"]);
}

const DISCS: &str = r#"{"release-groups":[
    {"id":"b1392450-e666-3926-a536-22c65f834433","title":"OK Computer","primary-type":"Album","secondary-types":[],
     "first-release-date":"1997-05-21","artist-credit":[{"name":"Radiohead","artist":{"id":"a74b1b7f-71a5-4011-9441-d0b5e4122711","name":"Radiohead"}}]},
    {"id":"6e335887-60ba-38f0-95af-fae7774336bf","title":"In Rainbows","primary-type":"Album","secondary-types":[],
     "first-release-date":"2007-10-10","artist-credit":[{"name":"Radiohead","artist":{"id":"a74b1b7f-71a5-4011-9441-d0b5e4122711","name":"Radiohead"}}]}]}"#;

#[test]
fn what_comes_late_is_there_the_next_time() {
    let late = Duration::from_millis(2_700);
    let who = r#"{"name":"Radiohead","country":"GB","genres":[],"relations":[]}"#;
    let web = web(&[
        ("ws/2/artist/", Say::Slow(late, who)),
        ("ws/2/release-group?artist=", Say::Slow(late, DISCS)),
    ]);
    let page = || match web.catalog.artist(RADIOHEAD, "Radiohead") {
        Ok(Answer::Artist(page)) => page,
        other => panic!("{other:?}"),
    };
    let began = Instant::now();
    let first = page();
    assert!(began.elapsed() < Duration::from_millis(5_300));
    assert_eq!(down(&first.errors), ["MusicBrainz"]);
    assert_eq!((first.albums.len(), first.top[0].id.as_str()), (1, KARMA));
    std::thread::sleep(Duration::from_millis(1_000));
    let second = page();
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.card.country, "GB");
    let names: Vec<&str> = second.albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(names, ["In Rainbows", "OK Computer"]);
}

#[test]
fn an_album_without_musicbrainz() {
    const FOUND: &str = r#"{"results":[
        {"wrapperType":"collection","collectionId":2,"artistName":"Radiohead","collectionName":"OK Computer OKNOTOK 1997 2017",
         "collectionViewUrl":"https://music.apple.com/us/album/x/2?uo=4","releaseDate":"2017-06-23T07:00:00Z"},
        {"wrapperType":"collection","collectionId":1097861387,"artistName":"Radiohead","collectionName":"OK Computer",
         "collectionViewUrl":"https://music.apple.com/us/album/ok-computer/1097861387?uo=4","releaseDate":"1997-05-21T07:00:00Z"}]}"#;
    const SONGS: &str = r#"{"results":[
        {"wrapperType":"collection","collectionId":1097861387,"collectionName":"OK Computer"},
        {"wrapperType":"track","trackId":1097861387001,"artistName":"Radiohead","collectionName":"OK Computer","trackName":"Airbag",
         "trackViewUrl":"https://music.apple.com/us/album/airbag/1097861387?i=1097861388&uo=4","trackTimeMillis":287880},
        {"wrapperType":"track","trackId":1097861836,"artistName":"Radiohead","collectionName":"OK Computer","trackName":"Karma Police",
         "trackViewUrl":"https://music.apple.com/us/album/karma-police/1097861387?i=1097861836&uo=4","trackTimeMillis":264067}]}"#;
    let web = web(&[
        ("musicbrainz.org", Say::Down(500)),
        ("entity=album", Say::Json(FOUND)),
        ("lookup?id=1097861387&", Say::Json(SONGS)),
    ]);
    let album = || match web.catalog.album("", "ok computer", "radiohead") {
        Ok(Answer::Album(page)) => page,
        other => panic!("{other:?}"),
    };
    let Album {
        card,
        songs,
        credits,
        errors,
        ..
    } = album();
    let short = (
        card.title.as_str(),
        card.artist.as_str(),
        card.date.as_str(),
    );
    assert_eq!(short, ("OK Computer", "Radiohead", "1997-05-21"));
    // Sin créditos, y se dice por qué.
    assert_eq!((credits.len(), down(&errors)), (0, vec!["MusicBrainz"]));
    let names: Vec<&str> = songs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(names, ["Airbag", "Karma Police"]);
    assert!(songs.iter().all(|s| s.link(Service::AppleMusic).unwrap().1));
    // Contestó con la segunda de otro artista: no vale.
    assert!(songs.iter().all(|s| s.id.is_empty()));
    let right = r#"[{"index":1,"artist_credit_name":"Radiohead","recording_name":"Karma Police",
        "recording_mbid":"9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3","artist_mbids":["a74b1b7f-71a5-4011-9441-d0b5e4122711"]}]"#;
    web.rules
        .lock()
        .unwrap()
        .insert(0, ("acr-lookup", Say::Json(right)));
    let Album { card, songs, .. } = album();
    assert_eq!(songs[1].id, KARMA);
    // Y por ella se sabe qué disco es.
    assert_eq!(
        (card.artist_id.as_str(), card.art.as_str()),
        (RADIOHEAD, "caa:r:30702389-5c67-4438-9ea0-2351c8de0f1d")
    );
    assert!(
        songs
            .iter()
            .all(|s| s.album_id == card.id && s.art == card.art)
    );
    // En la lista de álbumes, con su carátula: Apple da el orden, y
    // MusicBrainz, de una vez, cuál es cada uno.
    let mut rules = web.rules.lock().unwrap();
    rules.insert(0, ("release-group?query=%28releasegroup", Say::Json(DISCS)));
    rules.insert(1, ("release-group?query=", Say::Json("{}")));
    drop(rules);
    let query = Query {
        kind: What::Album,
        ..words("ok computer")
    };
    web.catalog.turn(1);
    let Ok(Answer::Catalog(found)) = web.catalog.search(1, query, &|_| {}) else {
        panic!()
    };
    let card = |title: &str| found.albums.iter().find(|a| a.title == title).unwrap();
    let whole = card("OK Computer");
    assert_eq!(whole.art, "caa:rg:b1392450-e666-3926-a536-22c65f834433");
    assert_eq!(whole.artist_id, RADIOHEAD);
    assert!(card("OK Computer OKNOTOK 1997 2017").art.is_empty());
    // Ni Apple ni MusicBrainz: se dice, no se queda esperando.
    web.rules
        .lock()
        .unwrap()
        .insert(0, ("itunes", Say::Down(500)));
    let began = Instant::now();
    assert!(web.catalog.album("", "Otro disco", "Radiohead").is_err());
    assert!(began.elapsed() < Duration::from_secs(3));
}
