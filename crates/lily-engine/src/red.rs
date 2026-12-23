//! Pruebas contra los servicios de verdad, con pocas peticiones y sin abrir
//! la salida de sonido. No corren solas:
//! `cargo test -p lily-engine red:: -- --ignored --nocapture --test-threads 1`

use std::sync::Arc;
use std::time::{Duration, Instant};

use lily_proto::{Answer, Code, Source, Track};

use crate::db::Db;
use crate::deck::Input;
use crate::decode::Decoder;
use crate::net::Net;
use crate::out::Out;
use crate::sources::Sources;
use crate::{art, import, lyrics, stream};

fn sources() -> Sources {
    let net = Arc::new(Net::new(Out::new(std::io::sink())));
    Sources::new(net, Arc::new(Db::memory()), false)
}

/// Descodifica unos segundos y, si se puede, salta a la mitad.
fn listen(sources: &Sources, track: &Track) {
    let time = Instant::now();
    let mark = |what: &str| println!("  {what}: {:.2} s", time.elapsed().as_secs_f32());
    println!(
        "{:?} «{}» de «{}», {} ms",
        track.source, track.title, track.artist, track.dur_ms
    );
    let Input::Remote(remote) = sources.input(track).unwrap() else {
        panic!("no es de la red")
    };
    mark("dirección");
    let now = Box::new(|now| println!("  ahora: {now}"));
    let opened = stream::open(&sources.net, remote, now).unwrap();
    mark(&format!("conexión, {}", opened.mime));
    let live = opened.live;
    let mut decoder = Decoder::open(Box::new(opened.source), &opened.mime, true).unwrap();
    mark(&format!(
        "formato, {} Hz, {} ms",
        decoder.rate, decoder.dur_ms
    ));
    let play = |decoder: &mut Decoder, seconds| {
        let mut sound = Vec::new();
        while sound.len() < decoder.rate as usize * 2 * seconds {
            assert!(decoder.next(&mut sound).unwrap(), "terminó antes de tiempo");
        }
        assert!(sound.iter().any(|s| s.abs() > 1e-4), "solo hay silencio");
    };
    play(&mut decoder, 3);
    mark("tres segundos de sonido");
    assert_eq!(live, track.source == Source::Radio);
    if !live {
        let middle = decoder.dur_ms / 2;
        let at = decoder.seek(middle).unwrap();
        play(&mut decoder, 2);
        mark(&format!("salto a {middle} ms, cayó en {at}"));
        assert!(at.abs_diff(middle) < 3_000);
    }
}

fn try_source(source: Source, query: &str) {
    let sources = sources();
    let tracks = sources.search(source, query, 5, 0).unwrap();
    assert!(!tracks.is_empty());
    for track in &tracks[..2] {
        listen(&sources, track);
    }
    let fresh = sources.resolve(&tracks[0]).unwrap();
    assert!(fresh.iter().any(|t| t.same(&tracks[0])));
}

#[test]
#[ignore = "usa la red"]
fn audius() {
    try_source(Source::Audius, "lofi");
}

#[test]
#[ignore = "usa la red"]
fn archive() {
    try_source(Source::Archive, "jazz");
}

#[test]
#[ignore = "usa la red"]
fn radio() {
    try_source(Source::Radio, "jazz piano");
}

#[test]
#[ignore = "usa la red"]
fn jamendo_says_the_key_is_wrong() {
    let sources = sources();
    sources.set_jamendo("claveinventada").unwrap();
    let fault = sources.search(Source::Jamendo, "rock", 3, 0).unwrap_err();
    assert_eq!(fault.code, Code::Disabled, "{}", fault.message);
}

#[test]
#[ignore = "usa la red"]
fn covers_and_lyrics() {
    let sources = sources();
    let dir = std::env::temp_dir().join(format!("lily-red-{}", std::process::id()));
    let covers = art::Art::new(dir.clone());
    for source in [Source::Audius, Source::Archive] {
        let track = &sources.search(source, "piano", 2, 0).unwrap()[0];
        let path = covers.get(&sources, track).unwrap();
        println!(
            "{source:?}: {} KB",
            std::fs::metadata(path).unwrap().len() / 1024
        );
    }
    let _ = std::fs::remove_dir_all(dir);
    let song = Track {
        source: Source::Audius,
        id: "x1".into(),
        title: "Imagine".into(),
        artist: "John Lennon".into(),
        album: "Imagine".into(),
        dur_ms: 183_000,
        art: String::new(),
        genre: String::new(),
        link: String::new(),
    };
    let Answer::Lyrics { synced, plain, .. } =
        lyrics::get(&sources.net, &sources.db, &song).unwrap()
    else {
        panic!()
    };
    println!("letra: {} y {} bytes", synced.len(), plain.len());
    assert!(synced.starts_with('[') && !plain.is_empty());
    std::thread::sleep(Duration::from_millis(500));
    let Answer::LyricHits { hits } =
        lyrics::search(&sources.net, &sources.db, "here comes the sun").unwrap()
    else {
        panic!()
    };
    for hit in &hits {
        println!("  {} – {}: «{}»", hit.artist, hit.title, hit.line);
    }
    assert!(!hits.is_empty());
}

#[test]
#[ignore = "usa la red"]
fn public_lists() {
    let sources = sources();
    for url in [
        "https://www.deezer.com/en/playlist/908622995",
        "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
        "https://music.apple.com/us/playlist/todays-hits/pl.f4d106fed2bd41149aaacabb233eb5eb",
    ] {
        let read = import::read_link(&sources.net, url).unwrap();
        println!("«{}»: {} de {}", read.name, read.songs.len(), read.total);
        assert!(read.songs.len() >= 20 && read.songs.iter().all(|s| !s.artist.is_empty()));
        println!("  {} – {}", read.songs[0].artist, read.songs[0].title);
        if url.contains("deezer") {
            let few = crate::lists::Read {
                songs: read.songs.into_iter().take(8).collect(),
                ..read
            };
            let import = import::matching(&sources, few, |_, _| {});
            println!(
                "  encontradas {}, faltan {}",
                import.found.len(),
                import.missing.len()
            );
            for t in &import.found {
                println!("    {:?} {} – {}", t.source, t.artist, t.title);
            }
        }
    }
}
