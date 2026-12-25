//! Pruebas contra los servicios de verdad, con pocas peticiones y sin abrir
//! la salida de sonido. No corren solas:
//! `cargo test -p lily-engine red:: -- --ignored --nocapture --test-threads 1`

use std::io::Write as _;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use lily_proto::{
    Answer, Code, Found, Plays, Query, Service, Site, Song, Source, Track, Version, What,
};

use crate::catalog::Catalog;
use crate::catalog::merge::Row;
use crate::db::Db;
use crate::deck::Input;
use crate::decode::Decoder;
use crate::engine::{Engine, Options};
use crate::net::Net;
use crate::out::Out;
use crate::output::Mode;
use crate::sources::Sources;
use crate::{art, import, lyrics, stream, text, wasapi};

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
    let url = remote.url.clone();
    let opened = stream::open(&sources.net, remote, now).unwrap_or_else(|fault| {
        let rest = sources.net.rest(&url);
        panic!("{fault:?}; {url} pide {rest:?}")
    });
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
fn commons() {
    try_source(Source::Commons, "chopin nocturne");
}

#[test]
#[ignore = "usa la red"]
fn funkwhale() {
    try_source(Source::Funkwhale, "piano");
}

/// Un concierto de los que se dejan compartir.
#[test]
#[ignore = "usa la red"]
fn concert() {
    try_source(Source::Archive, "grateful dead scarlet begonias");
}

#[test]
#[ignore = "usa la red"]
fn fragment() {
    let sources = Arc::new(sources());
    let catalog = Arc::new(Catalog::new(sources.clone()));
    catalog.config(None, None, None, Some(true)).unwrap();
    let found = find(&catalog, words("karma police"));
    listen(&sources, found.songs[0].preview().unwrap());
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

fn catalog() -> Arc<Catalog> {
    Arc::new(Catalog::new(Arc::new(sources())))
}

fn show(song: &Song) {
    let sites: Vec<String> = song
        .sites
        .iter()
        .map(|site| match site {
            Site::Here { track, rights } => {
                format!("{}[{}]", track.source.name(), rights.license)
            }
            Site::Preview { .. } => "fragmento".into(),
            Site::Outside { service, exact, .. } => {
                format!("{service:?}{}", if *exact { "" } else { "?" })
            }
        })
        .collect();
    println!(
        "  {:?}{} «{}» de «{}» · {} · {} · {:?} {} · {} s · {} · {}",
        song.plays,
        if song.doubt { " (dudosa)" } else { "" },
        song.title,
        song.artist,
        song.album,
        song.year,
        song.version,
        song.note,
        song.dur_ms / 1000,
        if song.art.is_empty() {
            "sin carátula"
        } else {
            &song.art
        },
        sites.join(" ")
    );
}

/// Busca y cuenta cuándo llegó cada cosa.
fn find(catalog: &Arc<Catalog>, query: Query) -> Found {
    let time = Instant::now();
    println!("\n== «{}» {:?}", query.text, query.kind);
    let news = |f: Found| {
        let first = f
            .songs
            .first()
            .map(|s| format!("{} – {}", s.artist, s.title));
        println!(
            "  a los {:.1} s: {} canciones; {}",
            time.elapsed().as_secs_f32(),
            f.total,
            first.unwrap_or_default()
        );
    };
    catalog.turn(1);
    let found = match catalog.search(1, query, &news) {
        Ok(Answer::Catalog(found)) => found,
        // Un servicio caído no es culpa del motor: se dice y se sigue.
        other => {
            println!("  sin respuesta: {other:?}");
            return Found::default();
        }
    };
    let here = |s: &Song| s.plays == Plays::Full && !s.doubt;
    println!(
        "  final a los {:.1} s: {} ({} enteras, la primera en el puesto {:?}; {} sin el dato), artistas {:?}, álbumes {:?}",
        time.elapsed().as_secs_f32(),
        found.total,
        found.full,
        found.songs.iter().position(here).map(|i| i + 1),
        found.unknown,
        found.artists.iter().map(|a| &a.name).collect::<Vec<_>>(),
        found.albums.iter().map(|a| &a.title).collect::<Vec<_>>(),
    );
    for down in &found.errors {
        println!("  no contestó {}: {}", down.who, down.fault.message);
    }
    found
}

fn words(text: &str) -> Query {
    Query {
        text: text.into(),
        ..Query::default()
    }
}

#[test]
#[ignore = "usa la red"]
fn catalog_searches() {
    let catalog = catalog();
    let list = std::env::var("BUSCAR").unwrap_or_else(|_| {
        "karma police|hello|karma pol|despacito|la cancion del pirata|gymnopedie|disarm live".into()
    });
    for text in list.split('|') {
        let found = find(&catalog, words(text));
        found.songs.iter().take(12).for_each(show);
        assert!(!found.songs.is_empty());
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Cuántas de una lista de canciones muy conocidas están, y cómo suenan.
/// `LISTA`: líneas «grupo|artista|título». `SALIDA`: una tabla que se va
/// completando, para poder seguir donde se quedó.
#[test]
#[ignore = "usa la red"]
fn coverage() {
    let (list, table) = (
        std::env::var("LISTA").unwrap(),
        std::env::var("SALIDA").unwrap(),
    );
    let list = std::fs::read_to_string(list).unwrap();
    let done = std::fs::read_to_string(&table).unwrap_or_default();
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&table)
        .unwrap();
    let catalog = catalog();
    // Solo para contarlos: de inicio están apagados.
    catalog.config(None, None, None, Some(true)).unwrap();
    let (time, mut id) = (Instant::now(), 0);
    for line in list
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let parts: Vec<&str> = line.split('|').collect();
        let [group, artist, title] = parts[..] else {
            panic!("{line}")
        };
        let start = format!("{group}\t{artist}\t{title}\t");
        if done.contains(&start) {
            continue;
        }
        if time.elapsed() > Duration::from_secs(530) {
            println!("sigue en otra tanda");
            break;
        }
        id += 1;
        catalog.turn(id);
        let query = Query {
            limit: 50,
            ..words(&format!("{title} {artist}"))
        };
        let began = Instant::now();
        let Answer::Catalog(found) = catalog.search(id, query, &|_| {}).unwrap() else {
            panic!()
        };
        let took = began.elapsed().as_secs_f32();
        let song = |title: &str, artist: &str| {
            Row::from(Song {
                title: title.into(),
                artist: artist.into(),
                ..Song::default()
            })
        };
        let want = song(title, artist);
        // La misma canción, y si además la canta el mismo.
        let same = |s: &Song| {
            let row = song(&s.title, &s.artist);
            let by = row.by == want.by || text::contains(&text::fold(&s.artist), &want.by);
            (row.named(&want.name) || want.named(&row.name)).then_some(by)
        };
        let original =
            |s: &Song| same(s) == Some(true) && s.version == Version::Original && !s.doubt;
        let at = found.songs.iter().position(original);
        let how = at
            .map(|i| format!("{:?}", found.songs[i].plays))
            .unwrap_or("no está".into());
        let count = |good: &dyn Fn(&Song) -> bool| {
            found
                .songs
                .iter()
                .filter(|s| s.plays == Plays::Full && good(s))
                .count()
        };
        let here: Vec<String> = found
            .songs
            .iter()
            .filter(|s| s.plays == Plays::Full && same(s).is_some())
            .filter_map(|s| {
                let from = s.track()?;
                Some(format!(
                    "{:?}{} {} – {} [{}:{}]",
                    s.version,
                    if s.doubt { " dudosa" } else { "" },
                    from.artist,
                    from.title,
                    from.source.name(),
                    from.id
                ))
            })
            .collect();
        let exact = at.is_some_and(|i| found.songs[i].link(Service::Spotify).is_some_and(|l| l.1));
        let down: Vec<&str> = found.errors.iter().map(|d| d.who.as_str()).collect();
        // Puesto · cómo suena · otras versiones suyas enteras · de otros ·
        // dudosas · enlace exacto · segundos · quién falló · las que suenan.
        // Diez peticiones por minuto a Wikimedia.
        std::thread::sleep(Duration::from_secs(8).saturating_sub(began.elapsed()));
        writeln!(
            out,
            "{start}{}\t{how}\t{}\t{}\t{}\t{exact}\t{took:.1}\t{}\t{}",
            at.map_or(0, |i| i + 1),
            count(&|s| same(s) == Some(true) && !s.doubt && s.version != Version::Original),
            count(&|s| same(s) == Some(false) && !s.doubt),
            count(&|s| same(s).is_some() && s.doubt),
            down.join(","),
            here.join(" ; ")
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Lo que ocupa el motor entero, con todo a la vez y sin abrir la salida de
/// sonido. Cuenta también lo poco que pone el programa de pruebas.
#[test]
#[ignore = "usa la red"]
fn memory() {
    struct Lines(mpsc::Sender<Vec<u8>>);
    impl std::io::Write for Lines {
        fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.send(line.to_vec());
            Ok(line.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mb = |kb: u32| kb as f32 / 1024.;
    println!("sin motor: {:.1} MB", mb(wasapi::memory().0));
    let most = Arc::new(AtomicU32::new(0));
    let peak = most.clone();
    std::thread::spawn(move || {
        loop {
            peak.fetch_max(wasapi::memory().0, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(15));
        }
    });
    let data = std::env::temp_dir().join(format!("lily-ram-{}", std::process::id()));
    std::fs::create_dir_all(&data).unwrap();
    let options = Options {
        data: Some(data.clone()),
        mode: Mode::Null,
        mock: false,
        record: None,
    };
    let (tx, lines) = mpsc::channel();
    let engine = Engine::start(options, Out::new(Lines(tx))).unwrap();
    let mark = |what: &str| {
        let most = most.swap(0, Ordering::Relaxed);
        println!(
            "{what}: {:.1} MB ahora, {:.1} de pico",
            mb(wasapi::memory().0),
            mb(most)
        );
    };
    let id = std::cell::Cell::new(0);
    let send = |cmd: &str| {
        id.set(id.get() + 1);
        assert!(engine.line(format!("{{\"id\":{},{cmd}}}", id.get()).as_bytes()));
        id.get()
    };
    // Espera la respuesta de una orden y la da entera.
    let wait = |id: u64| loop {
        let line = lines
            .recv_timeout(Duration::from_secs(40))
            .expect("no contestó");
        let line: serde_json::Value = serde_json::from_slice(&line).unwrap();
        if line["id"] == id {
            if !line["error"].is_null() {
                println!("  {}", line["error"]);
            }
            return line;
        }
    };
    std::thread::sleep(Duration::from_secs(1));
    mark("en reposo");
    let search = |text: &str| {
        wait(send(&format!(
            "\"cmd\":\"catalog.search\",\"query\":\"{text}\""
        )))
    };
    for text in [
        "karma police",
        "despacito",
        "hello",
        "gymnopedie",
        "karol g",
        "bohemian rhapsody",
    ] {
        search(text);
    }
    mark("tras seis búsquedas");
    wait(send(
        r#""cmd":"catalog.artist","artist":"a74b1b7f-71a5-4011-9441-d0b5e4122711","name":"Radiohead""#,
    ));
    mark("página de artista");
    wait(send(
        r#""cmd":"catalog.album","title":"OK Computer","artist":"Radiohead""#,
    ));
    mark("página de álbum");
    wait(send(r#""cmd":"catalog.fresh","days":7"#));
    mark("novedades");
    // Una canción entera sonando, y a la vez se busca.
    let found = search("lofi beats");
    let songs = found["ok"]["songs"].as_array().unwrap();
    let here = songs.iter().filter(|s| s["plays"] == "full");
    let track = here
        .flat_map(|s| s["sites"].as_array().unwrap())
        .find(|s| s["track"]["source"] == "audius")
        .map(|s| s["track"].to_string());
    wait(send(&format!(
        "\"cmd\":\"play\",\"track\":{}",
        track.unwrap()
    )));
    std::thread::sleep(Duration::from_secs(12));
    mark("sonando");
    search("la cancion del pirata");
    mark("sonando y buscando");
    wait(send(r#""cmd":"stop""#));
    std::thread::sleep(Duration::from_secs(50));
    mark("parado, a los 50 s");
    engine.quit();
    let _ = std::fs::remove_dir_all(data);
}

#[test]
#[ignore = "usa la red"]
fn catalog_pages() {
    let catalog = catalog();
    let time = Instant::now();
    let mark = |what: &str| println!("\n== {what}: {:.1} s", time.elapsed().as_secs_f32());
    let Answer::Artist(artist) = catalog
        .artist("a74b1b7f-71a5-4011-9441-d0b5e4122711", "Radiohead")
        .unwrap()
    else {
        panic!()
    };
    mark("artista por su identificador");
    println!(
        "{:?} foto de «{}»; géneros {:?}; errores {:?}",
        artist.card, artist.photo_by, artist.genres, artist.errors
    );
    artist.top.iter().take(5).for_each(show);
    for a in artist.albums.iter().take(8) {
        println!("  {} {:?} «{}» {}", a.date, a.kind, a.title, a.art);
    }
    let Answer::Artist(artist) = catalog.artist("", "Karol G").unwrap() else {
        panic!()
    };
    mark("artista por su nombre");
    println!("{:?}; errores {:?}", artist.card, artist.errors);
    artist.top.iter().take(3).for_each(show);

    let Answer::Album(album) = catalog.album("", "OK Computer", "Radiohead").unwrap() else {
        panic!()
    };
    mark("álbum");
    println!("{:?} · {} · {:?}", album.card, album.label, album.genres);
    album.songs.iter().take(4).for_each(show);
    for c in &album.credits {
        println!("  {:?}: {}", c.role, c.names.join(", "));
    }
    let Answer::Fresh(fresh) = catalog.fresh(7).unwrap() else {
        panic!()
    };
    mark("novedades");
    println!(
        "{} de la semana; errores {:?}",
        fresh.week.len(),
        fresh.errors
    );
    for a in fresh.week.iter().take(6) {
        println!(
            "  {} {:?} «{}» de «{}» {}",
            a.date, a.kind, a.title, a.artist, a.art
        );
    }
    for link in [
        "https://open.spotify.com/track/63OQupATfueTdZMWTxW03A?si=x",
        "https://music.apple.com/us/album/karma-police/1097861387?i=1097861834",
        "https://open.spotify.com/artist/4Z8W4fKeB5YxbusRsdQVPb",
    ] {
        let found = find(&catalog, words(link));
        println!("  de un enlace: {}", found.from_link);
        found.songs.iter().take(2).for_each(show);
    }
    for kind in [What::Artist, What::Album, What::List] {
        let query = Query {
            kind,
            ..words("radiohead")
        };
        let found = find(&catalog, query);
        for a in found.artists.iter().take(4) {
            println!("  {a:?}");
        }
        for a in found.albums.iter().take(4) {
            println!("  {a:?}");
        }
        for a in found.lists.iter().take(4) {
            println!("  {a:?}");
        }
    }
    let song = Song {
        title: "Karma Police".into(),
        artist: "Radiohead".into(),
        ..Song::default()
    };
    for service in Service::ALL {
        let link = catalog.open_link(song.clone(), service).unwrap();
        println!("  {link:?}");
    }
    show(&catalog.song(song));
    let covers =
        art::Art::new(std::env::temp_dir().join(format!("lily-red-{}", std::process::id())));
    let net = Net::new(Out::new(std::io::sink()));
    for key in [&artist.card.art, &album.card.art] {
        if key.is_empty() {
            println!("  sin carátula");
            continue;
        }
        let path = covers.of(&net, key, false).unwrap();
        println!(
            "  {key}: {} KB",
            std::fs::metadata(path).unwrap().len() / 1024
        );
    }
    mark("todo");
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
