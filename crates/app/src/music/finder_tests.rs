//! El buscador, las páginas de artista y de álbum, Inicio y lo que suena, con
//! un motor que contesta a medias, tarde o nunca. Sin ventana.

use dl_music::proto::{Event, Fresh, Message, Order, Reply, Rights, Status, Version};

use super::super::Mode;
use super::super::flow_tests::{
    WENT, event, heard, only, queue, ready, refuse, reply, song, songs_of, sounds, tracks,
};
use super::*;

fn mbid(n: u32) -> String {
    format!("{n:08x}-1111-4222-8333-444444444444")
}

/// La conoce el catálogo, y aquí no suena.
fn known(n: u32, title: &str) -> Song {
    Song {
        id: mbid(n),
        title: title.into(),
        artist: "Marea".into(),
        ..Song::default()
    }
}

/// De una fuente libre: suena entera.
fn free(id: &str) -> Song {
    Song::from(song(id))
}

fn found(songs: Vec<Song>) -> Found {
    Found {
        total: songs.len() as u32,
        songs,
        ..Found::default()
    }
}

fn is_search(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::CatalogSearch(_))
}

/// La búsqueda que se acaba de pedir, y su número.
fn asked(orders: &[Order]) -> (u64, Query) {
    let id = only(orders, is_search);
    let query = orders.iter().find_map(|o| match &o.cmd {
        Cmd::CatalogSearch(query) => Some(query.clone()),
        _ => None,
    });
    (id, query.unwrap())
}

fn hunt(m: &mut Music, text: &str) -> u64 {
    m.act("find", 0, text);
    let (id, query) = asked(&heard());
    assert_eq!(query.text, text);
    id
}

/// Lo que ya se sabe de una búsqueda que sigue en marcha.
fn some(m: &mut Music, search: u64, found: Found) {
    let partial = Event::Results {
        search,
        source: None,
        tracks: Vec::new(),
        found: Some(Box::new(found)),
    };
    event(m, partial);
}

fn all(m: &mut Music, search: u64, songs: Vec<Song>) {
    reply(m, search, Answer::Catalog(found(songs)));
}

fn fails(m: &mut Music, id: u64, code: Code) {
    m.receive(Message::Reply(Reply::new(id, Err(Fault::new(code, "x")))));
}

/// Lo que se lee en un estante.
fn names(m: &Music, which: usize) -> Vec<String> {
    let shelf = &m.pages.finder.shelves[which];
    assert_eq!(shelf.things.len(), shelf.model.row_count());
    shelf.model.iter().map(|x| x.title.to_string()).collect()
}

/// Con esas canciones ya encontradas.
fn with_found(songs: Vec<Song>) -> Music {
    let mut m = ready();
    let id = hunt(&mut m, "luna");
    all(&mut m, id, songs);
    heard();
    m
}

fn long_ago(m: &mut Music) {
    m.hunt(false).began = Instant::now().checked_sub(Duration::from_secs(5));
}

// ---------------------------------------------------------------- buscar

#[test]
fn typing_never_empties_what_is_on_screen() {
    let mut m = with_found(vec![free("a1"), free("b2")]);
    let old = hunt(&mut m, "lun");
    assert_eq!(names(&m, FIND), ["Canción a1", "Canción b2"]);
    let new = hunt(&mut m, "lune");
    // Lo que quedaba en camino de la anterior ya no vale.
    some(&mut m, old, found(vec![free("z9")]));
    all(&mut m, old, vec![free("z9")]);
    assert_eq!(names(&m, FIND), ["Canción a1", "Canción b2"]);
    // Con una sola, y nada más empezar, se espera a tener más.
    some(&mut m, new, found(vec![free("c3")]));
    assert_eq!(names(&m, FIND), ["Canción a1", "Canción b2"]);
    assert!(m.hunt(false).hold.running());
    // Lo último que se sabrá no espera a nadie.
    all(&mut m, new, vec![free("c3")]);
    assert_eq!(names(&m, FIND), ["Canción c3"]);
    assert!(!m.hunt(false).hold.running() && m.hunt(false).held.is_none());
    // Borrarlo todo sí la vacía.
    m.act("find", 0, "");
    only(&heard(), |c| *c == Cmd::CatalogCancel);
    assert!(names(&m, FIND).is_empty());
}

#[test]
fn a_notice_that_waits_shows_in_the_end() {
    let mut m = with_found(vec![free("a1")]);
    let id = hunt(&mut m, "sol");
    some(&mut m, id, found(vec![free("b2")]));
    some(&mut m, id, found(vec![free("b2"), free("c3")]));
    assert_eq!(names(&m, FIND), ["Canción a1"]);
    m.let_go(false);
    assert_eq!(names(&m, FIND), ["Canción b2", "Canción c3"]);
    // Con bastantes canciones conocidas, o pasado un rato, no espera.
    let id = hunt(&mut m, "mar");
    let six = (1..=6).map(|n| known(n, "Mar")).collect();
    some(&mut m, id, found(six));
    assert_eq!(names(&m, FIND).len(), 6);
    let id = hunt(&mut m, "sal");
    long_ago(&mut m);
    some(&mut m, id, found(vec![free("d4")]));
    assert_eq!(names(&m, FIND), ["Canción d4"]);
    // Se recuerda sin esperar a la respuesta final, que tarda.
    assert_eq!(m.pages.finder.asked[0], "sal");
}

/// Con enlace a su página, pero sin identificador: así llegan las de Apple.
fn sold(title: &str) -> Song {
    Song {
        title: title.into(),
        artist: "Marea".into(),
        sites: vec![Site::Outside {
            service: Service::AppleMusic,
            url: "https://music.apple.com/us/song/1".into(),
            exact: true,
        }],
        ..Song::default()
    }
}

#[test]
fn free_sources_wait_for_the_catalogues_a_moment() {
    let shows = |m: &mut Music, songs: Vec<Song>| {
        let id = hunt(m, "luna");
        some(m, id, found(songs));
        !names(m, FIND).is_empty()
    };
    // La que se buscaba llega un poco después: no se enseña otra para quitarla.
    assert!(!shows(&mut ready(), vec![free("a1")]));
    assert!(shows(&mut ready(), vec![free("a1"), sold("Luna")]));
    // Lo del disco sale al momento.
    let mut mine = song("a1");
    mine.source = Source::Local;
    assert!(shows(&mut ready(), vec![Song::from(mine)]));
    // Si no van a contestar, no se espera.
    let mut m = ready();
    m.prefs.catalog = false;
    assert!(shows(&mut m, vec![free("a1")]));
    let mut m = ready();
    m.act("genre", 5, "Jazz");
    let (id, _) = asked(&heard());
    some(&mut m, id, found(vec![free("a1")]));
    assert_eq!(names(&m, FIND), ["Canción a1"]);
    // Con filas de antes hacen falta bastantes, tengan o no identificador.
    let mut m = with_found(vec![free("z9")]);
    let id = hunt(&mut m, "mar");
    let mut six: Vec<Song> = (1..=6).map(|n| sold(&format!("Mar {n}"))).collect();
    let last = six.pop().unwrap();
    some(&mut m, id, found(six.clone()));
    assert_eq!(names(&m, FIND), ["Canción z9"]);
    six.push(last);
    some(&mut m, id, found(six));
    assert_eq!(names(&m, FIND).len(), 6);
}

/// Diez que se conocen, en el orden que se diga.
fn ten(order: [u32; 10]) -> Vec<Song> {
    let title = |n: u32| known(n, &format!("T{n}"));
    order.map(title).to_vec()
}

#[test]
fn rows_keep_their_place_while_more_arrives() {
    let read = |m: &Music| names(m, FIND).join(" ");
    let mut m = ready();
    let id = hunt(&mut m, "luna");
    some(&mut m, id, found(ten([1, 2, 3, 4, 5, 6, 7, 8, 9, 10])));
    for i in 0..6 {
        m.need_art("find", i);
    }
    // Lo mejor ya está a la vista: las que se ven no cambian de sitio, y las
    // de más abajo van en el orden del motor.
    let next = || found(ten([4, 3, 2, 1, 11, 10, 9, 6, 5, 7]));
    some(&mut m, id, next());
    assert_eq!(read(&m), "T1 T2 T3 T4 T5 T6 T11 T10 T9 T7");
    // Ni con la respuesta final, por mucho que tarde.
    reply(&mut m, id, Answer::Catalog(next()));
    assert_eq!(read(&m), "T1 T2 T3 T4 T5 T6 T11 T10 T9 T7");

    // La que se buscaba llegó la última: sin tocar la lista, sube.
    let id = hunt(&mut m, "sol");
    all(&mut m, id, ten([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
    m.need_art("find", 9);
    let best = ten([20, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let things: Vec<Thing> = best.into_iter().map(Thing::Song).collect();
    let shelf = &m.pages.finder.shelves[FIND];
    assert_eq!(stay(false, true, shelf, &things), 0);
    // Con el ratón encima, o ya desplegada una fila, no se mueve nada.
    assert_eq!(stay(false, false, shelf, &things), 10);
    // Una búsqueda nueva empieza en el orden del motor.
    assert_eq!(stay(true, false, shelf, &things), 0);
    assert_eq!(stay(false, true, shelf, &shelf.things), 10);
}

#[test]
fn the_cards_above_are_never_those_of_another_search() {
    let mut m = ready();
    let id = hunt(&mut m, "luna");
    let first = Found {
        artists: vec![person(1, "Luna Roja"), person(2, "Marea Alta")],
        albums: vec![disc(3, "Lunares")],
        ..found(vec![known(1, "Luna")])
    };
    reply(&mut m, id, Answer::Catalog(first));
    // Las canciones llegan antes: arriba siguen los que también valen.
    let songs_only = |m: &mut Music, text: &str| {
        let id = hunt(m, text);
        long_ago(m);
        some(m, id, found(vec![known(2, text)]));
        assert_eq!(names(m, FIND), [text]);
        id
    };
    songs_only(&mut m, "luna ro");
    assert_eq!(names(&m, ARTISTS), ["Luna Roja"]);
    assert!(names(&m, ALBUMS).is_empty());
    let id = songs_only(&mut m, "sol");
    assert!(names(&m, ARTISTS).is_empty());
    let last = Found {
        artists: vec![person(4, "Solana")],
        ..found(vec![known(2, "Sol")])
    };
    reply(&mut m, id, Answer::Catalog(last));
    assert_eq!(names(&m, ARTISTS), ["Solana"]);
    // Si falla, tampoco se queda nada de la otra.
    let id = hunt(&mut m, "sola");
    fails(&mut m, id, Code::Network);
    assert!(names(&m, FIND).is_empty() && names(&m, ARTISTS).is_empty());
}

#[test]
fn the_label_original_is_said_once() {
    let m = with_found(vec![
        free("a1"),
        known(1, "Luna"),
        sold("Luna"),
        known(3, "Sol"),
    ]);
    let rows = m.pages.finder.shelves[FIND].model.iter();
    let versions: Vec<i32> = rows.map(|x| x.version).collect();
    assert_eq!(versions, [0, 1, 0, 1]);
}

#[test]
fn a_cancelled_search_shows_what_it_had() {
    let mut m = with_found(vec![free("a1")]);
    let id = hunt(&mut m, "sol");
    some(&mut m, id, found(vec![free("b2")]));
    // La del buscador flotante ocupa su lugar en el motor.
    m.act("quick", 0, "otra");
    let (other, query) = asked(&heard());
    assert_eq!((query.kind, query.limit), (What::Song, 8));
    reply(&mut m, id, Answer::Cancelled);
    assert_eq!(names(&m, FIND), ["Canción b2"]);
    all(&mut m, other, vec![free("c3")]);
    assert_eq!(names(&m, QUICK), ["Canción c3"]);
    assert_eq!(names(&m, FIND), ["Canción b2"]);
}

#[test]
fn the_next_page_comes_when_the_end_is_near() {
    let page = |from: u32| (from..from + 30).map(|n| known(n, "Luna")).collect();
    let answer = |songs| {
        Answer::Catalog(Found {
            total: 70,
            ..found(songs)
        })
    };
    let quiet = || !heard().iter().any(|o| is_search(&o.cmd));
    let mut m = ready();
    let id = hunt(&mut m, "luna");
    reply(&mut m, id, answer(page(0)));
    assert!(quiet());
    m.need_art("find", 3);
    assert!(quiet());
    m.need_art("find", 20);
    let (id, query) = asked(&heard());
    assert_eq!((query.page, query.text.as_str()), (1, "luna"));
    m.need_art("find", 21);
    assert!(quiet(), "una a la vez");
    // Falla, y al seguir bajando se pide otra vez la misma.
    refuse(&mut m, id);
    m.need_art("find", 22);
    let (id, query) = asked(&heard());
    assert_eq!(query.page, 1);
    // Una que ya estaba no sale dos veces.
    reply(&mut m, id, answer(page(29)));
    assert_eq!(names(&m, FIND).len(), 59);
    // Lo de otra búsqueda no se añade a esta.
    m.need_art("find", 58);
    let (old, _) = asked(&heard());
    hunt(&mut m, "sol");
    reply(&mut m, old, answer(page(100)));
    assert_eq!(names(&m, FIND).len(), 59);
}

#[test]
fn the_next_page_comes_if_the_end_was_already_in_sight() {
    let page = || {
        Answer::Catalog(Found {
            total: 70,
            ..found((0..30).map(|n| known(n, "Luna")).collect())
        })
    };
    let at_the_end = |m: &mut Music| {
        let id = hunt(m, "luna");
        let Answer::Catalog(some_of_it) = page() else {
            unreachable!()
        };
        some(m, id, some_of_it);
        m.need_art("find", 29);
        assert!(!heard().iter().any(|o| is_search(&o.cmd)), "sigue buscando");
        id
    };
    let mut m = ready();
    let id = at_the_end(&mut m);
    reply(&mut m, id, page());
    assert_eq!(asked(&heard()).1.page, 1);
    // Si la cortó el buscador flotante, no se le quita el sitio.
    let mut m = ready();
    let id = at_the_end(&mut m);
    m.act("quick", 0, "sol");
    let (quick, _) = asked(&heard());
    reply(&mut m, id, Answer::Cancelled);
    all(&mut m, quick, vec![free("a1")]);
    assert!(!heard().iter().any(|o| is_search(&o.cmd)));
}

#[test]
fn a_pasted_link_goes_where_it_belongs() {
    // Una lista entera se lee en su página.
    let mut m = ready();
    let list = "https://www.deezer.com/playlist/1";
    let id = hunt(&mut m, list);
    fails(&mut m, id, Code::Unsupported);
    only(
        &heard(),
        |c| matches!(c, Cmd::Import { url, save: false } if url == list),
    );
    assert!(m.pages.finder.asked.is_empty());

    // El de un artista abre la suya, sin más pasos.
    let id = hunt(&mut m, "https://open.spotify.com/artist/x");
    let link = Found {
        artists: vec![person(1, "Marea")],
        from_link: true,
        ..Found::default()
    };
    reply(&mut m, id, Answer::Catalog(link));
    only(&heard(), |c| is_artist(c, 1));

    // Lo escrito a mano se recuerda; los enlaces, y lo que no encontró nada, no.
    let id = hunt(&mut m, "luna");
    all(&mut m, id, vec![free("a1")]);
    let id = hunt(&mut m, "nada de nada");
    all(&mut m, id, Vec::new());
    // Ni lo que se quedó a medias sin enseñar nada.
    let id = hunt(&mut m, "sol");
    some(&mut m, id, found(vec![free("b2")]));
    let id = hunt(&mut m, "open.spotify.com/track/x");
    let one = Found {
        from_link: true,
        ..found(vec![known(1, "Luna")])
    };
    reply(&mut m, id, Answer::Catalog(one));
    assert_eq!(m.pages.finder.asked, ["luna"]);
    m.act("forget-asked", 0, "");
    assert!(m.pages.finder.asked.is_empty());
}

#[test]
fn a_link_is_a_link_without_its_beginning() {
    let whole = Some("https://youtu.be/x".to_owned());
    assert_eq!(link("https://youtu.be/x"), whole);
    assert_eq!(link("youtu.be/x"), whole);
    for words in ["AC/DC", "R.E.M.", "vol. 1/2 en vivo", ""] {
        assert_eq!(link(words), None, "{words}");
    }
    // La lista se lee aunque se pegara sin él.
    let mut m = ready();
    let id = hunt(&mut m, "www.deezer.com/playlist/1");
    fails(&mut m, id, Code::Unsupported);
    only(
        &heard(),
        |c| matches!(c, Cmd::Import { url, .. } if url == "https://www.deezer.com/playlist/1"),
    );
}

#[test]
fn the_engine_is_told_a_country_or_nothing() {
    let good = |c: &str| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase());
    assert!(country().is_none_or(|c| good(&c)));
    let Cmd::CatalogConfig { country: told, .. } = ready().catalog_config() else {
        panic!("no es su configuración");
    };
    assert_eq!(told, country());
}

#[test]
fn a_genre_asks_for_what_can_be_heard() {
    let mut m = ready();
    m.act("genre", 5, "Jazz");
    let (_, query) = asked(&heard());
    assert_eq!((query.text.as_str(), query.filters.full), ("jazz", true));
    // Con su nombre todavía en la caja sigue siendo el género.
    m.act("find", 1, "Jazz");
    assert_eq!(asked(&heard()).1.text, "jazz");
    m.act("find", 0, "Jazz en vivo");
    assert_eq!(asked(&heard()).1.text, "Jazz en vivo");
    assert!(m.pages.finder.genre.is_none());
}

// ---------------------------------------------------------------- pulsar

#[test]
fn a_click_plays_from_there_what_can_be_played() {
    let mut m = with_found(vec![
        known(1, "Luna"),
        free("a1"),
        known(2, "Sol"),
        free("b2"),
    ]);
    m.song("find", 3, "play");
    only(&heard(), |c| match c {
        Cmd::Queue {
            tracks,
            index: 1,
            play: true,
        } => tracks.iter().map(|t| t.id.as_str()).eq(["a1", "b2"]),
        _ => false,
    });
    // La que ya suena no vuelve a empezar: se pausa.
    sounds(&mut m, "b2", Status::Playing);
    let rows = m.pages.finder.shelves[FIND].model.iter();
    let current: Vec<bool> = rows.map(|x| x.current).collect();
    assert_eq!(current, [false, false, false, true]);
    heard();
    m.song("find", 3, "play");
    only(&heard(), |c| *c == Cmd::Pause);
}

fn live(id: &str, title: &str) -> Song {
    Song {
        title: title.into(),
        version: Version::Live,
        ..free(id)
    }
}

#[test]
fn what_does_not_play_offers_a_version_that_does() {
    // No está en pantalla: se pregunta, y solo por lo que suena entero.
    let mut m = with_found(vec![known(1, "Luna"), free("a1")]);
    m.song("find", 0, "play");
    let orders = heard();
    let (id, query) = asked(&orders);
    assert_eq!(
        (query.text.as_str(), query.filters.full),
        ("Luna Marea", true)
    );
    assert_eq!(orders.len(), 1, "no se pone sola");
    all(&mut m, id, vec![free("a1"), live("v", "Luna (en vivo)")]);
    assert_eq!(names(&m, OTHER), ["Luna (en vivo)"]);
    assert_eq!(names(&m, FIND), ["Luna", "Canción a1"], "la lista, igual");
    heard();
    m.song("other", 0, "play");
    only(
        &heard(),
        |c| matches!(c, Cmd::Play { track, .. } if track.id == "v"),
    );

    // Ya está en pantalla: no se pregunta nada.
    let mut m = with_found(vec![known(1, "Luna"), live("v", "Luna (en vivo)")]);
    m.song("find", 0, "play");
    assert!(!heard().iter().any(|o| is_search(&o.cmd)));
    assert_eq!(names(&m, OTHER), ["Luna (en vivo)"]);
}

#[test]
fn looking_for_another_version_does_not_stop_a_search() {
    let mut m = ready();
    let id = hunt(&mut m, "sol");
    some(&mut m, id, found(vec![known(2, "Sol")]));
    heard();
    m.song("find", 0, "play");
    assert!(!heard().iter().any(|o| is_search(&o.cmd)));
    all(&mut m, id, vec![known(2, "Sol")]);
    let (id, query) = asked(&heard());
    assert_eq!(query.text, "Sol Marea");
    // Si mientras tanto se cierra, la respuesta ya no cambia nada.
    m.fold();
    all(&mut m, id, vec![live("s", "Sol (en vivo)")]);
    assert!(names(&m, OTHER).is_empty());
}

#[test]
fn another_version_is_shown_as_soon_as_it_comes() {
    let cover = |id: &str| Song {
        title: "Luna".into(),
        artist: "Dos Chelos".into(),
        version: Version::Cover,
        ..free(id)
    };
    let mine = |id: &str| Song {
        artist: "Marea".into(),
        ..live(id, "Luna (en vivo)")
    };
    let other = |m: &Music| -> Vec<String> {
        let shelf = &m.pages.finder.shelves[OTHER];
        let ids = shelf.things.iter().filter_map(Thing::track);
        ids.map(|t| t.id.clone()).collect()
    };
    let mut m = with_found(vec![known(1, "Luna")]);
    m.song("find", 0, "play");
    let (id, _) = asked(&heard());
    // La de otro artista espera, por si sale una del suyo.
    some(&mut m, id, found(vec![cover("c")]));
    assert!(other(&m).is_empty());
    some(&mut m, id, found(vec![cover("c"), mine("v")]));
    assert_eq!(other(&m), ["v"]);
    // Una vez a la vista no se cambia por otra.
    all(&mut m, id, vec![mine("w"), mine("v")]);
    assert_eq!(other(&m), ["v"]);

    // Al final, si no hay otra, sí.
    m.fold();
    m.song("find", 0, "play");
    let (id, _) = asked(&heard());
    all(&mut m, id, vec![cover("c")]);
    assert_eq!(other(&m), ["c"]);

    // Si la trae la propia búsqueda, no hace falta otra.
    let mut m = ready();
    let id = hunt(&mut m, "luna");
    some(&mut m, id, found(vec![known(1, "Luna")]));
    m.song("find", 0, "play");
    assert!(other(&m).is_empty());
    some(&mut m, id, found(vec![known(1, "Luna"), mine("v")]));
    m.let_go(false);
    assert_eq!(other(&m), ["v"]);
    all(&mut m, id, vec![known(1, "Luna"), mine("v")]);
    assert!(!heard().iter().any(|o| is_search(&o.cmd)));
}

fn went() -> Vec<String> {
    WENT.with_borrow_mut(std::mem::take)
}

#[test]
fn a_service_opens_only_its_own_links() {
    const TRACK: &str = "https://open.spotify.com/track/abc";
    const SEARCH: &str = "https://open.spotify.com/search/Luna%20Marea";
    let on = |song: Song, url: &str, exact| Song {
        sites: vec![Site::Outside {
            service: Service::Spotify,
            url: url.into(),
            exact,
        }],
        ..song
    };
    let mut m = with_found(vec![
        on(known(1, "Luna"), TRACK, true),
        on(known(2, "Sol"), SEARCH, false),
    ]);
    m.song("find", 0, "open0");
    assert_eq!(went(), [TRACK]);
    assert!(heard().is_empty(), "el enlace ya se sabía");

    // Si solo se sabe buscarla, al pulsar se pregunta por el exacto.
    let ask = |m: &mut Music| {
        m.song("find", 1, "open0");
        assert!(went().is_empty());
        only(&heard(), |c| {
            matches!(
                c,
                Cmd::CatalogOpenLink {
                    service: Service::Spotify,
                    ..
                }
            )
        })
    };
    let link = |url: &str| Answer::OpenLink {
        service: Service::Spotify,
        url: url.into(),
        exact: true,
    };
    let id = ask(&mut m);
    reply(&mut m, id, link(TRACK));
    assert_eq!(went(), [TRACK]);
    // Sin respuesta queda el buscador del servicio.
    let id = ask(&mut m);
    fails(&mut m, id, Code::Timeout);
    assert_eq!(went(), [SEARCH]);
    // Un enlace a otra parte no se abre.
    let id = ask(&mut m);
    reply(&mut m, id, link("https://example.com/open.spotify.com/"));
    assert!(went().is_empty());
}

#[test]
fn covers_are_asked_once_and_by_the_right_door() {
    let art = |song: Song| Song {
        art: "mb:1".into(),
        ..song
    };
    let mut m = with_found(vec![
        art(known(1, "Luna")),
        free("a1"),
        known(2, "Sol"),
        art(known(3, "Mar")),
    ]);
    for i in 0..4 {
        m.need_art("find", i);
    }
    let orders = heard();
    only(
        &orders,
        |c| matches!(c, Cmd::CatalogArt { art, large: false } if art == "mb:1"),
    );
    only(
        &orders,
        |c| matches!(c, Cmd::Art { track } if track.id == "a1"),
    );
    assert_eq!(orders.len(), 2, "{orders:?}");
}

#[test]
fn hearts_are_only_asked_for_songs_not_seen_before() {
    let ask = |ids: &[&str]| {
        only(
            &heard(),
            |c| matches!(c, Cmd::IsFavorite { tracks } if tracks.iter().map(|t| t.id.as_str()).eq(ids.iter().copied())),
        )
    };
    let liked = |m: &Music| -> Vec<bool> {
        let rows = m.pages.finder.shelves[FIND].model.iter();
        rows.map(|x| x.liked).collect()
    };
    let mut m = ready();
    let id = hunt(&mut m, "luna");
    all(&mut m, id, vec![free("a1"), known(1, "Luna"), free("b2")]);
    let id = ask(&["a1", "b2"]);
    let flags = vec![true, false];
    reply(&mut m, id, Answer::Flags { flags });
    assert_eq!(liked(&m), [true, false, false]);
    // Al buscar otra vez solo se pregunta por la nueva.
    let id = hunt(&mut m, "lunas");
    all(&mut m, id, vec![free("b2"), free("a1"), free("c3")]);
    ask(&["c3"]);
    assert_eq!(liked(&m), [false, true, false]);
    // Un corazón puesto en otra parte se ve aquí.
    m.mark_liked(&song("b2"), true);
    assert_eq!(liked(&m), [true, true, false]);
}

// ----------------------------------------------------- artista y álbum

fn person(n: u32, name: &str) -> ArtistCard {
    ArtistCard {
        id: mbid(n),
        name: name.into(),
        ..ArtistCard::default()
    }
}

fn disc(n: u32, title: &str) -> AlbumCard {
    AlbumCard {
        id: mbid(n),
        title: title.into(),
        ..AlbumCard::default()
    }
}

fn person_page(n: u32, top: &[&str]) -> Answer {
    Answer::Artist(Artist {
        card: person(n, "Marea"),
        top: top.iter().map(|id| free(id)).collect(),
        albums: vec![disc(90, "Orilla")],
        ..Artist::default()
    })
}

fn is_artist(cmd: &Cmd, n: u32) -> bool {
    matches!(cmd, Cmd::CatalogArtist { artist, .. } if *artist == mbid(n))
}

fn is_album(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::CatalogAlbum { .. })
}

fn see(m: &mut Music, n: u32) {
    m.visit(Place::Artist(mbid(n), "Marea".into()));
}

#[test]
fn an_artist_page_is_only_filled_by_its_own_answer() {
    let mut m = ready();
    see(&mut m, 1);
    let first = only(&heard(), |c| is_artist(c, 1));
    see(&mut m, 2);
    let second = only(&heard(), |c| is_artist(c, 2));
    reply(&mut m, first, person_page(1, &["a1"]));
    assert!(names(&m, FAME).is_empty());
    reply(&mut m, second, person_page(2, &["b2", "c3"]));
    assert_eq!(names(&m, FAME), ["Canción b2", "Canción c3"]);
    assert_eq!(names(&m, WORKS), ["Orilla"]);
    // Se pregunta quién hizo el último disco, y si se escucha a menudo.
    let orders = heard();
    only(&orders, is_album);
    only(&orders, |c| matches!(c, Cmd::History { .. }));

    // A un disco y de vuelta: sigue como estaba, sin preguntar otra vez.
    m.act("album", 0, "works");
    let id = only(&heard(), is_album);
    let album = Album {
        card: disc(90, "Orilla"),
        songs: vec![known(5, "Faro"), free("d4")],
        ..Album::default()
    };
    reply(&mut m, id, Answer::Album(album));
    assert_eq!(names(&m, TRACKS), ["Faro", "Canción d4"]);
    let faro = m.pages.finder.shelves[TRACKS].model.row_data(0).unwrap();
    assert_eq!(faro.version, 0, "en un disco, «original» sobra");
    heard();
    m.act("play-album", 0, "");
    only(
        &heard(),
        |c| matches!(c, Cmd::Queue { tracks, .. } if tracks.len() == 1),
    );
    m.act("back", 0, "");
    assert_eq!(names(&m, FAME), ["Canción b2", "Canción c3"]);
    assert!(!heard().iter().any(|o| is_artist(&o.cmd, 2)));
    // Un paso más atrás está la otra, que sí hay que volver a leer.
    m.act("back", 0, "");
    only(&heard(), |c| is_artist(c, 1));
    assert!(names(&m, FAME).is_empty());
}

#[test]
fn a_page_opens_with_what_its_card_said() {
    let mut m = ready();
    let card = |n: u32, title: &str| AlbumCard {
        artist: "Marea".into(),
        date: "2026-12-18".into(),
        ..disc(n, title)
    };
    // MusicBrainz no contestó: la tarjeta no trae identificador.
    let bare = AlbumCard {
        id: String::new(),
        ..card(0, "Orilla")
    };
    let cards = vec![Thing::Album(card(7, "Faro")), Thing::Album(bare)];
    m.shelve(ALBUMS, cards);
    let line = |id: &str, title: &str| {
        let bare = AlbumCard {
            id: id.into(),
            date: String::new(),
            ..card(0, title)
        };
        match m.card_of(&Thing::Album(bare)) {
            Some(Thing::Album(card)) => catalog::album_line(card).to_string(),
            _ => String::new(),
        }
    };
    assert_eq!(line("", "Orilla"), "Álbum · 2026");
    assert_eq!(line(&mbid(7), "Faro"), "Álbum · 2026");
    assert_eq!(line("", "Otro"), "", "de esa no se sabe nada");
}

#[test]
fn a_page_that_did_not_load_can_be_asked_again() {
    let mut m = ready();
    see(&mut m, 1);
    let id = only(&heard(), |c| is_artist(c, 1));
    fails(&mut m, id, Code::Network);
    m.act("artist-again", 0, "");
    let id = only(&heard(), |c| is_artist(c, 1));
    reply(&mut m, id, person_page(1, &["a1"]));
    heard();
    m.act("artist-again", 0, "");
    assert!(!heard().iter().any(|o| is_artist(&o.cmd, 1)), "ya está");

    m.visit(Place::Album(mbid(9), "Orilla".into(), "Marea".into()));
    let id = only(&heard(), is_album);
    fails(&mut m, id, Code::Timeout);
    m.act("album-again", 0, "");
    only(&heard(), is_album);
}

/// MusicBrainz no llegó a tiempo.
fn late() -> Vec<Down> {
    vec![Down {
        who: "MusicBrainz".into(),
        fault: Fault::new(Code::Timeout, "x"),
    }]
}

fn disc_page(songs: &[&str], errors: Vec<Down>) -> Answer {
    Answer::Album(Album {
        card: disc(9, "Orilla"),
        songs: songs.iter().map(|id| free(id)).collect(),
        errors,
        ..Album::default()
    })
}

#[test]
fn a_page_that_came_by_halves_is_asked_once_more() {
    let mut m = ready();
    let open = |m: &mut Music, n: u32| {
        m.visit(Place::Album(mbid(n), "Orilla".into(), "Marea".into()));
        only(&heard(), is_album)
    };
    let again = |m: &mut Music| {
        m.ask_halves();
        let orders = heard();
        orders.iter().find(|o| is_album(&o.cmd)).map(|o| o.id)
    };
    let id = open(&mut m, 1);
    reply(&mut m, id, disc_page(&["a1"], late()));
    let id = again(&mut m).unwrap();
    reply(&mut m, id, disc_page(&["a1", "b2"], late()));
    assert_eq!(names(&m, TRACKS), ["Canción a1", "Canción b2"]);
    assert_eq!(again(&mut m), None, "una vez, y ya");

    // Si la segunda falla, se queda lo que había.
    let id = open(&mut m, 2);
    reply(&mut m, id, disc_page(&["a1"], late()));
    let id = again(&mut m).unwrap();
    fails(&mut m, id, Code::Network);
    assert_eq!(names(&m, TRACKS), ["Canción a1"]);
    assert!(m.pages.finder.album_of.is_some());
    assert_eq!(again(&mut m), None);

    // Entera no hace falta; y si ya se ve otra, tampoco.
    let id = open(&mut m, 3);
    reply(&mut m, id, disc_page(&["a1"], Vec::new()));
    assert_eq!(again(&mut m), None);
    let id = open(&mut m, 4);
    reply(&mut m, id, disc_page(&["a1"], late()));
    open(&mut m, 5);
    assert_eq!(again(&mut m), None);
}

#[test]
fn the_credits_of_an_artist_have_a_second_chance_too() {
    let mut m = ready();
    let page = |errors| match person_page(1, &["a1"]) {
        Answer::Artist(page) => Answer::Artist(Artist { errors, ..page }),
        other => other,
    };
    for first in [Vec::new(), late()] {
        m.pages.finder.artist_of = None;
        see(&mut m, 1);
        let id = only(&heard(), |c| is_artist(c, 1));
        reply(&mut m, id, page(first));
        let id = only(&heard(), is_album);
        reply(&mut m, id, disc_page(&[], late()));
        m.ask_halves();
        let id = only(&heard(), |c| is_artist(c, 1));
        reply(&mut m, id, page(late()));
        let id = only(&heard(), is_album);
        reply(&mut m, id, disc_page(&[], late()));
        m.ask_halves();
        assert!(heard().is_empty());
        assert_eq!(names(&m, FAME), ["Canción a1"]);
    }
    // Si la segunda falla, la página sigue ahí.
    see(&mut m, 2);
    let id = only(&heard(), |c| is_artist(c, 2));
    reply(&mut m, id, page(late()));
    heard();
    m.ask_halves();
    let id = only(&heard(), |c| is_artist(c, 2));
    fails(&mut m, id, Code::Network);
    assert!(m.pages.finder.artist_of.is_some());
    assert_eq!(names(&m, FAME), ["Canción a1"]);

    // Con el catálogo apagado no hay nada que esperar.
    let mut off = late();
    off[0].fault.code = Code::Disabled;
    assert!(half(&late()) && !half(&off) && !half(&[]));
}

#[test]
fn a_busy_catalogue_is_not_a_lost_network() {
    let of = |codes: &[Code]| {
        let faults: Vec<Fault> = codes.iter().map(|c| Fault::new(*c, "x")).collect();
        why(&faults)
    };
    assert_eq!(of(&[Code::NotFound]), 3);
    assert_eq!(of(&[]), 3);
    assert_eq!(of(&[Code::RateLimited]), 4);
    assert_eq!(of(&[Code::Timeout, Code::NotFound]), 4);
    assert_eq!(of(&[Code::Timeout, Code::Network]), 2);
}

#[test]
fn the_way_back_is_short_and_ends_at_the_bar() {
    let mut m = ready();
    for n in 1..60 {
        see(&mut m, n);
        heard();
    }
    assert_eq!(m.pages.finder.trail.len(), STEPS);
    // Pulsar otra vez el mismo no añade un paso.
    see(&mut m, 58);
    m.act("back", 0, "");
    let before = m.pages.finder.trail.clone();
    see(&mut m, 59);
    assert_eq!(m.pages.finder.trail, before);
    m.act("page", 0, "");
    assert!(m.pages.finder.trail.is_empty());
}

// ---------------------------------------------------------------- inicio

/// Con una sola mezcla, y ya pulsada.
fn with_mix(songs: Vec<Track>) -> Music {
    let mut m = ready();
    m.pages.finder.mixes = vec![Mix { mood: 3, songs }];
    m.show_mixes();
    m
}

fn mixing(m: &Music) -> bool {
    m.pages.finder.mix_rows.row_data(0).unwrap().current
}

fn is_free_search(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::Search { sources, .. } if !sources.is_empty()
        && !sources.contains(&Source::Radio)
        && !sources.contains(&Source::Local))
}

#[test]
fn a_mix_grows_only_while_it_is_the_one_playing() {
    let more = || {
        let by = |id: &str, artist: &str| Track {
            artist: artist.into(),
            ..song(id)
        };
        Answer::Tracks {
            tracks: vec![by("x1", "Uno"), song("a1"), by("x2", "Dos")],
            total: 3,
            errors: Vec::new(),
        }
    };
    let play = |m: &mut Music| {
        m.act("mix", 0, "");
        let orders = heard();
        only(
            &orders,
            |c| matches!(c, Cmd::Queue { tracks, index: 0, .. } if tracks.len() == 2),
        );
        only(&orders, is_free_search)
    };
    let mut m = with_mix(songs_of(&["a1", "b2"]));
    let id = play(&mut m);
    queue(&mut m, &["a1", "b2"], 0);
    assert!(mixing(&m));
    heard();
    reply(&mut m, id, more());
    // Lo que ya estaba no se repite.
    only(&heard(), |c| match c {
        Cmd::QueueAdd {
            tracks,
            next: false,
        } => tracks.iter().map(|t| t.id.as_str()).eq(["x1", "x2"]),
        _ => false,
    });

    // Mientras tanto se puso otra cosa: no se le añade nada.
    let mut m = with_mix(songs_of(&["a1", "b2"]));
    let id = play(&mut m);
    queue(&mut m, &["z9"], 0);
    assert!(!mixing(&m));
    heard();
    reply(&mut m, id, more());
    assert!(heard().is_empty());
}

#[test]
fn a_proposal_is_searched_when_it_is_pressed() {
    let mut m = with_mix(Vec::new());
    m.act("mix", 0, "");
    let orders = heard();
    assert_eq!(orders.len(), 1, "{orders:?}");
    let id = only(&orders, is_free_search);
    reply(&mut m, id, tracks(&["a1", "b2"]));
    only(
        &heard(),
        |c| matches!(c, Cmd::Queue { tracks, .. } if tracks.len() == 2),
    );
    // Sin fuentes libres no hay de dónde.
    let mut m = with_mix(Vec::new());
    m.prefs.sources = Default::default();
    m.act("mix", 0, "");
    assert!(heard().is_empty());
}

#[test]
fn news_stay_when_the_network_goes() {
    let is_fresh = |c: &Cmd| matches!(c, Cmd::CatalogFresh { days: 7 });
    let mut m = ready();
    m.act("fresh", 0, "");
    let id = only(&heard(), is_fresh);
    let fresh = Fresh {
        week: (0..40).map(|n| disc(n, "Disco")).collect(),
        yours: vec![disc(50, "Tuyo")],
        errors: Vec::new(),
    };
    reply(&mut m, id, Answer::Fresh(fresh));
    assert_eq!((names(&m, WEEK).len(), names(&m, YOURS).len()), (NEWS, 1));
    m.act("fresh", 0, "");
    let id = only(&heard(), is_fresh);
    let none = Fresh {
        errors: late(),
        ..Fresh::default()
    };
    reply(&mut m, id, Answer::Fresh(none));
    assert_eq!(names(&m, YOURS), ["Tuyo"], "se queda lo que había");

    // Apagar el catálogo se lo dice al motor, y no se pregunta más.
    m.toggle_pref("catalog");
    let orders = heard();
    only(&orders, |c| {
        matches!(
            c,
            Cmd::CatalogConfig {
                on: Some(false),
                previews: Some(false),
                ..
            }
        )
    });
    assert!(!orders.iter().any(|o| is_fresh(&o.cmd)));
    assert!(names(&m, WEEK).is_empty() && names(&m, YOURS).is_empty());
    m.set_pref("service", 0, "");
    only(&heard(), |c| match c {
        Cmd::CatalogConfig {
            services: Some(on), ..
        } => on[..] == Service::ALL[1..],
        _ => false,
    });
}

// ------------------------------------------------------ lo que suena

#[test]
fn the_license_leaves_with_its_song() {
    let track = |id: &str| Track {
        link: format!("https://audius.co/{id}"),
        ..song(id)
    };
    let with_rights = |id: &str| Song {
        sites: vec![Site::Here {
            track: track(id),
            rights: Rights {
                license: "CC BY 4.0".into(),
                url: "https://creativecommons.org/licenses/by/4.0/".into(),
                by: "Marea".into(),
            },
        }],
        ..free(id)
    };
    let is_song = |c: &Cmd| matches!(c, Cmd::CatalogSong { .. });
    let is_wave = |c: &Cmd| matches!(c, Cmd::Wave { .. });
    let mut m = ready();
    m.ask_about(track("a1"));
    let orders = heard();
    let first = only(&orders, is_song);
    only(&orders, is_wave);
    // Antes de que conteste, suena otra.
    m.ask_about(track("b2"));
    let second = only(&heard(), is_song);
    reply(&mut m, first, Answer::Song(with_rights("a1")));
    assert!(m.pages.finder.rights.is_empty());
    reply(&mut m, second, Answer::Song(with_rights("b2")));
    assert_eq!(m.pages.finder.rights, "https://audius.co/b2");
    m.act("rights", 0, "");
    assert_eq!(went(), ["https://audius.co/b2"]);
    m.now = Some(track("c3"));
    m.about_now();
    assert!(m.pages.finder.rights.is_empty());
    m.act("rights", 0, "");
    assert!(went().is_empty());

    // La que se encontró buscando ya trae la suya: no se pregunta.
    let mut m = with_found(vec![with_rights("a1")]);
    m.ask_about(track("a1"));
    let orders = heard();
    assert!(!orders.iter().any(|o| is_song(&o.cmd)));
    only(&orders, is_wave);
    assert_eq!(m.pages.finder.rights, "https://audius.co/a1");
    // Una emisora no tiene ni licencia ni onda.
    m.ask_about(Track {
        source: Source::Radio,
        ..song("r")
    });
    assert!(heard().is_empty());
}

#[test]
fn guessing_does_not_tell_what_was_heard() {
    let is_history = |c: &Cmd| matches!(c, Cmd::History { .. });
    let mut m = ready();
    m.quick("");
    let id = only(&heard(), is_history);
    reply(&mut m, id, tracks(&["a1", "b2"]));
    assert_eq!(names(&m, QUICK), ["Canción a1", "Canción b2"]);
    m.propose();
    only(&heard(), is_history);
    // Se sigue a alguien que juega a adivinar.
    m.guest();
    m.set_mode(Mode::Guess);
    sounds(&mut m, "a1", Status::Playing);
    let id = hunt(&mut m, "luna");
    all(&mut m, id, vec![free("a1")]);
    let row = m.pages.finder.shelves[FIND].model.row_data(0);
    assert!(!row.unwrap().current, "la fila diría cuál es");
    heard();
    m.quick("");
    m.propose();
    assert!(!heard().iter().any(|o| is_history(&o.cmd)));
    assert!(names(&m, QUICK).is_empty());
}
