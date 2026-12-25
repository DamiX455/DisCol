//! El catálogo: pregunta a la vez a MusicBrainz, a ListenBrainz, a Apple, a las
//! fuentes libres y al disco, y lo junta en una sola lista. Cada uno va por su
//! carril: si uno falla o tarda, lo de los demás sale igual.

pub mod apple;
mod brainz;
pub mod links;
mod listen;
pub mod merge;
mod photo;
mod version;
#[cfg(test)]
mod whole;

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{Scope, ScopedJoinHandle};
use std::time::{Duration, Instant};

use lily_proto::{
    Album, AlbumCard, AlbumKind, Answer, Artist, ArtistCard, Code, Down, Fault, Filters, Found,
    Fresh, ListCard, Plays, Query, Service, Site, Song, Source, Version, What, plain, valid_mbid,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use self::links::Kind;
use self::merge::{Ask, Row, attach, merge};
use crate::mock;
use crate::net::{Net, Result, Wait};
use crate::sources::{Sources, audius};
use crate::text::{self, fold};

/// Lo que se espera antes de preguntar fuera: quien escribe deprisa no manda
/// una pregunta por letra.
const PAUSE: Duration = Duration::from_millis(250);
const BLINK: Duration = Duration::from_millis(50);
/// Entre un aviso y el siguiente: que la lista no baile.
const CALM: Duration = Duration::from_millis(400);
/// Con esto se da por hecho que ya no se escribe.
const STILL: Duration = Duration::from_millis(900);
/// Lo que puede tardar una búsqueda, en segundos.
const SEARCH: u64 = 11;
/// Peticiones a la vez a un mismo servicio.
const EACH: u32 = 2;

// Cuánto vale lo guardado, en segundos.
const DAY: i64 = 86_400;
const WEEK: i64 = 7 * DAY;

#[derive(Clone)]
struct Settings {
    on: bool,
    services: Vec<Service>,
    country: String,
    previews: bool,
}

impl Settings {
    fn apple(&self) -> bool {
        self.on && (self.previews || self.services.contains(&Service::AppleMusic))
    }
}

/// A quién se pregunta.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lane {
    Brainz,
    Apple,
    Free(Source),
}

impl Lane {
    fn place(self) -> usize {
        match self {
            Self::Brainz => 0,
            Self::Apple => 1,
            Self::Free(source) => 2 + source as usize,
        }
    }

    fn who(self) -> &'static str {
        match self {
            Self::Brainz => "MusicBrainz",
            Self::Apple => "Apple Music",
            Self::Free(source) => match source {
                Source::Audius => "Audius",
                Source::Jamendo => "Jamendo",
                Source::Archive => "Internet Archive",
                Source::Radio => "Radio Browser",
                Source::Local => "LilyMusic",
                Source::Ccmixter => "ccMixter",
                Source::Commons => "Wikimedia Commons",
                Source::Funkwhale => "Funkwhale",
                Source::Preview => "Apple Music",
            },
        }
    }
}

/// Lo que trae un carril. El número es cuánto se conoce, de 0 a 1.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Haul {
    pub rows: Vec<Row>,
    pub artists: Vec<(f32, ArtistCard)>,
    pub albums: Vec<(f32, AlbumCard)>,
    pub lists: Vec<ListCard>,
}

impl Haul {
    fn is_empty(&self) -> bool {
        self.rows.is_empty()
            && self.artists.is_empty()
            && self.albums.is_empty()
            && self.lists.is_empty()
    }
}

type Hauls = BTreeMap<Lane, Haul>;
type Lost<T> = std::result::Result<T, Down>;

enum Part {
    /// Lo que va hasta ahora: sustituye a lo anterior de ese carril.
    Haul(Haul),
    End(Option<Down>),
}

pub struct Catalog {
    sources: Arc<Sources>,
    settings: Mutex<Settings>,
    /// La última búsqueda: las demás ya no hacen falta.
    last: Arc<AtomicU64>,
    busy: [AtomicU32; 11],
}

/// Un sitio en un carril, hasta que se suelta.
struct Slot<'a>(&'a AtomicU32);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn down(who: &str) -> impl Fn(Fault) -> Down {
    let who = who.to_owned();
    move |fault| Down {
        who: who.clone(),
        fault,
    }
}

fn late() -> Fault {
    Fault::new(Code::Timeout, "El servicio tardó demasiado.")
}

fn off() -> Fault {
    Fault::new(Code::Disabled, "El catálogo está apagado.")
}

/// Un hilo que no llegó a dar nada.
fn broken<T>(who: &str) -> Lost<T> {
    let fault = Fault::new(Code::Internal, "Algo falló dentro del motor.");
    Err(down(who)(fault))
}

/// Qué clase de disco es, con los nombres de MusicBrainz.
pub fn kind(primary: Option<&str>, secondary: Option<&str>) -> AlbumKind {
    match secondary {
        Some("Live") => AlbumKind::Live,
        Some("Compilation") => AlbumKind::Compilation,
        Some("Remix" | "DJ-mix") => AlbumKind::Remix,
        Some("Soundtrack") => AlbumKind::Soundtrack,
        None | Some("" | "Mixtape/Street") => match primary {
            None | Some("Album") => AlbumKind::Album,
            Some("EP") => AlbumKind::Ep,
            Some("Single") => AlbumKind::Single,
            _ => AlbumKind::Other,
        },
        _ => AlbumKind::Other,
    }
}

/// El primero que es un género de verdad: la gente etiqueta con cualquier cosa.
pub fn genre<'a>(tags: impl IntoIterator<Item = &'a str>) -> String {
    const KNOWN: [&str; 74] = [
        "rock",
        "pop",
        "hip hop",
        "rap",
        "trap",
        "reggaeton",
        "reggae",
        "dancehall",
        "ska",
        "salsa",
        "bachata",
        "merengue",
        "cumbia",
        "vallenato",
        "bolero",
        "ranchera",
        "corrido",
        "corridos",
        "mariachi",
        "banda",
        "norteno",
        "tango",
        "flamenco",
        "latin",
        "bossa nova",
        "samba",
        "mpb",
        "sertanejo",
        "funk",
        "soul",
        "r b",
        "disco",
        "house",
        "techno",
        "trance",
        "dubstep",
        "drum and bass",
        "electronic",
        "electronica",
        "electropop",
        "edm",
        "dance",
        "synthpop",
        "britpop",
        "ambient",
        "lo fi",
        "chillout",
        "downtempo",
        "trip hop",
        "shoegaze",
        "jazz",
        "swing",
        "blues",
        "country",
        "folk",
        "singer songwriter",
        "indie",
        "alternative",
        "punk",
        "emo",
        "grunge",
        "metal",
        "hardcore",
        "classical",
        "opera",
        "baroque",
        "gospel",
        "christian",
        "soundtrack",
        "k pop",
        "j pop",
        "afrobeat",
        "afrobeats",
        "world",
    ];
    let good = |tag: &&str| {
        let tag = fold(tag);
        KNOWN.iter().any(|k| text::contains(&tag, k))
    };
    tags.into_iter()
        .find(good)
        .map(Into::into)
        .unwrap_or_default()
}

/// Cuánto se conoce algo por las veces que se oyó, de 0 a 1.
pub fn heard(listens: u64, most: f32) -> f32 {
    ((listens as f32).ln_1p() / most.ln_1p()).min(1.)
}

/// La canción lista para enseñar.
fn finish(row: Row, now: &Settings) -> Song {
    let sold = row.sold();
    let mut song = row.song.clean();
    links::tidy(&mut song, &now.services, &now.country, now.previews, sold);
    song
}

/// Junta las tarjetas repetidas y las pone de mejor a peor. `join` dice si dos
/// son la misma y, si lo son, completa la primera.
fn best<C>(
    cards: impl IntoIterator<Item = (f32, C)>,
    like: impl Fn(&C) -> f32,
    join: impl Fn(&mut C, &C) -> bool,
) -> Vec<C> {
    let mut all: Vec<(f32, C)> = Vec::new();
    for (known, card) in cards {
        let like = like(&card);
        if like < 0.5 {
            continue;
        }
        let score = like + 0.6 * known;
        let same = all
            .iter_mut()
            .find_map(|(old, mine)| join(mine, &card).then_some(old));
        match same {
            Some(old) => *old = old.max(score),
            None => all.push((score, card)),
        }
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.into_iter().map(|(_, card)| card).collect()
}

fn fill(mine: &mut String, other: &str) {
    if mine.is_empty() {
        other.clone_into(mine);
    }
}

fn join_artists(mine: &mut ArtistCard, other: &ArtistCard) -> bool {
    if mine.id != other.id {
        return false;
    }
    fill(&mut mine.note, &other.note);
    fill(&mut mine.country, &other.country);
    fill(&mut mine.art, &other.art);
    true
}

fn join_albums(mine: &mut AlbumCard, other: &AlbumCard) -> bool {
    let named = |c: &AlbumCard| (text::title(&c.title), text::artist(&c.artist), c.kind);
    let same = if mine.id.is_empty() || other.id.is_empty() {
        named(mine) == named(other)
    } else {
        mine.id == other.id
    };
    if same {
        fill(&mut mine.id, &other.id);
        fill(&mut mine.artist_id, &other.artist_id);
        fill(&mut mine.date, &other.date);
        fill(&mut mine.art, &other.art);
        for site in &other.sites {
            links::add(&mut mine.sites, site.clone());
        }
    }
    same
}

/// Un hilo con poca pila que acaba antes que quien lo lanza.
fn beside<'s, T: Send + 's>(
    scope: &'s Scope<'s, '_>,
    run: impl FnOnce() -> T + Send + 's,
) -> Option<ScopedJoinHandle<'s, T>> {
    let thread = std::thread::Builder::new().stack_size(512 * 1024);
    thread.spawn_scoped(scope, run).ok()
}

fn joined<T>(thread: Option<ScopedJoinHandle<T>>) -> Option<T> {
    thread?.join().ok()
}

/// Uno que sigue aunque ya no se le espere: lo que llegue tarde queda guardado
/// para la próxima vez.
fn later<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (tx, answer) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("lily-aparte".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let _ = tx.send(run());
        });
    answer
}

/// Lo que MusicBrainz sabe de un artista.
#[derive(Default, Serialize, Deserialize)]
struct Career {
    about: listen::About,
    country: String,
    albums: Vec<AlbumCard>,
}

impl Catalog {
    pub fn new(sources: Arc<Sources>) -> Self {
        Self {
            sources,
            settings: Mutex::new(Settings {
                on: true,
                services: Service::ALL.to_vec(),
                country: "US".into(),
                previews: false,
            }),
            last: Arc::default(),
            busy: Default::default(),
        }
    }

    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Settings {
        self.settings().clone()
    }

    fn net(&self) -> &Net {
        &self.sources.net
    }

    pub fn config(
        &self,
        on: Option<bool>,
        services: Option<Vec<Service>>,
        country: Option<String>,
        previews: Option<bool>,
    ) -> Result<Answer> {
        let mut now = self.settings();
        if let Some(country) = country {
            if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(Fault::new(Code::Invalid, "Ese país no es válido."));
            }
            now.country = country.to_ascii_uppercase();
        }
        if let Some(mut services) = services {
            services.sort();
            services.dedup();
            now.services = services;
        }
        now.on = on.unwrap_or(now.on);
        now.previews = previews.unwrap_or(now.previews);
        let pieces = (now.on && now.previews).then(|| now.country.clone());
        self.sources.set_previews(pieces);
        Ok(Answer::Done)
    }

    /// Llega la búsqueda `id`: las de antes se paran en cuanto lo ven.
    pub fn turn(&self, id: u64) {
        self.last.store(id, Ordering::Release);
    }

    /// Lo guardado con ese nombre si no es viejo; si no, lo que dé `ask`. Si
    /// falla, vale lo viejo.
    fn kept<T: Serialize + DeserializeOwned, E>(
        &self,
        key: &str,
        age: i64,
        ask: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let key = format!("1|{key}");
        let db = &self.sources.db;
        let old: Option<(T, i64)> = db
            .cached(&key)
            .and_then(|(data, age)| Some((serde_json::from_slice(&data).ok()?, age)));
        match old {
            Some((value, past)) if (0..age).contains(&past) => Ok(value),
            old => match ask() {
                Ok(value) => {
                    if let Ok(data) = serde_json::to_vec(&value) {
                        db.cache(&key, &data);
                    }
                    Ok(value)
                }
                Err(e) => old.map(|(value, _)| value).ok_or(e),
            },
        }
    }

    fn enter(&self, lane: Lane, wait: &Wait) -> Option<Slot<'_>> {
        let busy = &self.busy[lane.place()];
        let more = |n: u32| (n < EACH).then_some(n + 1);
        while busy
            .try_update(Ordering::AcqRel, Ordering::Acquire, more)
            .is_err()
        {
            if !wait.sleep(BLINK) {
                return None;
            }
        }
        Some(Slot(busy))
    }

    // ---- Buscar

    /// `tell` recibe lo que va cada vez que contesta alguien.
    pub fn search(self: &Arc<Self>, id: u64, query: Query, tell: &dyn Fn(Found)) -> Result<Answer> {
        let wait = Wait::secs(SEARCH).turn(&self.last, id);
        let now = self.now();
        let ask = Ask::new(query);
        if wait.dropped() {
            return Ok(Answer::Cancelled);
        }
        if let Some((kind, urls)) = links::pasted(&ask.query.text) {
            return self.pasted(kind, &urls, &ask, &wait, &now, tell);
        }
        self.find(ask, &wait, &now, None, tell)
    }

    fn lanes(&self, kind: What, now: &Settings) -> Vec<Lane> {
        let mut lanes = Vec::new();
        if now.on && kind != What::List {
            lanes.push(Lane::Brainz);
            if now.apple() {
                lanes.push(Lane::Apple);
            }
        }
        let free = self.sources.active().into_iter();
        match kind {
            // El disco va antes que nadie, y las emisoras no son canciones.
            What::Any | What::Song => lanes.extend(
                free.filter(|s| !matches!(s, Source::Radio | Source::Local))
                    .map(Lane::Free),
            ),
            What::List => lanes.extend(free.filter(|s| *s == Source::Audius).map(Lane::Free)),
            What::Artist | What::Album => {}
        }
        lanes
    }

    /// `linked` es la canción de un enlace pegado: va la primera.
    fn find(
        self: &Arc<Self>,
        ask: Ask,
        wait: &Wait,
        now: &Settings,
        linked: Option<Row>,
        tell: &dyn Fn(Found),
    ) -> Result<Answer> {
        if ask.query.text.is_empty() {
            return Ok(Answer::Catalog(Found::default()));
        }
        let ask = Arc::new(ask);
        let mine = self.mine(&ask);
        let more = |hauls: &Hauls| {
            let all = std::iter::once(&mine).chain(hauls.values());
            compose(&ask, all, linked.as_ref(), now)
        };
        let first = more(&Hauls::new());
        if first.total > 0 {
            tell(first);
        }
        if !wait.sleep(PAUSE) {
            return Ok(Answer::Cancelled);
        }
        let lanes = self.lanes(ask.query.kind, now);
        let each = |hauls: &Hauls| tell(more(hauls));
        let Some((hauls, errors)) = self.gather(lanes, &ask, wait, now, each) else {
            return Ok(Answer::Cancelled);
        };
        let mut found = more(&hauls);
        found.errors = errors;
        if now.on && now.services.contains(&Service::Spotify) && !self.sources.mock {
            let mut songs: Vec<&mut Song> = found.songs.iter_mut().collect();
            // Es un extra: si no, se busca al pulsar.
            let wait = wait.at_most(3);
            let _ = listen::exact(
                self.net(),
                &wait,
                &mut songs,
                Service::Spotify,
                &now.country,
            );
        }
        if wait.dropped() {
            return Ok(Answer::Cancelled);
        }
        Ok(Answer::Catalog(found))
    }

    /// Lo que ya está en este equipo, sin preguntar a nadie.
    fn mine(&self, ask: &Ask) -> Haul {
        let mut haul = Haul::default();
        match ask.query.kind {
            What::Any | What::Song => {
                let hits = self.sources.hits(Source::Local, &ask.query.text, 50, 0);
                haul.rows = hits.into_iter().flatten().map(Row::from).collect();
            }
            What::List => {
                let lists = self.sources.db.playlists().unwrap_or_default().into_iter();
                haul.lists = lists
                    .filter(|l| ask.named(&l.name, "") >= 0.5)
                    .map(|l| ListCard {
                        source: Source::Local,
                        id: l.id.to_string(),
                        name: l.name,
                        owner: String::new(),
                        count: l.count,
                    })
                    .collect();
            }
            _ => {}
        }
        haul
    }

    /// Pregunta a todos a la vez y avisa con `each` según contestan. `None` si
    /// llegó otra búsqueda. Los hilos no se esperan: lo que quede a medias
    /// acaba solo, y si vale se guarda para la próxima.
    fn gather(
        self: &Arc<Self>,
        lanes: Vec<Lane>,
        ask: &Arc<Ask>,
        wait: &Wait,
        now: &Settings,
        each: impl Fn(&Hauls),
    ) -> Option<(Hauls, Vec<Down>)> {
        let (tx, rx) = mpsc::channel();
        for lane in &lanes {
            let (me, ask, wait, now, tx, lane) = (
                self.clone(),
                ask.clone(),
                wait.clone(),
                now.clone(),
                tx.clone(),
                *lane,
            );
            let run = move || {
                let Some(_slot) = me.enter(lane, &wait) else {
                    return;
                };
                let part = |haul| {
                    let _ = tx.send((lane, Part::Haul(haul)));
                };
                let end = match me.fetch(lane, &ask, &wait, &now, &part) {
                    Ok(haul) => {
                        part(haul);
                        None
                    }
                    Err(down) => Some(down),
                };
                let _ = tx.send((lane, Part::End(end)));
            };
            // Si no se puede, se nota abajo: ese carril no termina.
            let _ = std::thread::Builder::new()
                .name("lily-carril".into())
                .stack_size(512 * 1024)
                .spawn(run);
        }
        drop(tx);
        let (mut left, mut hauls, mut errors) = (lanes, Hauls::new(), Vec::new());
        let (mut news, mut told) = (false, None::<Instant>);
        while !left.is_empty() {
            if wait.dropped() {
                return None;
            }
            match rx.recv_timeout(BLINK) {
                Ok((lane, Part::Haul(haul))) => {
                    news |= !haul.is_empty() || hauls.contains_key(&lane);
                    hauls.insert(lane, haul);
                }
                Ok((lane, Part::End(down))) => {
                    left.retain(|l| *l != lane);
                    errors.extend(down);
                }
                Err(RecvTimeoutError::Timeout) if !wait.left().is_zero() => {}
                Err(_) => break,
            }
            // Los que contestan casi a la vez salen en un solo aviso, y lo
            // último sale en la respuesta.
            if news && !left.is_empty() && told.is_none_or(|t| t.elapsed() >= CALM) {
                each(&hauls);
                (news, told) = (false, Some(Instant::now()));
            }
        }
        errors.extend(left.iter().map(|lane| down(lane.who())(late())));
        let mut seen = HashSet::new();
        errors.retain(|d: &Down| seen.insert(d.who.clone()));
        Some((hauls, errors))
    }

    /// Lo que un servicio tiene de una búsqueda. `part` enseña lo que ya se
    /// sabe mientras llega el resto.
    fn fetch(
        &self,
        lane: Lane,
        ask: &Ask,
        wait: &Wait,
        now: &Settings,
        part: &dyn Fn(Haul),
    ) -> Lost<Haul> {
        if self.sources.mock {
            return Ok(mock::haul(lane, ask));
        }
        let (net, kind, filters) = (self.net(), ask.query.kind, &ask.query.filters);
        // «Suena aquí» no cambia lo que se pregunta: sale de la caché.
        let filtered = Filters {
            full: false,
            ..filters.clone()
        } != Filters::default();
        let raw = &ask.query.text;
        let text = if ask.text.is_empty() { raw } else { &ask.text };
        match lane {
            Lane::Free(source) => {
                let ask = || -> Result<Haul> {
                    // Deja preguntar muy poco: no se gasta en medias palabras.
                    if source == Source::Commons && !wait.sleep(STILL) {
                        return Err(late());
                    }
                    if kind == What::List {
                        let lists = audius::lists(net, raw, 30)?;
                        return Ok(Haul {
                            lists,
                            ..Haul::default()
                        });
                    }
                    let hits = self.sources.hits(source, raw, 30, 0)?;
                    Ok(Haul {
                        rows: hits.into_iter().map(Row::from).collect(),
                        ..Haul::default()
                    })
                };
                // Las condiciones de Jamendo no dejan guardar sus respuestas, y
                // el disco ya está aquí.
                let found = if matches!(source, Source::Jamendo | Source::Local) {
                    ask()
                } else {
                    let what = if kind == What::List { "listas" } else { "" };
                    self.kept(&format!("libre|{}|{what}|{text}", source.name()), DAY, ask)
                };
                found.map_err(down(lane.who()))
            }
            Lane::Apple if kind == What::Album => {
                let key = format!("apple-discos|{}|{text}", now.country);
                let haul = |cards: Vec<AlbumCard>| Haul {
                    albums: (0..).map(|i| 0.9 - 0.03 * i as f32).zip(cards).collect(),
                    ..Haul::default()
                };
                let cards = self.kept(&key, DAY, || {
                    let list = apple::albums(net, wait, raw, &now.country);
                    let list = list.map_err(down(lane.who()))?.into_iter();
                    let mut cards: Vec<AlbumCard> = list.map(|(card, _)| card).collect();
                    part(haul(cards.clone()));
                    // Sus carátulas no se pueden usar: hay que saber cuál es.
                    let known = brainz::identify(net, &wait.at_most(9), &mut cards);
                    known.map_err(down("MusicBrainz")).map(|()| cards)
                })?;
                Ok(haul(cards))
            }
            Lane::Apple => {
                let limit = if filtered { 100 } else { 50 };
                let key = format!("apple|{}|{limit}|{text}", now.country);
                let rows = self.kept(&key, DAY, || -> Lost<Vec<Row>> {
                    let songs = apple::songs(net, wait, raw, &now.country, limit);
                    let mut rows = songs.map_err(down(lane.who()))?;
                    if kind != What::Artist {
                        part(Haul {
                            rows: rows.clone(),
                            ..Haul::default()
                        });
                    }
                    let known = listen::identify(net, wait, &mut rows)
                        .and_then(|()| listen::popularity(net, wait, &mut rows))
                        .and_then(|()| listen::details(net, wait, &mut rows));
                    // Lo que se haya completado hasta el fallo también vale.
                    if known.is_err() && kind != What::Artist {
                        part(Haul {
                            rows: rows.clone(),
                            ..Haul::default()
                        });
                    }
                    known.map_err(down("ListenBrainz"))?;
                    Ok(rows)
                })?;
                if kind != What::Artist {
                    return Ok(Haul {
                        rows,
                        ..Haul::default()
                    });
                }
                let cards = ask.artists(&ask.sort(merge(rows)).0);
                let places = (0..).map(|i| 0.9 - 0.1 * i as f32);
                Ok(Haul {
                    artists: places.zip(cards).collect(),
                    ..Haul::default()
                })
            }
            // Solo signos: su buscador no los entiende.
            Lane::Brainz if ask.text.is_empty() => Ok(Haul::default()),
            Lane::Brainz => {
                let (lost, uncounted) = (down(lane.who()), down("ListenBrainz"));
                let short = wait.at_most(9);
                match kind {
                    What::Artist => self.kept(&format!("mb-artistas|{text}"), 3 * DAY, || {
                        let cards = brainz::artists(net, &short, text).map_err(lost)?;
                        let ids: Vec<String> = cards.iter().map(|c| c.id.clone()).collect();
                        let counts = listen::popular(net, wait, "artist", &ids);
                        let known =
                            |id: &str| counts.as_ref().ok().and_then(|c| c.get(id).copied());
                        let score = |c: &ArtistCard| heard(known(&c.id).unwrap_or(0), 5e8);
                        let haul = Haul {
                            artists: cards.into_iter().map(|c| (score(&c), c)).collect(),
                            ..Haul::default()
                        };
                        part(haul.clone());
                        counts.map_err(uncounted)?;
                        Ok(haul)
                    }),
                    What::Album => self.kept(&format!("mb-discos|{text}"), 3 * DAY, || {
                        let cards = brainz::albums(net, &short, text).map_err(lost)?;
                        let ids: Vec<String> = cards.iter().map(|c| c.id.clone()).collect();
                        let counts = listen::popular(net, wait, "release-group", &ids);
                        let known =
                            |id: &str| counts.as_ref().ok().and_then(|c| c.get(id).copied());
                        let score = |c: &AlbumCard| heard(known(&c.id).unwrap_or(0), 5e7);
                        let haul = Haul {
                            albums: cards.into_iter().map(|c| (score(&c), c)).collect(),
                            ..Haul::default()
                        };
                        part(haul.clone());
                        counts.map_err(uncounted)?;
                        Ok(haul)
                    }),
                    _ => {
                        let when = (filters.year_from, filters.year_to);
                        let key = format!("mb|{when:?}|{}|{text}", fold(&filters.genre));
                        self.kept(&key, 3 * DAY, || {
                            let rows = brainz::songs(net, &short, text, filters);
                            let mut haul = Haul {
                                rows: rows.map_err(lost)?,
                                ..Haul::default()
                            };
                            let counted = listen::popularity(net, wait, &mut haul.rows);
                            if counted.is_err() {
                                part(haul.clone());
                            }
                            counted.map_err(uncounted)?;
                            // Las cien que se llaman igual no las quiere nadie.
                            haul.rows.sort_by_key(|r| Reverse(r.listens));
                            haul.rows.truncate(60);
                            Ok(haul)
                        })
                    }
                }
            }
        }
    }

    // ---- Un enlace pegado

    fn pasted(
        self: &Arc<Self>,
        kind: Kind,
        urls: &[String],
        ask: &Ask,
        wait: &Wait,
        now: &Settings,
        tell: &dyn Fn(Found),
    ) -> Result<Answer> {
        if kind == Kind::List {
            return Err(Fault::new(
                Code::Unsupported,
                "Eso es una lista entera: hay que importarla.",
            ));
        }
        if self.sources.mock {
            let mut found = mock::linked(kind);
            found.songs = self.ready(found.songs, now);
            return Ok(Answer::Catalog(found));
        }
        if !now.on {
            return Err(off());
        }
        let net = self.net();
        let url = urls.first().map(String::as_str).unwrap_or_default();
        let at_link = || {
            self.kept(&format!("enlace|{url}"), WEEK, || {
                brainz::at_link(net, wait, kind, urls)
            })
        };
        let mut found = Found {
            total: 1,
            from_link: true,
            ..Found::default()
        };
        match kind {
            Kind::Song => {
                let mut one = match links::apple_id(url).filter(|_| now.apple()) {
                    Some(number) => {
                        // Cada país tiene los suyos.
                        let country = url.split('/').nth(3).unwrap_or(&now.country);
                        let country = country.to_ascii_uppercase();
                        let mut one = [apple::song(net, wait, number, &country)?];
                        let _ = listen::identify(net, wait, &mut one);
                        let _ = listen::details(net, wait, &mut one);
                        one
                    }
                    None => {
                        let mut row = Row::default();
                        row.song.id = at_link()?;
                        let mut one = [row];
                        listen::details(net, wait, &mut one)?;
                        one
                    }
                };
                let row = std::mem::take(&mut one[0]).ready();
                if row.song.title.is_empty() {
                    return Err(Fault::new(
                        Code::NotFound,
                        "Ese enlace no está en el catálogo.",
                    ));
                }
                // Y dónde más está: puede que aquí suene entera.
                let query = Query {
                    text: format!("{} {}", row.song.title, row.song.artist),
                    kind: What::Song,
                    ..ask.query.clone()
                };
                // Saber qué canción es pudo gastar casi todo el plazo.
                let wait = wait.again(SEARCH);
                let answer = self.find(Ask::new(query), &wait, now, Some(row), tell)?;
                Ok(match answer {
                    Answer::Catalog(mut found) => {
                        found.from_link = true;
                        Answer::Catalog(found)
                    }
                    other => other,
                })
            }
            Kind::Artist => {
                let id = at_link()?;
                let about = listen::artist(net, wait, &id)?;
                found.artists = vec![ArtistCard {
                    id,
                    name: about.name,
                    ..ArtistCard::default()
                }];
                Ok(Answer::Catalog(found))
            }
            _ => {
                let (album, _) = brainz::release(net, wait, &at_link()?)?;
                found.albums = vec![album.card];
                Ok(Answer::Catalog(found))
            }
        }
    }

    fn ready(&self, songs: Vec<Song>, now: &Settings) -> Vec<Song> {
        songs
            .into_iter()
            .map(|s| finish(Row::from(s), now))
            .collect()
    }

    // ---- Una canción

    /// Lo que falta de una canción: quién es, de cuándo y dónde está.
    fn complete(&self, row: &mut Row, wait: &Wait, now: &Settings) -> Result<()> {
        let song = &row.song;
        if song.title.is_empty() || song.artist.is_empty() {
            return Ok(());
        }
        let key = if song.id.is_empty() {
            let version = song.version;
            format!("cancion|{}|{}|{version:?}|{}", row.name, row.by, row.tag)
        } else {
            format!("cancion|{}", song.id)
        };
        let net = self.net();
        let found: Row = self.kept(&key, WEEK, || {
            let song = Song {
                id: song.id.clone(),
                title: song.title.clone(),
                artist: song.artist.clone(),
                note: song.note.clone(),
                version: song.version,
                ..Song::default()
            };
            let mut one = [Row::from(song)];
            listen::identify(net, wait, &mut one)?;
            listen::details(net, wait, &mut one)?;
            let [mut row] = one;
            for service in [Service::Spotify, Service::AppleMusic] {
                if now.services.contains(&service) {
                    let mut songs = [&mut row.song];
                    let _ = listen::exact(net, wait, &mut songs, service, &now.country);
                }
            }
            Ok(row)
        })?;
        if !found.song.id.is_empty() {
            row.join(found.ready());
        }
        Ok(())
    }

    /// Todo lo que se sabe de una canción. Contesta aunque falle la red.
    pub fn song(&self, song: Song) -> Song {
        let now = self.now();
        let mut song = song.clean();
        for site in &mut song.sites {
            if let Site::Here { track, rights } = site
                && rights.is_empty()
            {
                *rights = self.sources.rights(track).unwrap_or_default();
            }
        }
        let radio = song.track().is_some_and(|t| t.source == Source::Radio);
        let doubt = song.doubt;
        let mut row = Row::from(song);
        if self.sources.mock {
            mock::complete(&mut row.song);
        } else if now.on && !radio {
            let _ = self.complete(&mut row, &Wait::secs(6), &now);
        }
        row.song.doubt = doubt;
        finish(row, &now)
    }

    /// El enlace para abrirla en un servicio: el suyo o el de su buscador.
    pub fn open_link(&self, song: Song, service: Service) -> Result<Answer> {
        let now = self.now();
        let mut row = Row::from(song.clean());
        if row.song.title.is_empty() {
            return Err(Fault::new(Code::Invalid, "Esa canción no es válida."));
        }
        let exact = |song: &Song| {
            let link = song.link(service).filter(|(_, exact)| *exact);
            link.map(|(url, _)| url.to_owned())
        };
        let mut url = exact(&row.song);
        if url.is_none() && now.on && !self.sources.mock {
            let (net, wait) = (self.net(), Wait::secs(4));
            let done = self.complete(&mut row, &wait, &now);
            if done.is_err() && !row.song.id.is_empty() {
                let sites = brainz::links_of(net, &wait, &row.song.id);
                for site in sites.unwrap_or_default() {
                    links::add(&mut row.song.sites, site);
                }
            }
            url = exact(&row.song);
            if url.is_none() && service == Service::AppleMusic && now.apple() {
                let text = format!("{} {}", row.song.title, row.song.artist);
                let rows = apple::songs(net, &wait, &text, &now.country, 10).unwrap_or_default();
                url = rows
                    .iter()
                    .find(|r| r.alike(&row))
                    .and_then(|r| exact(&r.song));
            }
        }
        let (url, exact) = match url {
            Some(url) => (url, true),
            None => {
                let text = format!("{} {}", row.song.title, row.song.artist);
                (links::search(service, &text, &now.country), false)
            }
        };
        Ok(Answer::OpenLink {
            service,
            url,
            exact,
        })
    }

    // ---- Un artista

    pub fn artist(self: &Arc<Self>, id: &str, name: &str) -> Result<Answer> {
        let (now, wait) = (self.now(), Wait::secs(14));
        let name = plain(name, 200);
        if !now.on && name.is_empty() {
            return Err(off());
        }
        // Apagado no se pregunta por nadie: queda lo que suena aquí.
        let mut id = if now.on && valid_mbid(id) { id } else { "" }.to_owned();
        if id.is_empty() && name.is_empty() {
            return Err(Fault::new(Code::Invalid, "Falta decir qué artista."));
        }
        if self.sources.mock {
            let mut page = mock::artist(&name);
            page.top = self.ready(page.top, &now);
            links::places(&mut page.sites, &name, &now.services, &now.country);
            return Ok(Answer::Artist(page));
        }
        let net = self.net();
        let mut errors = Vec::new();
        // Lo que sale al buscarlo por su nombre.
        let songs = |name: &str, lanes: Vec<Lane>, seconds| {
            let ask = Arc::new(Ask::new(Query {
                text: name.to_owned(),
                kind: What::Song,
                ..Query::default()
            }));
            self.gather(lanes, &ask, &wait.at_most(seconds), &now, |_| {})
                .unwrap_or_default()
        };
        if id.is_empty() && now.on {
            // Por sus canciones se sabe quién es: MusicBrainz se satura.
            let by = text::artist(&name);
            let sold = now.apple().then(|| songs(&name, vec![Lane::Apple], 5));
            let mut mine = Vec::new();
            for haul in sold.iter().flat_map(|(hauls, _)| hauls.values()) {
                mine.extend(haul.rows.iter().filter(|r| r.by == by));
            }
            let known = mine
                .iter()
                .map(|r| &r.song.artist_id)
                .find(|id| !id.is_empty());
            id = known.cloned().unwrap_or_default();
            // Si no vende nada, no hay más que buscar.
            let nobody = mine.is_empty() && sold.is_some_and(|(_, lost)| lost.is_empty());
            if id.is_empty() && !nobody {
                match self.artist_named(&name, &wait.at_most(5)) {
                    Ok(found) => id = found,
                    Err(down) => errors.push(down),
                }
            }
        }
        // Todo a la vez: que uno lento no retrase a los otros.
        let began = Instant::now();
        let career = (!id.is_empty()).then(|| {
            let (me, id) = (self.clone(), id.clone());
            later(move || me.career(&id))
        });
        let short = wait.at_most(8);
        let photo = |code: &str| {
            let ask = || photo::of(net, &short, code);
            let kept = || self.kept(&format!("foto|{code}"), 30 * DAY, ask).ok();
            (!code.is_empty()).then(kept)?
        };
        let who = || -> (Lost<listen::About>, Option<(String, String)>) {
            if id.is_empty() {
                return (Ok(listen::About::default()), None);
            }
            let ask = || listen::artist(net, &short, &id);
            let about = self.kept(&format!("artista|{id}"), WEEK, ask);
            let image = about.as_ref().ok().and_then(|a| photo(&a.wikidata));
            (about.map_err(down("ListenBrainz")), image)
        };
        // Sin Apple no hay quien ponga en orden sus canciones.
        let own = || -> Vec<Row> {
            if id.is_empty() || now.apple() {
                return Vec::new();
            }
            let ask = || -> Result<_> {
                let mut rows = brainz::songs_of(net, &short, &id)?;
                listen::popularity(net, &short, &mut rows)?;
                Ok(rows)
            };
            self.kept(&format!("suyas|{id}"), WEEK, ask)
                .unwrap_or_default()
        };
        let free = self.sources.active().into_iter();
        let free = free.filter(|s| *s != Source::Radio).map(Lane::Free);
        let lanes: Vec<Lane> = now
            .apple()
            .then_some(Lane::Apple)
            .into_iter()
            .chain(free)
            .collect();
        // Sin su nombre no se pueden pedir sus canciones: eso va antes.
        let first = name.is_empty().then(who);
        let named = first.as_ref().and_then(|(about, _)| about.as_ref().ok());
        let named = named.map_or(&name, |about| &about.name).clone();
        let (own, second, (hauls, lost)) = std::thread::scope(|scope| {
            let own = beside(scope, own);
            let second = first.is_none().then(|| beside(scope, who));
            let songs = if named.is_empty() {
                Default::default()
            } else {
                songs(&named, lanes, 8)
            };
            (joined(own), second.and_then(joined), songs)
        });
        errors.extend(lost);
        // Es el que más tarda. Sin él hay página, salvo que falte hasta el nombre.
        let patience = Duration::from_secs(if named.is_empty() { 12 } else { 5 });
        let career = career.map_or(Ok(Career::default()), |answer| {
            let left = patience.saturating_sub(began.elapsed());
            let answer = answer.recv_timeout(left);
            answer.unwrap_or_else(|_| Err(down("MusicBrainz")(late())))
        });
        let career = career.unwrap_or_else(|down| {
            errors.push(down);
            Career::default()
        });
        let (about, image) = first
            .or(second)
            .unwrap_or_else(|| (broken("ListenBrainz"), None));
        let mut about = about.unwrap_or_else(|down| {
            errors.push(down);
            listen::About::default()
        });
        fill(&mut about.name, &career.about.name);
        fill(&mut about.name, &name);
        let image = image.or_else(|| {
            // Uno de los dos puede no saber cuál es su página en Wikidata.
            let other = about.wikidata.is_empty() && !wait.left().is_zero();
            other.then(|| photo(&career.about.wikidata))?
        });
        if about.genres.is_empty() {
            about.genres = career.about.genres;
        }
        for site in career.about.sites {
            links::add(&mut about.sites, site);
        }
        if about.name.is_empty() {
            let fault = errors.into_iter().next().map(|d| d.fault);
            return Err(fault
                .unwrap_or_else(|| Fault::new(Code::NotFound, "No se encontró a ese artista.")));
        }

        let by = text::artist(&about.name);
        let mut top: Vec<Row> = hauls.into_values().flat_map(|h| h.rows).collect();
        top.extend(own.unwrap_or_default());
        top.retain(|r| {
            let theirs = !id.is_empty() && r.song.artist_id == id;
            theirs || text::sings(&r.song.artist, &by)
        });
        // Con el nombre de un artista conocido y sin verificar: a saber.
        let famous = top.iter().any(Row::sold);
        for row in &mut top {
            row.song.doubt = famous && !row.sold() && !row.sure;
        }
        let mut top = merge(top);
        let last = |r: &Row| (r.song.doubt, r.song.version != Version::Original);
        top.sort_by(|a, b| {
            let fame = b.fame().total_cmp(&a.fame());
            last(a).cmp(&last(b)).then(fame)
        });
        // Lo que suena aquí entra aunque se oiga menos.
        let mut place = 0;
        top.retain(|r| {
            place += 1;
            place <= 30 || (place <= 80 && r.song.plays() == Plays::Full)
        });
        if now.on && now.services.contains(&Service::Spotify) {
            let mut songs: Vec<&mut Song> = top.iter_mut().map(|r| &mut r.song).collect();
            let wait = wait.at_most(2);
            let _ = listen::exact(net, &wait, &mut songs, Service::Spotify, &now.country);
        }

        let mut albums = career.albums;
        if albums.is_empty() {
            // Los de sus canciones: mejor que nada.
            let mut seen = HashSet::new();
            let named =
                |r: &&Row| !r.song.album.is_empty() && seen.insert(text::title(&r.song.album));
            albums = top
                .iter()
                .filter(named)
                .map(|r| AlbumCard {
                    id: r.song.album_id.clone(),
                    title: r.song.album.clone(),
                    artist: about.name.clone(),
                    artist_id: id.clone(),
                    kind: r.kind,
                    date: if r.song.year > 0 {
                        r.song.year.to_string()
                    } else {
                        String::new()
                    },
                    art: r.song.art.clone(),
                    ..AlbumCard::default()
                })
                .take(20)
                .collect();
            albums.sort_by(|a, b| b.date.cmp(&a.date));
        }
        let (art, photo_by) = image.unwrap_or_else(|| {
            let art = top.iter().map(|r| &r.song.art).find(|a| !a.is_empty());
            (art.cloned().unwrap_or_default(), String::new())
        });
        links::places(&mut about.sites, &about.name, &now.services, &now.country);
        Ok(Answer::Artist(Artist {
            card: ArtistCard {
                id,
                name: about.name,
                note: String::new(),
                country: career.country,
                art,
            },
            photo_by,
            genres: about.genres.into_iter().take(6).collect(),
            top: top.into_iter().map(|r| finish(r, &now)).collect(),
            albums,
            sites: about.sites,
            errors,
        }))
    }

    fn career(&self, id: &str) -> Lost<Career> {
        let (net, wait) = (self.net(), Wait::secs(13));
        let ask = || {
            let (about, country) = brainz::artist(net, &wait, id)?;
            let albums = brainz::discography(net, &wait, id)?;
            Ok(Career {
                about,
                country,
                albums,
            })
        };
        self.kept(&format!("carrera|{id}"), WEEK, ask)
            .map_err(down("MusicBrainz"))
    }

    /// Quién es el artista más oído que se llama así. Vacío si no hay ninguno.
    fn artist_named(&self, name: &str, wait: &Wait) -> Lost<String> {
        let by = text::artist(name);
        let net = self.net();
        self.kept(&format!("nombre|{by}"), WEEK, || {
            let cards = brainz::artists(net, wait, &by).map_err(down("MusicBrainz"))?;
            let ids: Vec<String> = cards
                .into_iter()
                .filter(|c| text::artist(&c.name) == by)
                .map(|c| c.id)
                .collect();
            let counts = listen::popular(net, wait, "artist", &ids);
            let counts = counts.map_err(down("ListenBrainz"))?;
            let most = ids.into_iter().max_by_key(|id| counts.get(id).copied());
            Ok(most.unwrap_or_default())
        })
    }

    // ---- Un álbum

    pub fn album(self: &Arc<Self>, id: &str, title: &str, artist: &str) -> Result<Answer> {
        let now = self.now();
        let (title, artist) = (plain(title, 200), plain(artist, 200));
        let id = if valid_mbid(id) { id } else { "" };
        if id.is_empty() && title.is_empty() {
            return Err(Fault::new(Code::Invalid, "Falta decir qué álbum."));
        }
        if self.sources.mock {
            let mut page = mock::album(&title);
            page.songs = self.ready(page.songs, &now);
            links::places(&mut page.card.sites, &title, &now.services, &now.country);
            return Ok(Answer::Album(page));
        }
        if !now.on {
            return Err(off());
        }
        let key = if id.is_empty() {
            format!("disco|{}|{}", text::title(&title), text::artist(&artist))
        } else {
            format!("disco|{id}")
        };
        // Con todos los que lo hicieron, si MusicBrainz contesta pronto. Si
        // no, las canciones de Apple, y lo otro queda para la próxima vez.
        let (me, want) = (self.clone(), [id.to_owned(), title.clone(), artist.clone()]);
        let whole = later(move || {
            let ([id, title, artist], wait) = (want, Wait::secs(13));
            me.kept(&key, 30 * DAY, || me.release(&id, &title, &artist, &wait))
        });
        let first = whole.recv_timeout(Duration::from_secs(4));
        let (mut album, mut rows) = match first.unwrap_or_else(|_| Err(late())) {
            Ok(found) => found,
            Err(fault) => match self.sold_album(id, &title, &artist, &now) {
                Some((mut album, rows)) => whole
                    .try_recv()
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_else(|| {
                        if fault.code != Code::NotFound {
                            album.errors.push(down("MusicBrainz")(fault));
                        }
                        (album, rows)
                    }),
                None if fault.code == Code::Timeout => whole
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap_or(Err(fault))?,
                None => return Err(fault),
            },
        };
        let by = text::artist(&album.card.artist);
        let mine = self.sources.hits(Source::Local, &by, 50, 0);
        attach(
            &mut rows,
            mine.into_iter().flatten().map(Row::from).collect(),
        );
        album.songs = rows.into_iter().map(|r| finish(r, &now)).collect();
        let name = format!("{} {}", album.card.title, album.card.artist);
        links::places(&mut album.card.sites, &name, &now.services, &now.country);
        Ok(Answer::Album(album))
    }

    /// De MusicBrainz, con todos los que lo hicieron.
    fn release(
        &self,
        id: &str,
        title: &str,
        artist: &str,
        wait: &Wait,
    ) -> Result<(Album, Vec<Row>)> {
        let net = self.net();
        let id = if id.is_empty() {
            brainz::album_named(net, wait, title, artist)?.id
        } else {
            id.to_owned()
        };
        // La edición que tiene carátula suele ser la buena.
        let known = listen::album(net, wait, &id).map(|(_, release)| release);
        let release = match known {
            Ok(release) if !release.is_empty() => release,
            _ => brainz::release_of(net, wait, &id)?,
        };
        brainz::release(net, wait, &release)
    }

    /// De Apple, si MusicBrainz no contesta.
    fn sold_album(
        &self,
        id: &str,
        title: &str,
        artist: &str,
        now: &Settings,
    ) -> Option<(Album, Vec<Row>)> {
        if !now.apple() {
            return None;
        }
        let (net, wait) = (self.net(), Wait::secs(7));
        let mut card = if title.is_empty() {
            listen::album(net, &wait, id).ok()?.0
        } else {
            AlbumCard {
                id: id.into(),
                title: title.into(),
                artist: artist.into(),
                art: if id.is_empty() {
                    String::new()
                } else {
                    format!("caa:rg:{id}")
                },
                ..AlbumCard::default()
            }
        };
        let (want, by) = (text::title(&card.title), text::artist(&card.artist));
        let text = format!("{} {}", card.title, card.artist);
        let list = apple::albums(net, &wait, &text, &now.country).ok()?;
        let (sold, number) = list.into_iter().find(|(c, _)| {
            text::title(&c.title) == want && (by.is_empty() || text::artist(&c.artist) == by)
        })?;
        let mut rows = apple::tracks(net, &wait, number, &now.country).ok()?;
        let quick = wait.at_most(4);
        let _ = listen::identify(net, &quick, &mut rows)
            .and_then(|()| listen::details(net, &quick, &mut rows));
        if card.id.is_empty() {
            // Como se escribe, y no como lo escribió quien pregunta.
            card.title.clone_from(&sold.title);
            card.artist.clone_from(&sold.artist);
            // Por sus canciones se sabe cuál es, y su carátula.
            let mut songs = rows.iter().map(|r| &r.song);
            let mine = songs.find(|s| !s.album_id.is_empty() && text::title(&s.album) == want);
            if let Some(song) = mine {
                card.id.clone_from(&song.album_id);
                card.art.clone_from(&song.art);
                if text::artist(&song.artist) == text::artist(&card.artist) {
                    card.artist_id.clone_from(&song.artist_id);
                }
            }
        }
        fill(&mut card.artist, &sold.artist);
        fill(&mut card.date, &sold.date);
        card.kind = sold.kind;
        card.sites = sold.sites;
        for row in &mut rows {
            row.song.album.clone_from(&card.title);
            row.song.album_id.clone_from(&card.id);
            row.song.art.clone_from(&card.art);
        }
        let genres = rows.iter().map(|r| r.song.genre.clone()).take(1).collect();
        let album = Album {
            card,
            genres,
            ..Album::default()
        };
        Some((album, rows))
    }

    // ---- Novedades

    pub fn fresh(&self, days: u32) -> Result<Answer> {
        let (now, wait) = (self.now(), Wait::secs(12));
        if self.sources.mock {
            return Ok(Answer::Fresh(mock::fresh()));
        }
        if !now.on {
            return Err(off());
        }
        let (net, db, days) = (self.net(), &self.sources.db, days.clamp(1, 14));
        let mut errors = Vec::new();
        let week = self.kept(&format!("nuevo|{days}"), DAY / 2, || -> Result<_> {
            let mut cards = listen::fresh(net, &wait, days)?;
            let artists: HashSet<String> = cards.iter().map(|c| c.artist_id.clone()).collect();
            let artists = Vec::from_iter(artists);
            // Salen mil a la semana: primero, los de quien más se oye, y lo
            // nuevo antes que otro remix o recopilatorio.
            let counts = listen::popular(net, &wait, "artist", &artists)?;
            cards.sort_by_key(|c| {
                use AlbumKind::*;
                let again = matches!(c.kind, Live | Remix | Compilation | Other);
                let heard = counts.get(&c.artist_id).copied().unwrap_or(0);
                Reverse(if again { heard / 10 } else { heard })
            });
            cards.truncate(400);
            Ok(cards)
        });
        let week = week.unwrap_or_else(|fault| {
            errors.push(down("ListenBrainz")(fault));
            Vec::new()
        });
        let mine = if db.keeps() {
            db.listened_artists(25).unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut yours = Vec::new();
        if !mine.is_empty() {
            let (from, to) = (db.day(60), db.day(0));
            let names: Vec<String> = mine.iter().map(|a| text::artist(a)).collect();
            let key = format!("mio|{to}|{}", names.join("|"));
            yours = self
                .kept(&key, DAY / 2, || {
                    brainz::news(net, &wait, &mine, &from, &to)
                })
                .unwrap_or_else(|fault| {
                    errors.push(down("MusicBrainz")(fault));
                    listen::of_artists(&week, &mine)
                });
            yours.sort_by(|a, b| b.date.cmp(&a.date));
            yours.truncate(40);
        }
        Ok(Answer::Fresh(Fresh {
            week: week.into_iter().take(60).collect(),
            yours,
            errors,
        }))
    }
}

/// Lo encontrado hasta ahora, unido y en orden.
fn compose<'a>(
    ask: &Ask,
    hauls: impl Iterator<Item = &'a Haul>,
    linked: Option<&Row>,
    now: &Settings,
) -> Found {
    let hauls: Vec<&Haul> = hauls.collect();
    let (limit, page) = (ask.query.limit as usize, ask.query.page as usize);
    let from = limit * page;
    let mut found = Found::default();
    let total;
    match ask.query.kind {
        What::Any | What::Song => {
            let rows = hauls.iter().flat_map(|h| &h.rows).chain(linked).cloned();
            let (mut rows, unknown) = ask.sort(merge(rows.collect()));
            if let Some(linked) = linked
                && let Some(i) = rows.iter().position(|r| r.alike(linked))
            {
                rows[..=i].rotate_right(1);
            }
            if ask.query.kind == What::Any && page == 0 {
                found.artists = ask.artists(&rows);
                found.albums = ask.albums(&rows);
            }
            total = rows.len();
            found.unknown = unknown;
            let here = |r: &&Row| r.song.plays() == Plays::Full && !r.song.doubt;
            found.full = rows.iter().filter(here).count() as u32;
            let rows = rows.into_iter().skip(from).take(limit);
            found.songs = rows.map(|r| finish(r, now)).collect();
        }
        What::Artist => {
            let cards = hauls.iter().flat_map(|h| &h.artists).cloned();
            let list = best(cards, |c| ask.named(&c.name, ""), join_artists);
            total = list.len();
            found.artists = list.into_iter().skip(from).take(limit).collect();
        }
        What::Album => {
            let cards = hauls.iter().flat_map(|h| &h.albums).cloned();
            let list = best(cards, |c| ask.named(&c.title, &c.artist), join_albums);
            total = list.len();
            found.albums = list.into_iter().skip(from).take(limit).collect();
        }
        What::List => {
            let list: Vec<&ListCard> = hauls.iter().flat_map(|h| &h.lists).collect();
            total = list.len();
            let list = list.into_iter().skip(from).take(limit);
            found.lists = list.cloned().collect();
        }
    }
    found.total = total as u32;
    found
}
