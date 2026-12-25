//! Lo que pasa cuando el motor tarda, contesta a medias, se calla o se cae.
//! Sin ventana y sin proceso: lo que se le pide sale por un canal.

use std::cell::RefCell;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use dl_music::client::Client;
use dl_music::proto::{Code, Event, Fault, Message, Missing, Order, Reply, Status, TopTrack};
use slint::Weak;

use super::super::Phase;
use super::*;

thread_local! {
    /// Un canal por motor abierto, del más viejo al más nuevo.
    static OPENED: RefCell<Vec<Receiver<String>>> = const { RefCell::new(Vec::new()) };
    /// Los enlaces que se habrían abierto fuera.
    pub(super) static WENT: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn open(_: u64) -> Result<Client, Phase> {
    let (client, inbox) = Client::loose();
    OPENED.with_borrow_mut(|all| all.push(inbox));
    Ok(client)
}

pub(super) fn opened() -> usize {
    OPENED.with_borrow(Vec::len)
}

/// Lo que se le ha pedido al último motor desde la vez anterior.
pub(super) fn heard() -> Vec<Order> {
    OPENED.with_borrow(|all| {
        let inbox = all.last().expect("no se abrió ningún motor");
        let read = |line: String| serde_json::from_str(&line).unwrap();
        inbox.try_iter().map(read).collect()
    })
}

/// El número de la única orden que cumple `is`.
pub(super) fn only(orders: &[Order], is: impl Fn(&Cmd) -> bool) -> u64 {
    let ids: Vec<u64> = orders.iter().filter(|o| is(&o.cmd)).map(|o| o.id).collect();
    assert_eq!(ids.len(), 1, "{orders:?}");
    ids[0]
}

pub(super) fn music() -> Music {
    let mut m = Music::new(Weak::default(), false);
    m.launch = open;
    m
}

/// Con el motor abierto y contestando.
pub(super) fn ready() -> Music {
    let mut m = music();
    assert!(m.ensure());
    event(&mut m, Event::Ready { version: 1 });
    heard();
    m
}

pub(super) fn event(m: &mut Music, event: Event) {
    m.receive(Message::Event(event));
}

pub(super) fn reply(m: &mut Music, id: u64, answer: Answer) {
    m.receive(Message::Reply(Reply::new(id, Ok(answer))));
}

pub(super) fn refuse(m: &mut Music, id: u64) {
    let fault = Fault::new(Code::Disk, "x");
    m.receive(Message::Reply(Reply::new(id, Err(fault))));
}

pub(super) fn tracks(list: &[&str]) -> Answer {
    Answer::Tracks {
        tracks: songs_of(list),
        total: list.len() as u32,
        errors: Vec::new(),
    }
}

pub(super) fn song(id: &str) -> Track {
    Track {
        source: Source::Audius,
        id: id.into(),
        title: format!("Canción {id}"),
        artist: "Marea".into(),
        album: String::new(),
        dur_ms: 200_000,
        art: String::new(),
        genre: String::new(),
        link: String::new(),
    }
}

pub(super) fn songs_of(list: &[&str]) -> Vec<Track> {
    list.iter().map(|id| song(id)).collect()
}

pub(super) fn sounds(m: &mut Music, id: &str, status: Status) {
    let state = Event::State {
        track: Some(song(id)),
        pos_ms: 30_000,
        dur_ms: 200_000,
        playing: status == Status::Playing,
        status,
        speed: 1.,
        now: String::new(),
    };
    event(m, state);
}

pub(super) fn queue(m: &mut Music, list: &[&str], index: u32) {
    let queue = Queue {
        tracks: songs_of(list),
        index: Some(index),
        shuffle: false,
        repeat: Repeat::Off,
    };
    event(m, Event::Queue(queue));
}

fn shown(m: &Music, which: usize) -> Vec<LilySong> {
    m.pages.rows[which].model.iter().collect()
}

fn ids(m: &Music, which: usize) -> Vec<&str> {
    let list = &m.pages.rows[which].tracks;
    list.iter().map(|t| t.id.as_str()).collect()
}

// ------------------------------------------------- la tecla del pánico

#[test]
fn nothing_starts_while_everything_is_hidden() {
    let mut m = ready();
    m.play_track(song("a1"), 0);
    sounds(&mut m, "a1", Status::Playing);
    heard();
    m.hide_all(true);
    only(&heard(), |c| *c == Cmd::Pause);
    sounds(&mut m, "a1", Status::Paused);
    // Lo que estaba en camino llega ahora: una tarjeta, una lista, la canción
    // de otra persona o la propia.
    m.play_track(song("b2"), 0);
    m.play_queue(songs_of(&["b2", "c3"]), 1);
    m.follow_song(song("d4"), 9_000);
    m.play();
    m.command("toggle", false);
    assert!(heard().is_empty());
    assert!(m.now.as_ref().is_some_and(|t| t.same(&song("a1"))));
    m.hide_all(false);
    only(&heard(), |c| *c == Cmd::Resume);
}

#[test]
fn a_fallen_engine_waits_for_the_panic_to_end() {
    let mut m = ready();
    m.play_track(song("a1"), 0);
    sounds(&mut m, "a1", Status::Playing);
    m.fell();
    assert!(m.timers.restart.running());
    m.hide_all(true);
    assert!(!m.timers.restart.running());
    m.play();
    assert_eq!(opened(), 1);
    m.hide_all(false);
    assert_eq!(opened(), 2);
    only(
        &heard(),
        |c| matches!(c, Cmd::Play { track, at_ms } if track.id == "a1" && *at_ms >= 30_000),
    );

    // También si se cae con ella puesta, antes de contestar a la pausa.
    sounds(&mut m, "a1", Status::Playing);
    m.hide_all(true);
    m.fell();
    assert!(!m.timers.restart.running());
    assert_eq!(opened(), 2);
    m.hide_all(false);
    assert_eq!(opened(), 3);
}

// ---------------------------------------------------- plazos y caídas

#[test]
fn a_lost_answer_does_not_block_the_next_import() {
    let mut m = ready();
    let ask = |m: &mut Music| {
        m.act("import", 0, "https://www.deezer.com/playlist/1");
        heard()
    };
    let first = only(&ask(&mut m), |c| matches!(c, Cmd::Import { .. }));
    assert!(ask(&mut m).is_empty(), "una a la vez");
    let progress = Event::Progress {
        order: first,
        done: 3,
        total: 40,
    };
    event(&mut m, progress);
    let now = Instant::now();
    m.overdue(now + Duration::from_secs(290));
    assert_eq!(m.pages.importing, first);
    // La respuesta no cabía en una línea y nunca llegó.
    m.overdue(now + Duration::from_secs(301));
    assert_eq!(m.pages.importing, 0);
    assert!(m.waiting.is_empty());
    assert!(m.engine.is_some(), "el motor está bien");
    only(&ask(&mut m), |c| matches!(c, Cmd::Import { .. }));
}

#[test]
fn a_mute_engine_is_replaced() {
    // Nunca llega a decir que está listo.
    let mut m = music();
    assert!(m.ensure());
    let now = Instant::now();
    m.overdue(now + Duration::from_secs(40));
    assert!(m.engine.is_some());
    m.overdue(now + Duration::from_secs(50));
    assert!(m.engine.is_none());
    assert_eq!(m.phase, Phase::Off);

    // Se queda callado con una orden delante.
    let mut m = ready();
    std::thread::sleep(Duration::from_millis(2));
    m.order(Cmd::Pause);
    m.overdue(Instant::now() + Duration::from_secs(31));
    assert!(m.engine.is_none());
}

#[test]
fn a_stuck_engine_does_not_fill_the_memory() {
    let mut m = ready();
    for _ in 0..5_000 {
        m.order(Cmd::QueueGet);
    }
    let kept = heard().len();
    assert!(kept <= 256, "{kept}");
    let left = m.waiting.drain().len();
    assert!(left <= 256, "{left}");
}

#[test]
fn a_crash_opens_one_engine_and_only_when_it_is_time() {
    let mut m = ready();
    m.play_track(song("a1"), 0);
    sounds(&mut m, "a1", Status::Playing);
    heard();
    // Una lista compartida larga, a medio preguntar, y carátulas en camino.
    let answered = Rc::new(RefCell::new(Vec::new()));
    let seen = answered.clone();
    let many: Vec<String> = (0..30).map(|i| format!("x{i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    m.resolve(songs_of(&many), move |m, found| {
        seen.borrow_mut().push((found.len(), m.away()));
    });
    m.pages.covers.wanted = songs_of(&many).into_iter().map(|t| (t, 48)).collect();
    m.pump();
    let resolving = heard();
    let asked = resolving
        .iter()
        .filter(|o| matches!(o.cmd, Cmd::Resolve { .. }));
    assert_eq!(asked.count(), 4);

    m.fell();
    assert_eq!(opened(), 1, "nada de lo cancelado abre otro");
    assert_eq!(m.phase, Phase::Recovering);
    assert!(m.timers.restart.running());
    assert_eq!(*answered.borrow(), [(0, true)], "se avisa una vez");
    assert!(m.waiting.is_empty());
    m.pump();
    m.order(Cmd::QueueGet);
    assert_eq!(opened(), 1);

    // A su hora vuelve la canción, y con ella lo que faltaba.
    m.play();
    assert_eq!(opened(), 2);
    only(
        &heard(),
        |c| matches!(c, Cmd::Play { track, .. } if track.id == "a1"),
    );
    event(&mut m, Event::Ready { version: 1 });
    assert!(heard().iter().any(|o| matches!(o.cmd, Cmd::Art { .. })));
}

#[test]
fn closing_a_resting_engine_does_not_open_another() {
    let mut m = ready();
    m.resolve(songs_of(&["a1", "b2", "c3", "d4", "e5", "f6"]), |_, _| {});
    m.close_engine();
    assert_eq!((opened(), m.phase), (1, Phase::Off));
}

// ------------------------------------------------------------- páginas

#[test]
fn a_search_that_opens_the_engine_gets_its_answer() {
    let mut m = music();
    m.search(0, "lluvia");
    let first = only(&heard(), |c| matches!(c, Cmd::Search { .. }));
    // Mientras tanto se busca otra cosa: la primera ya no vale.
    m.search(0, "nieve");
    let second = only(&heard(), |c| matches!(c, Cmd::Search { .. }));
    reply(&mut m, first, tracks(&["a1"]));
    assert!(ids(&m, RESULTS).is_empty());
    reply(&mut m, second, tracks(&["b2", "c3"]));
    assert_eq!(ids(&m, RESULTS), ["b2", "c3"]);
}

fn list(count: u32) -> Playlist {
    let text = format!(r#"{{"id":7,"name":"Viaje","count":{count},"dur_ms":0}}"#);
    serde_json::from_str(&text).unwrap()
}

/// La lista 7 abierta, con esas canciones.
fn with_list(list_of: &[&str]) -> Music {
    let mut m = ready();
    m.pages.lists = vec![list(list_of.len() as u32)];
    m.show_list(7);
    let id = only(&heard(), |c| matches!(c, Cmd::PlaylistGet { .. }));
    reply(&mut m, id, tracks(list_of));
    heard();
    m
}

#[test]
fn repeated_songs_are_only_dropped_from_the_list_they_were_seen_in() {
    let mut m = with_list(&["a1", "a1", "b2"]);
    let doubles = |m: &mut Music| {
        m.act("find-repeated", 0, "");
        only(&heard(), |c| matches!(c, Cmd::Duplicates { .. }))
    };
    let found = || Answer::Duplicates {
        groups: vec![vec![0, 1]],
    };
    let id = doubles(&mut m);
    reply(&mut m, id, found());
    assert_eq!(m.pages.doubles, [1]);
    // Se quita la primera a mano: la posición 1 pasa a ser de la otra.
    m.song("list", 0, "remove");
    let cut = only(
        &heard(),
        |c| matches!(c, Cmd::PlaylistRemove { positions, .. } if positions == &[0]),
    );
    m.act("drop-repeated", 0, "");
    m.song("list", 1, "remove");
    assert!(heard().is_empty(), "hasta volver a leerla no se quita nada");
    reply(&mut m, cut, Answer::Playlist(list(2)));
    let get = only(&heard(), |c| matches!(c, Cmd::PlaylistGet { .. }));
    reply(&mut m, get, tracks(&["a1", "b2"]));
    assert_eq!(ids(&m, LIST), ["a1", "b2"]);

    // Una búsqueda de antes del cambio tampoco cuenta.
    let old = doubles(&mut m);
    m.song("list", 1, "remove");
    heard();
    reply(&mut m, old, found());
    assert!(m.pages.doubles.is_empty());
}

#[test]
fn a_list_that_could_not_be_changed_is_read_again() {
    let mut m = with_list(&["a1", "b2"]);
    m.song("list", 0, "remove");
    let cut = only(&heard(), |c| matches!(c, Cmd::PlaylistRemove { .. }));
    refuse(&mut m, cut);
    let get = only(&heard(), |c| matches!(c, Cmd::PlaylistGet { .. }));
    reply(&mut m, get, tracks(&["a1", "b2"]));
    heard();
    m.song("list", 0, "remove");
    only(&heard(), |c| matches!(c, Cmd::PlaylistRemove { .. }));
}

#[test]
fn a_repeated_song_plays_from_its_own_row() {
    let mut m = ready();
    queue(&mut m, &["a1", "b2", "a1", "c3"], 0);
    sounds(&mut m, "a1", Status::Playing);
    let current = |m: &Music| -> Vec<bool> { shown(m, QUEUE).iter().map(|s| s.current).collect() };
    assert_eq!(current(&m), [true, false, false, false]);
    heard();
    m.song("queue", 2, "play");
    only(
        &heard(),
        |c| matches!(c, Cmd::Queue { tracks, index: 2, play: true } if tracks.len() == 4),
    );
    queue(&mut m, &["a1", "b2", "a1", "c3"], 2);
    assert_eq!(current(&m), [false, false, true, false]);
    // Las que no se repiten no mueven la cola.
    m.song("queue", 3, "play");
    only(
        &heard(),
        |c| matches!(c, Cmd::Play { track, .. } if track.id == "c3"),
    );
}

#[test]
fn stations_are_skipped_without_losing_the_place() {
    let mut list = songs_of(&["a1", "r", "b2", "a1"]);
    list[1].source = Source::Radio;
    let (queue, index) = from_here(&list, 3);
    let ids: Vec<&str> = queue.iter().map(|t| t.id.as_str()).collect();
    assert_eq!((ids, index), (vec!["a1", "b2", "a1"], 2));
    assert_eq!(from_here(&list, 0).1, 0);
}

#[test]
fn the_queue_does_not_give_the_answer_away() {
    let mut m = ready();
    queue(&mut m, &["mia1", "mia2"], 0);
    // Se sigue a alguien que juega a adivinar.
    m.guest();
    m.set_mode(Mode::Guess);
    queue(&mut m, &["secreta"], 0);
    sounds(&mut m, "secreta", Status::Playing);
    let rows = shown(&m, QUEUE);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, t!("Adivina la canción"));
    assert_eq!((rows[0].artist.as_str(), rows[0].current), ("", false));
    assert!(ids(&m, QUEUE).is_empty() && m.picks().is_empty());
    heard();
    for action in ["play", "add", "like", "copy", "card", "pick", "remove"] {
        m.song("vote", 0, action);
    }
    assert!(heard().is_empty());
    // Al acabar la ronda se ve cuál era.
    m.set_mode(Mode::Listen);
    assert_eq!(shown(&m, QUEUE)[0].title, "Canción secreta");
    // Quien organiza el juego sigue viendo su propia cola.
    let mut m = ready();
    queue(&mut m, &["mia1", "mia2"], 0);
    m.set_mode(Mode::Guess);
    assert_eq!(ids(&m, QUEUE), ["mia1", "mia2"]);
}

#[test]
fn a_month_never_shows_the_songs_of_another() {
    let mut m = ready();
    m.load_month(2026, 12);
    let id = only(&heard(), |c| matches!(c, Cmd::Stats { .. }));
    let stats = |song_id: &str| {
        Answer::Stats(Stats {
            top_tracks: vec![TopTrack {
                track: song(song_id),
                plays: 3,
                listened_ms: 60_000,
            }],
            ..Default::default()
        })
    };
    reply(&mut m, id, stats("dic"));
    assert_eq!(ids(&m, TOP), ["dic"]);
    heard();
    m.load_month(2026, 11);
    let id = only(&heard(), |c| matches!(c, Cmd::Stats { month: 11, .. }));
    assert!(ids(&m, TOP).is_empty());
    m.act("month-list", 0, "");
    assert!(heard().is_empty(), "aún no hay nada que guardar");
    reply(&mut m, id, stats("nov"));
    heard();
    m.act("month-list", 0, "");
    only(
        &heard(),
        |c| matches!(c, Cmd::PlaylistCreate { tracks, .. } if tracks[0].id == "nov"),
    );
}

#[test]
fn an_import_is_saved_when_the_engine_says_so() {
    let mut m = ready();
    let import = |m: &mut Music| {
        m.imported(Import {
            name: "Viaje".into(),
            total: 2,
            read: 2,
            found: songs_of(&["a1"]),
            missing: vec![Missing {
                title: "Otra".into(),
                artist: String::new(),
            }],
            playlist: None,
        });
        heard();
    };
    let save = |m: &mut Music| {
        m.act("save-import", 0, "");
        heard()
    };
    let create = |c: &Cmd| matches!(c, Cmd::PlaylistCreate { .. });
    import(&mut m);
    let id = only(&save(&mut m), create);
    assert_eq!(m.pages.saved, Save::Going);
    assert!(
        save(&mut m).is_empty(),
        "un doble clic no la guarda dos veces"
    );
    refuse(&mut m, id);
    assert_eq!(m.pages.saved, Save::No);
    // Se puede reintentar, y ahora sí.
    let id = only(&save(&mut m), create);
    reply(&mut m, id, Answer::Playlist(list(1)));
    assert_eq!(m.pages.saved, Save::Done);
    // La confirmación de una no marca como guardada la siguiente.
    import(&mut m);
    let id = only(&save(&mut m), create);
    import(&mut m);
    reply(&mut m, id, Answer::Playlist(list(1)));
    assert_eq!(m.pages.saved, Save::No);
}
