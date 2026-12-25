//! El buscador del catálogo, las páginas de artista y de álbum, lo que propone
//! Inicio y el buscador flotante. Lo que se decide con datos está en
//! `catalog.rs` y en `home_mix.rs`; aquí se habla con el motor y se cambia lo
//! que se ve, fila a fila: mientras llega lo nuevo no se vacía nada.

use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use dl_music::proto::{
    Album, AlbumCard, Answer, Artist, ArtistCard, Cmd, Code, Down, Fault, Filters, Found, Import,
    ListCard, MAX_PAGE, Query, Service, Site, Song, Source, Track, What, plain,
};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalPosition, SharedString, Timer,
    VecModel,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};

use super::super::{Music, connect, explain, later, stage::local_date, with};
use super::{
    AHEAD, GENRES, Key, To, art_of, at, catalog,
    home_mix::{self, Mix},
    key, strings,
};
use crate::{AppWindow, FindItem, Lily, LilyFind, LilyFinder, Theme, bridge::Pixels};

const FIND: usize = 0;
const ARTISTS: usize = 1;
const ALBUMS: usize = 2;
const LISTS: usize = 3;
const FAME: usize = 4;
const WORKS: usize = 5;
const TRACKS: usize = 6;
const WEEK: usize = 7;
const YOURS: usize = 8;
const OTHER: usize = 9;
const QUICK: usize = 10;
/// Los nombres con los que la interfaz llama a cada estante.
const SHELVES: [&str; 11] = [
    "find", "artists", "albums", "lists", "fame", "works", "tracks", "week", "yours", "other",
    "quick",
];

/// Canciones de una búsqueda: al llegar aquí no se piden más.
const MOST: usize = 300;
/// Tarjetas de una búsqueda: una rejilla las pinta todas a la vez.
const CARDS: u32 = 48;
/// Discos y canciones de un artista, y canciones de un disco.
const WORKED: usize = 60;
const SUNG: usize = 200;
/// Novedades de cada clase en Inicio.
const NEWS: usize = 12;
/// Con menos canciones conocidas que estas, un aviso a medias espera por si
/// llega más: la lista no se encoge para volver a crecer.
const FEW: usize = 6;
/// Hasta cuándo espera, en ms desde que se empezó a buscar.
const HOLD: u64 = 900;
/// Entre teclas, para las letras y las radios.
const PAUSE: u64 = 350;
/// Lo que se espera para volver a pedir una página que llegó a medias, en ms.
const HALF: u64 = 10_000;
/// Páginas a las que se puede volver.
const STEPS: usize = 20;
/// Canciones de las que se recuerda si gustan.
const LIKED: usize = 2_000;

/// Lo que hay detrás de una fila o de una tarjeta.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Thing {
    Song(Song),
    Artist(ArtistCard),
    Album(AlbumCard),
    List(ListCard),
}

impl Thing {
    fn item(&self, day: bool) -> FindItem {
        match self {
            Self::Song(song) => catalog::song(song),
            Self::Artist(card) => catalog::artist(card),
            Self::Album(card) => catalog::album(card, day),
            Self::List(card) => catalog::list(card),
        }
    }

    fn song(&self) -> Option<&Song> {
        match self {
            Self::Song(song) => Some(song),
            _ => None,
        }
    }

    /// Lo que suena aquí.
    fn track(&self) -> Option<&Track> {
        self.song().and_then(Song::track)
    }

    /// Con qué se pide su carátula, si puede tenerla.
    fn cover(&self) -> Option<Track> {
        let art = match self {
            Self::Song(song) => &song.art,
            Self::Artist(card) => &card.art,
            Self::Album(card) => &card.art,
            Self::List(_) => return None,
        };
        if art.is_empty() {
            self.track().cloned()
        } else {
            Some(art_of(art))
        }
    }

    /// Si su nombre lleva lo que se ha escrito.
    fn named(&self, text: &str) -> bool {
        let name = match self {
            Self::Song(song) => &song.title,
            Self::Artist(card) => &card.name,
            Self::Album(card) => &format!("{} {}", card.title, card.artist),
            Self::List(card) => &card.name,
        };
        let name = catalog::words(name);
        catalog::words(text).split(' ').all(|w| name.contains(w))
    }

    fn same(&self, other: &Self) -> bool {
        // Al que aún no tiene identificador se le conoce por el nombre.
        let one = |a: &str, b: &str, names: [String; 2]| {
            if a.is_empty() || b.is_empty() {
                names[0] == names[1]
            } else {
                a == b
            }
        };
        let disc = |c: &AlbumCard| catalog::words(&format!("{} {}", c.title, c.artist));
        match (self, other) {
            (Self::Song(a), Self::Song(b)) => catalog::same(a, b),
            (Self::Artist(a), Self::Artist(b)) => {
                one(&a.id, &b.id, [&a.name, &b.name].map(|n| catalog::words(n)))
            }
            (Self::Album(a), Self::Album(b)) => one(&a.id, &b.id, [disc(a), disc(b)]),
            (Self::List(a), Self::List(b)) => (a.source, &a.id) == (b.source, &b.id),
            _ => false,
        }
    }
}

#[derive(Default)]
struct Shelf {
    things: Vec<Thing>,
    model: Rc<VecModel<FindItem>>,
    /// Hasta qué fila ha salido alguna vez a la vista.
    seen: usize,
}

/// Una búsqueda.
#[derive(Default)]
struct Hunt {
    /// Las cuenta: lo que llegue de una anterior ya no vale.
    turn: u64,
    /// El número de la orden en curso; 0, ninguna.
    order: u64,
    query: Query,
    began: Option<Instant>,
    /// Lo que se ve ya es de esta.
    shown: bool,
    /// Las que hay entre todas las páginas.
    total: usize,
    /// Un aviso que espera su momento.
    held: Option<Found>,
    hold: Timer,
}

/// Una página a la que se puede volver.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    Page(i32),
    /// Identificador, si se sabe, y nombre.
    Artist(String, String),
    /// Identificador, si se sabe, título y artista.
    Album(String, String, String),
}

#[derive(Default)]
pub(super) struct Finder {
    shelves: [Shelf; 11],
    /// La de la ventana y la del buscador flotante.
    hunts: [Hunt; 2],
    /// Lo que se escribe para buscar letras o radios, y su ficha.
    typed: (i32, String),
    typing: Timer,
    /// El género elegido: lo que dice la caja y lo que se busca.
    genre: Option<(String, &'static str)>,
    asked: Vec<String>,
    liked: HashMap<Key, bool>,
    /// Cuenta las filas desplegadas: su otra versión llega tarde.
    unfolded: u64,
    /// La que espera a que acabe la búsqueda para mirar si hay otra versión.
    waiting: Option<(usize, Song)>,
    /// De cuál se está mirando, y con qué orden.
    seeking: Option<(u64, Song)>,

    trail: Vec<Place>,
    here: Option<Place>,
    /// De qué página es lo que hay cargado.
    artist_of: Option<Place>,
    artist: Artist,
    album_of: Option<Place>,
    album: AlbumCard,
    /// Las que llegaron a medias y se van a pedir otra vez.
    halves: Vec<Place>,
    half: Timer,

    mixes: Vec<Mix>,
    mix_rows: Rc<VecModel<FindItem>>,
    /// La mezcla que se puso, y la primera de la cola que dejó.
    mixed: Option<(u8, Key)>,

    /// De qué canción son la licencia y la onda que se ven.
    about: Option<Key>,
    /// La página de esa canción, o la de su licencia.
    rights: String,

    window: Option<LilyFinder>,
}

fn shelf(list: &str) -> Option<usize> {
    SHELVES.iter().position(|name| *name == list)
}

/// Cuántas filas se quedan donde están al llegar `all`: las que ya se han
/// visto. Al empezar una búsqueda, ninguna. Tampoco si lo mejor quedaría
/// escondido y nadie ha tocado aún la lista (`idle`).
fn stay(first: bool, idle: bool, shelf: &Shelf, all: &[Thing]) -> usize {
    if first || idle && catalog::buried(&shelf.things, all, Thing::same) {
        0
    } else {
        shelf.seen
    }
}

/// Lo que se escribió, si es un enlace. El motor también los reconoce sin el
/// «https://» de delante.
fn link(text: &str) -> Option<String> {
    let good = text.contains('.') && text.contains('/') && !text.contains(char::is_whitespace);
    good.then(|| match text.contains("://") {
        true => text.to_owned(),
        false => format!("https://{text}"),
    })
}

/// El país de Windows, en dos letras: lo que más se busca cambia de uno a otro.
#[cfg(windows)]
fn country() -> Option<String> {
    let mut name = [0; 8];
    // SAFETY: escribe como mucho `name.len()` letras, y la última es un cero.
    let wrote = unsafe {
        windows_sys::Win32::Globalization::GetUserDefaultGeoName(
            name.as_mut_ptr(),
            name.len() as i32,
        )
    };
    // «419» también vale para Windows, y es América Latina entera.
    let name = String::from_utf16_lossy(name.get(..usize::try_from(wrote).ok()?)?);
    let name = name.trim_end_matches('\0');
    let good = name.len() == 2 && name.bytes().all(|b| b.is_ascii_alphabetic());
    good.then(|| name.to_ascii_uppercase())
}

#[cfg(not(windows))]
fn country() -> Option<String> {
    None
}

/// Abre un enlace fuera, si es de una web. Las pruebas solo lo apuntan.
fn go_out(url: &str) -> bool {
    let good = url.starts_with("https://") && crate::ui::web_url_ok(url);
    if good {
        #[cfg(not(test))]
        crate::system::open_url(url);
        #[cfg(test)]
        super::flow_tests::WENT.with_borrow_mut(|all| all.push(url.to_owned()));
    }
    good
}

fn lost(fault: &Fault) -> bool {
    matches!(fault.code, Code::Network | Code::Timeout)
}

/// MusicBrainz no llegó a tiempo: faltan discos o créditos, y el motor los
/// sigue pidiendo.
fn half(errors: &[Down]) -> bool {
    let waits = |d: &Down| d.who == "MusicBrainz" && d.fault.code != Code::Disabled;
    errors.iter().any(waits)
}

/// Por qué no hay página: 2 sin conexión, 3 no está, 4 el catálogo no contesta.
fn why<'a>(faults: impl IntoIterator<Item = &'a Fault>) -> i32 {
    let mut state = 3;
    for fault in faults {
        match fault.code {
            Code::Network => return 2,
            Code::Timeout | Code::RateLimited => state = 4,
            _ => {}
        }
    }
    state
}

// -------------------------------------------------------------- estantes

impl Music {
    /// El `LilyFind` de la ventana o, con `quick`, el del buscador flotante.
    fn find_ui(&self, quick: bool, f: impl FnOnce(&LilyFind<'_>)) {
        if quick {
            if let Some(w) = &self.pages.finder.window {
                f(&w.global::<LilyFind>());
            }
        } else if let Some(w) = self.w.upgrade() {
            f(&w.global::<LilyFind>());
        }
    }

    /// Lee algo de él; `or`, si esa ventana no está.
    fn find_get<T>(&self, quick: bool, or: T, f: impl FnOnce(&LilyFind<'_>) -> T) -> T {
        let mut got = None;
        self.find_ui(quick, |g| got = Some(f(g)));
        got.unwrap_or(or)
    }

    fn hunt(&mut self, quick: bool) -> &mut Hunt {
        &mut self.pages.finder.hunts[usize::from(quick)]
    }

    /// Hay una búsqueda en marcha.
    fn hunting(&self) -> bool {
        self.pages.finder.hunts.iter().any(|hunt| hunt.order != 0)
    }

    fn things(&self, which: usize) -> &[Thing] {
        &self.pages.finder.shelves[which].things
    }

    /// Une los estantes con la ventana.
    pub(super) fn fill_finder(&self) {
        let finder = &self.pages.finder;
        let rows = |which: usize| ModelRc::from(finder.shelves[which].model.clone());
        let mixes = ModelRc::from(finder.mix_rows.clone());
        let genres = std::iter::once(t!("Cualquiera")).chain(GENRES.map(|(name, _)| t!(name)));
        let (year, ..) = local_date();
        self.find_ui(false, |g| {
            g.set_songs(rows(FIND));
            g.set_artists(rows(ARTISTS));
            g.set_albums(rows(ALBUMS));
            g.set_lists(rows(LISTS));
            g.set_fame(rows(FAME));
            g.set_works(rows(WORKS));
            g.set_tracks(rows(TRACKS));
            g.set_week(rows(WEEK));
            g.set_yours(rows(YOURS));
            g.set_other(rows(OTHER));
            g.set_mixes(mixes);
            g.set_years(strings(catalog::years(year)));
            g.set_genres(strings(genres));
            g.set_languages(strings(catalog::languages()));
            g.set_spans(strings(catalog::spans()));
            g.set_paces(strings(catalog::paces()));
            g.set_slim(self.prefs.slim);
        });
    }

    fn dressed_thing(&self, which: usize, thing: &Thing) -> FindItem {
        let mut item = thing.item(matches!(which, WEEK | YOURS));
        item.liked = self.likes(thing);
        item.current = self.sounding(thing);
        if let Some(cover) = thing.cover().and_then(|t| self.pages.covers.of(&t)) {
            (item.art, item.tint) = (cover.image.clone(), cover.tint);
        }
        item
    }

    fn likes(&self, thing: &Thing) -> bool {
        let liked = &self.pages.finder.liked;
        thing
            .track()
            .is_some_and(|t| liked.get(&key(t)) == Some(&true))
    }

    /// ¿Es la que suena?
    fn sounding(&self, thing: &Thing) -> bool {
        let now = self.now.as_ref().filter(|_| !self.veiled());
        now.is_some_and(|now| thing.song().is_some_and(|s| catalog::holds(s, now)))
    }

    /// Cambia un estante fila a fila: la que sigue igual ni se toca.
    fn shelve(&mut self, which: usize, things: Vec<Thing>) {
        let mut items: Vec<FindItem> = things
            .iter()
            .map(|thing| self.dressed_thing(which, thing))
            .collect();
        catalog::say_once(&mut items, !matches!(which, FIND | QUICK));
        let shelf = &mut self.pages.finder.shelves[which];
        let had = shelf.model.row_count();
        let new = items.split_off(had.min(items.len()));
        for i in (items.len()..had).rev() {
            shelf.model.remove(i);
        }
        let mut changed = Vec::new();
        for (i, item) in items.into_iter().enumerate() {
            if shelf.model.row_data(i).as_ref() != Some(&item) {
                shelf.model.set_row_data(i, item);
                changed.push(i);
            }
        }
        shelf.model.extend(new);
        shelf.seen = shelf.seen.min(things.len());
        shelf.things = things;
        let seen = shelf.seen;
        // Esas filas ya habían salido y no vuelven a pedir su carátula. La de
        // arriba, al final: la última que se pide es la primera que llega.
        for i in changed.into_iter().filter(|i| *i < seen).rev() {
            self.thing_cover(SHELVES[which], i);
        }
        self.ask_liked(which);
    }

    /// Cambia algo en todas las filas de todos los estantes.
    fn each_thing(&self, change: impl Fn(&Thing, &mut FindItem)) {
        for shelf in &self.pages.finder.shelves {
            for (i, thing) in shelf.things.iter().enumerate() {
                if let Some(old) = shelf.model.row_data(i) {
                    let mut new = old.clone();
                    change(thing, &mut new);
                    if new != old {
                        shelf.model.set_row_data(i, new);
                    }
                }
            }
        }
    }

    pub(super) fn mark_things(&self) {
        self.each_thing(|thing, item| item.current = self.sounding(thing));
        self.show_mixes();
    }

    pub(super) fn like_things(&mut self, track: &Track, on: bool) {
        self.pages.finder.liked.insert(key(track), on);
        self.each_thing(|thing, item| item.liked = self.likes(thing));
    }

    /// Pregunta cuáles gustan, de las que aún no se sabe.
    fn ask_liked(&mut self, which: usize) {
        let known = &self.pages.finder.liked;
        let tracks: Vec<Track> = self
            .things(which)
            .iter()
            .filter_map(Thing::track)
            .filter(|t| !known.contains_key(&key(t)))
            .take(MAX_PAGE as usize)
            .cloned()
            .collect();
        if tracks.is_empty() || self.engine.is_none() {
            return;
        }
        let keys: Vec<Key> = tracks.iter().map(key).collect();
        self.ask(Cmd::IsFavorite { tracks }, move |m, answer| {
            if let Ok(Answer::Flags { flags }) = answer {
                let liked = &mut m.pages.finder.liked;
                if liked.len() > LIKED {
                    liked.clear();
                }
                liked.extend(keys.into_iter().zip(flags));
                m.each_thing(|thing, item| item.liked = m.likes(thing));
            }
        });
    }

    // ---- Carátulas

    pub(super) fn cover_things(&self, key: &Key, art: Option<(&slint::Image, slint::Color)>) {
        self.each_thing(|thing, item| {
            if thing.cover().is_some_and(|t| super::key(&t) == *key) {
                item.art = art.map(|(image, _)| image.clone()).unwrap_or_default();
                if let Some((_, tint)) = art {
                    item.tint = tint;
                }
            }
        });
    }

    /// La ventana se escondió: fuera todas.
    pub(super) fn uncover_things(&self) {
        self.each_thing(|_, item| item.art = Default::default());
        self.find_ui(false, |g| {
            let (mut artist, mut album) = (g.get_artist(), g.get_album());
            artist.art = Default::default();
            album.art = Default::default();
            g.set_artist(artist);
            g.set_album(album);
        });
    }

    /// Una fila sale a la vista: quizá haga falta la página siguiente.
    pub(super) fn more_things(&mut self, list: &str, i: usize) {
        if let Some(which) = shelf(list) {
            let shelf = &mut self.pages.finder.shelves[which];
            shelf.seen = shelf.seen.max(i.saturating_add(1)).min(shelf.things.len());
            if which == FIND {
                self.more_found(i);
            }
        }
    }

    pub(super) fn thing_cover(&mut self, list: &str, i: usize) {
        let Some(which) = shelf(list) else { return };
        // En la página de un disco, todas llevan la de arriba.
        let cover = self.things(which).get(i).filter(|_| which != TRACKS);
        if let Some(cover) = cover.and_then(Thing::cover) {
            let side = self.thing_side(which, i);
            self.want_cover(cover, side);
        }
    }

    /// El buscador flotante está en pantalla.
    pub(super) fn finding(&self) -> bool {
        self.pages.finder.window.is_some()
    }

    /// El `Lily` del buscador flotante, si está en pantalla.
    pub(in super::super) fn finder_lily(&self, f: impl FnOnce(&Lily<'_>)) {
        if let Some(made) = &self.pages.finder.window {
            f(&made.global::<Lily>());
        }
    }

    /// Los píxeles de la carátula de una fila. En una rejilla están todas a la
    /// vez y tienen que caber juntas en [`COVERS`](super::COVERS): las
    /// primeras, nítidas, y las demás se reparten el resto.
    fn thing_side(&self, which: usize, i: usize) -> u32 {
        const FIRST: usize = 12;
        let grid = match which {
            WORKS => true,
            // Con «Todo» son pastillas pequeñas encima de las canciones.
            ARTISTS | ALBUMS => self.pages.finder.hunts[0].query.kind != What::Any,
            _ => false,
        };
        let scale = self.scale();
        let side = if grid {
            let (bytes, many) = match self.things(which).len().saturating_sub(FIRST) {
                rest if i >= FIRST => (1_500_000., rest.max(1)),
                _ => (1_200_000., FIRST),
            };
            (160. * scale).min((bytes / many as f32 / 3.).sqrt())
        } else {
            50. * scale
        };
        side.round().clamp(48., 256.) as u32
    }

    /// La foto del artista o la carátula del disco de la página abierta.
    fn head_cover(&mut self) {
        let finder = &self.pages.finder;
        let art = match finder.here {
            Some(Place::Artist(..)) => &finder.artist.card.art,
            Some(Place::Album(..)) => &finder.album.art,
            _ => return,
        };
        if !art.is_empty() && !self.fake && self.engine.is_some() {
            let side = (200. * self.scale()).round().clamp(64., 420.) as u32;
            self.fetch_cover(art_of(art), side, To::Head);
        }
    }

    pub(super) fn head_here(&self, key: &Key, pixels: Option<Pixels>) {
        let Some(pixels) = pixels.filter(|_| self.in_view()) else {
            return;
        };
        let (image, tint) = (pixels.image(), super::dominant(&pixels));
        let finder = &self.pages.finder;
        self.find_ui(false, |g| {
            if finder.artist.card.art == key.1 {
                let mut item = g.get_artist();
                (item.art, item.tint) = (image.clone(), tint);
                g.set_artist(item);
            }
            if finder.album.art == key.1 {
                let mut item = g.get_album();
                (item.art, item.tint) = (image, tint);
                g.set_album(item);
            }
        });
    }

    /// La ventana vuelve: la cabecera, otra vez.
    pub(super) fn recover_head(&mut self) {
        if matches!(self.lily(0, |g| g.get_page()), 11 | 12) {
            self.head_cover();
        }
    }
}

// ---------------------------------------------------------------- buscar

impl Music {
    /// Se escribió en la caja; con `now`, se eligió una ficha o un filtro.
    fn find(&mut self, now: bool, text: &str) {
        let kind = self.find_get(false, 0, |g| g.get_kind());
        let mut text = plain(text, 500);
        let finder = &mut self.pages.finder;
        finder.typing.stop();
        match &finder.genre {
            Some((name, query)) if *name == text => text = (*query).to_owned(),
            // Escribir otra cosa deja el género, y con él su filtro.
            Some(_) => {
                finder.genre = None;
                self.find_ui(false, |g| g.set_full(false));
            }
            None => {}
        }
        if kind < 5 {
            let query = self.query(kind, text);
            return self.start(false, query);
        }
        // Las letras y las radios no se preguntan a cada tecla.
        let finder = &mut self.pages.finder;
        finder.typed = (kind, text);
        if now || finder.typed.1.is_empty() {
            self.find_typed();
        } else {
            later(&finder.typing, PAUSE, Self::find_typed);
        }
    }

    fn find_typed(&mut self) {
        let (kind, text) = std::mem::take(&mut self.pages.finder.typed);
        self.search(i32::from(kind == 5), &text);
    }

    fn query(&self, kind: i32, text: String) -> Query {
        let (picks, original_first) = self.find_get(false, Default::default(), |g| {
            let picks = catalog::Picks {
                year: g.get_year(),
                genre: g.get_genre(),
                language: g.get_language(),
                span: g.get_span(),
                pace: g.get_pace(),
                full: g.get_full(),
            };
            (picks, g.get_original())
        });
        let (kind, (year, ..)) = (catalog::what(kind), local_date());
        let songs = matches!(kind, What::Any | What::Song);
        Query {
            text,
            kind,
            filters: if songs {
                catalog::filters(picks, year)
            } else {
                Filters::default()
            },
            original_first,
            limit: if songs { 30 } else { CARDS },
            page: 0,
        }
    }

    /// Empieza una búsqueda. Lo que se ve se queda hasta que llegue algo suyo.
    fn start(&mut self, quick: bool, query: Query) {
        let empty = query.text.is_empty();
        let hunt = self.hunt(quick);
        hunt.hold.stop();
        hunt.turn += 1;
        let turn = hunt.turn;
        let other = hunt.query.text != query.text;
        (hunt.order, hunt.total, hunt.shown, hunt.held) = (0, 0, false, None);
        hunt.began = Some(Instant::now());
        hunt.query = query.clone();
        self.fold();
        if !quick {
            // La lista vuelve arriba: las de abajo ya no están a la vista.
            let seen = &mut self.pages.finder.shelves[FIND].seen;
            *seen = (*seen).min(AHEAD);
            // Lo de otra búsqueda que esta no va a cambiar.
            for which in [FIND, ARTISTS, ALBUMS, LISTS] {
                if empty || (other && !fills(false, query.kind).contains(&which)) {
                    self.shelve(which, Vec::new());
                }
            }
        }
        self.find_ui(quick, |g| {
            g.set_at(if quick { 0 } else { -1 });
            g.set_scroll(0.);
            g.set_touched(false);
            g.set_searching(!empty);
            g.set_offline(false);
            g.set_down(SharedString::new());
            if empty {
                g.set_total(0);
                g.set_whole(0);
                g.set_unknown(0);
                g.set_from_link(false);
            }
        });
        if empty {
            return self.tell(Cmd::CatalogCancel);
        }
        let order = self.ask(Cmd::CatalogSearch(query), move |m, answer| {
            m.finish(quick, turn, answer);
        });
        let hunt = self.hunt(quick);
        if hunt.turn == turn {
            hunt.order = order;
        }
    }

    /// Un aviso a medias: todo lo que va, ya unido y en orden.
    pub(in super::super) fn some_found(&mut self, search: u64, found: Found) {
        if let Some((_, want)) = self
            .pages
            .finder
            .seeking
            .as_ref()
            .filter(|(order, _)| search != 0 && *order == search)
        {
            let songs: Vec<Song> = found.songs.into_iter().map(Song::clean).collect();
            if let Some(twin) = catalog::twin(want, &songs, false).cloned() {
                self.pages.finder.seeking = None;
                self.show_twin(Some(twin));
            }
            return;
        }
        let mine = |hunt: &Hunt| search != 0 && hunt.order == search && hunt.query.page == 0;
        let Some(quick) = [false, true]
            .into_iter()
            .find(|quick| mine(&self.pages.finder.hunts[usize::from(*quick)]))
        else {
            return;
        };
        let hunt = self.hunt(quick);
        let past = hunt.began.map_or(HOLD, |t| t.elapsed().as_millis() as u64);
        let main = fills(quick, hunt.query.kind)[0];
        // Las fuentes libres contestan antes que los catálogos, que son los que
        // saben cuál es la que se buscaba. Si no van a contestar, no se espera.
        let alone = hunt.query.filters.full || !self.prefs.catalog;
        let good = |s: &&Song| alone || catalog::known(s);
        let good = found.songs.iter().filter(good).count()
            + found.artists.len()
            + found.albums.len()
            + found.lists.len();
        let home = |s: &Song| s.track().is_some_and(|t| t.source == Source::Local);
        // Con la pantalla vacía basta con una, y lo del disco sale al momento;
        // con filas de antes, se espera a tener bastantes.
        let enough = if self.things(main).is_empty() {
            good > 0 || found.songs.iter().any(home)
        } else {
            good >= FEW
        };
        if enough || past >= HOLD {
            let hunt = self.hunt(quick);
            hunt.hold.stop();
            hunt.held = None;
            self.show_found(quick, found, false);
            return self.go_on();
        }
        let hunt = self.hunt(quick);
        hunt.held = Some(found);
        if !hunt.hold.running() {
            let go: fn(&mut Self) = if quick {
                |m| m.let_go(true)
            } else {
                |m| m.let_go(false)
            };
            later(&hunt.hold, HOLD - past, go);
        }
    }

    fn let_go(&mut self, quick: bool) {
        if let Some(found) = self.hunt(quick).held.take() {
            self.show_found(quick, found, false);
            self.go_on();
        }
    }

    /// Lo último que se sabrá de una búsqueda.
    fn finish(&mut self, quick: bool, turn: u64, answer: Result<Answer, Fault>) {
        let hunt = self.hunt(quick);
        // Ya se busca otra cosa.
        if hunt.turn != turn {
            return;
        }
        hunt.hold.stop();
        hunt.order = 0;
        let held = hunt.held.take();
        self.find_ui(quick, |g| g.set_searching(false));
        match answer {
            Ok(Answer::Catalog(found)) => {
                self.show_found(quick, found, true);
                // Quien ya bajó hasta el final no va a volver a pedir la
                // página siguiente.
                let seen = self.pages.finder.shelves[FIND].seen;
                if let Some(i) = seen.checked_sub(1).filter(|_| !quick) {
                    self.more_found(i);
                }
            }
            // La de otra ventana ocupó su lugar: queda lo que haya.
            Ok(_) => {
                if let Some(held) = held {
                    self.show_found(quick, held, false);
                }
            }
            Err(fault) => self.search_failed(quick, &fault),
        }
        self.go_on();
    }

    /// Ha llegado algo: puede que ya esté la versión que se esperaba.
    fn go_on(&mut self) {
        if let Some((which, want)) = self.pages.finder.waiting.take() {
            self.look_twin(which, want);
        }
    }

    fn show_found(&mut self, quick: bool, found: Found, last: bool) {
        let rows = if quick { QUICK } else { FIND };
        let calm = if quick { 0 } else { -1 };
        let (picked, open, touched) = self.find_get(quick, (calm, -1, false), |g| {
            let open = if g.get_open_list() == SHELVES[rows] {
                g.get_open_at()
            } else {
                -1
            };
            (g.get_at(), open, g.get_touched())
        });
        let hunt = self.hunt(quick);
        let first = !std::mem::replace(&mut hunt.shown, true);
        hunt.total = found.total as usize;
        let (kind, text) = (hunt.query.kind, hunt.query.text.clone());
        let idle = picked <= calm && open < 0 && !touched;

        let offline = last && catalog::offline(&found, self.lanes(kind));
        let down = catalog::downs(&found.errors);
        let none = found.songs.is_empty();
        let nothing =
            none && found.artists.is_empty() && found.albums.is_empty() && found.lists.is_empty();
        let page = found.from_link.then(|| {
            let artist = found.artists.first().cloned().map(Thing::Artist);
            artist.or_else(|| found.albums.first().cloned().map(Thing::Album))
        });
        // Lo señalado y lo desplegado siguen a su canción.
        let mark = |m: &Self, i: i32| at(m.things(rows), i).cloned();
        let marks = [mark(self, picked), mark(self, open)];
        let mut songs: Vec<Thing> = found
            .songs
            .into_iter()
            .map(|s| Thing::Song(s.clean()))
            .collect();
        let mut artists: Vec<Thing> = found.artists.into_iter().map(Thing::Artist).collect();
        let mut albums: Vec<Thing> = found.albums.into_iter().map(Thing::Album).collect();
        let mut lists: Vec<Thing> = found.lists.into_iter().map(Thing::List).collect();
        for which in fills(quick, kind) {
            let mut all = std::mem::take(match *which {
                ARTISTS => &mut artists,
                ALBUMS => &mut albums,
                LISTS => &mut lists,
                _ => &mut songs,
            });
            // Los artistas y los álbumes tardan más que las canciones. Mientras,
            // de los que había se quedan los que también se llaman así.
            if !last && all.is_empty() && *which != rows {
                let old = self.things(*which).iter();
                all = old.filter(|thing| thing.named(&text)).cloned().collect();
            }
            let shelf = &self.pages.finder.shelves[*which];
            let keep = stay(first, idle, shelf, &all);
            let new = catalog::merge(&shelf.things, all, keep, Thing::same);
            self.shelve(*which, new);
        }
        let place = |mark: &Option<Thing>| {
            let rows = self.things(rows);
            let found = mark
                .as_ref()
                .and_then(|t| rows.iter().position(|x| x.same(t)));
            found.map_or(-1, |i| i as i32)
        };
        let (picked_at, open_at) = (place(&marks[0]), place(&marks[1]));
        self.find_ui(quick, |g| {
            g.set_total(found.total as i32);
            g.set_whole(found.full as i32);
            g.set_unknown(found.unknown as i32);
            g.set_from_link(found.from_link);
            g.set_offline(offline);
            g.set_down(down.into());
            if picked > calm {
                g.set_at(picked_at.max(calm));
            }
            if open >= 0 {
                g.set_open_at(open_at);
            }
        });
        // Sin esperar a la respuesta final: para entonces ya se busca otra cosa.
        if !nothing && self.pages.finder.genre.is_none() && link(&text).is_none() {
            catalog::remember(&mut self.pages.finder.asked, &text);
            self.show_asked();
        }
        // Un enlace de artista o de álbum: su página, sin más pasos.
        if let Some(thing) = page.flatten().filter(|_| last && none) {
            if quick {
                return self.expand_finder();
            }
            self.main(|g| g.set_query(SharedString::new()));
            self.start(false, Query::default());
            self.open_thing(&thing);
        }
    }

    fn search_failed(&mut self, quick: bool, fault: &Fault) {
        let link = link(&self.hunt(quick).query.text);
        if let Some(url) = &link
            && fault.code == Code::Unsupported
        {
            if quick {
                return self.expand_finder();
            }
            // Una lista entera: se lee en su página, y ahí se guarda.
            self.start(false, Query::default());
            self.main(|g| {
                g.set_query(SharedString::new());
                g.set_import_url(url.as_str().into());
                g.set_page(4);
            });
            self.page(4);
            return self.act("import", 0, url);
        }
        if !self.hunt(quick).shown {
            self.show_found(quick, Found::default(), true);
        }
        let why = match fault.code {
            Code::NotFound => String::new(),
            Code::Disabled if link.is_some() => {
                t!("Para abrir ese enlace, enciende el catálogo en Ajustes › LilyMusic.").into()
            }
            _ => explain(fault),
        };
        self.find_ui(quick, |g| {
            g.set_offline(lost(fault));
            g.set_down(why.into());
            // Que se diga que lo que no está es el enlace, y no una canción.
            g.set_from_link(link.is_some());
        });
    }

    /// A cuántos sitios de fuera pregunta el motor.
    fn lanes(&self, kind: What) -> usize {
        let p = &self.prefs;
        let world = usize::from(p.catalog) * (1 + usize::from(p.services[2]));
        let free = p.sources();
        let free = free
            .iter()
            .filter(|s| !matches!(s, Source::Radio | Source::Local));
        match kind {
            What::Any | What::Song => world + free.count(),
            What::List => usize::from(p.has(Source::Audius)),
            What::Artist | What::Album => world,
        }
    }

    /// Pide la página siguiente al acercarse al final.
    fn more_found(&mut self, i: usize) {
        let have = self.things(FIND).len();
        let hunt = self.hunt(false);
        let read = (hunt.query.page + 1) * hunt.query.limit;
        let done = read as usize >= hunt.total || have >= MOST;
        if hunt.order != 0 || !hunt.shown || i + AHEAD < have || done {
            return;
        }
        hunt.query.page += 1;
        let (turn, query) = (hunt.turn, hunt.query.clone());
        self.find_ui(false, |g| g.set_searching(true));
        let order = self.ask(Cmd::CatalogSearch(query), move |m, answer| {
            let hunt = m.hunt(false);
            if hunt.turn != turn {
                return;
            }
            hunt.order = 0;
            if let Ok(Answer::Catalog(found)) = answer {
                let mut all = m.things(FIND).to_vec();
                for song in found.songs {
                    let song = Thing::Song(song.clean());
                    if !all.iter().any(|old| old.same(&song)) {
                        all.push(song);
                    }
                }
                m.shelve(FIND, all);
            } else {
                // Se vuelve a pedir al seguir bajando.
                hunt.query.page -= 1;
            }
            m.find_ui(false, |g| g.set_searching(false));
            m.go_on();
        });
        let hunt = self.hunt(false);
        if hunt.turn == turn {
            hunt.order = order;
        }
    }

    fn show_asked(&self) {
        let asked = strings(&self.pages.finder.asked);
        self.find_ui(false, |g| g.set_asked(asked));
    }

    /// Desde fuera de la música: todo lo que haya con ese nombre.
    pub(super) fn find_all(&mut self, text: &str) {
        self.forget_trail();
        self.main(|g| {
            g.set_query(text.into());
            g.set_page(1);
        });
        self.find_ui(false, |g| g.set_kind(0));
        self.find(true, text);
    }

    /// Busca una canción por su nombre, desde otra página.
    pub(super) fn find_song(&mut self, text: &str) {
        let text = plain(text, 200);
        self.pages.finder.genre = None;
        self.main(|g| {
            g.set_query(text.as_str().into());
            g.set_page(1);
        });
        self.find_ui(false, |g| {
            g.set_kind(1);
            g.set_full(false);
        });
        let query = self.query(1, text);
        self.start(false, query);
    }

    /// La música libre de un género: de lo comercial ya habla el buscador.
    pub(super) fn find_genre(&mut self, n: i32, name: &str) {
        let Some((_, query)) = at(&GENRES, n) else {
            return;
        };
        self.pages.finder.genre = Some((name.to_owned(), query));
        self.main(|g| {
            g.set_query(name.into());
            g.set_page(1);
        });
        self.find_ui(false, |g| {
            g.set_kind(1);
            g.set_full(true);
        });
        let mut query = self.query(1, (*query).to_owned());
        query.filters.full = true;
        self.start(false, query);
    }
}

/// Los estantes que llena una búsqueda; el primero, el principal.
fn fills(quick: bool, kind: What) -> &'static [usize] {
    match kind {
        _ if quick => &[QUICK],
        What::Any => &[FIND, ARTISTS, ALBUMS],
        What::Song => &[FIND],
        What::Artist => &[ARTISTS],
        What::Album => &[ALBUMS],
        What::List => &[LISTS],
    }
}

// ---------------------------------------------------------------- pulsar

impl Music {
    /// Una fila de un estante y qué hacer con ella.
    pub(super) fn act_thing(&mut self, list: &str, i: usize, action: &str) {
        let Some(which) = shelf(list) else { return };
        let Some(thing) = self.things(which).get(i).cloned() else {
            return;
        };
        let Thing::Song(song) = &thing else {
            return self.open_thing(&thing);
        };
        let service = action
            .strip_prefix("open")
            .and_then(|n| Service::ALL.get(n.parse::<usize>().ok()?));
        match (action, song.track()) {
            ("play", Some(track)) => {
                if self.sounding(&thing) {
                    self.command("toggle", false);
                } else if matches!(which, OTHER | QUICK) {
                    self.play_track(track.clone(), 0);
                } else {
                    let songs = self.things(which).iter().filter_map(Thing::song);
                    let (tracks, index) = catalog::playable(songs, i);
                    self.play_queue(tracks, index);
                }
                // Ya está puesta: el buscador flotante no tiene más que hacer.
                if matches!(which, OTHER | QUICK) {
                    self.close_finder();
                }
            }
            ("play", None) => self.unfold(which, i, song),
            ("artist", _) => {
                let to = Place::Artist(song.artist_id.clone(), song.artist.clone());
                self.visit(to);
            }
            ("album", _) if song.album.is_empty() => {
                self.say(t!("No sabemos de qué disco es."));
            }
            ("album", _) => {
                let (id, title) = (song.album_id.clone(), song.album.clone());
                self.visit(Place::Album(id, title, song.artist.clone()));
            }
            (_, Some(track)) if service.is_none() => {
                let liked = self.likes(&thing);
                self.treat(track.clone(), liked, action);
            }
            _ => {
                if let Some(service) = service {
                    self.open_song(song, *service);
                }
            }
        }
    }

    fn open_thing(&mut self, thing: &Thing) {
        match thing {
            Thing::Artist(card) => self.visit(Place::Artist(card.id.clone(), card.name.clone())),
            Thing::Album(card) => self.visit(Place::Album(
                card.id.clone(),
                card.title.clone(),
                card.artist.clone(),
            )),
            Thing::List(card) => self.open_card(card.clone()),
            Thing::Song(_) => {}
        }
    }

    /// Una lista encontrada: la propia se abre, y la de otro se enseña donde
    /// se puede oír y guardar.
    fn open_card(&mut self, card: ListCard) {
        if card.source == Source::Local {
            if let Ok(id) = card.id.parse() {
                self.show_list(id);
            }
            return;
        }
        let (source, list) = (card.source, card.id.clone());
        self.busy(true);
        self.ask(Cmd::CatalogList { source, list }, move |m, answer| {
            m.busy(false);
            match answer {
                Ok(Answer::Tracks { tracks, total, .. }) if !tracks.is_empty() => {
                    m.main(|g| {
                        g.set_import_url(SharedString::new());
                        g.set_page(4);
                    });
                    m.page(4);
                    m.imported(Import {
                        name: card.name,
                        total,
                        read: total,
                        found: tracks,
                        ..Import::default()
                    });
                }
                Ok(_) => m.say(t!("Esa lista está vacía.")),
                Err(fault) => m.complain(&fault),
            }
        });
    }

    // ---- Lo que aquí no suena

    fn fold(&mut self) {
        let finder = &mut self.pages.finder;
        finder.unfolded += 1;
        (finder.waiting, finder.seeking) = (None, None);
        for quick in [false, true] {
            self.find_ui(quick, |g| {
                g.set_open_at(-1);
                g.set_open_list(SharedString::new());
                g.set_other_state(0);
            });
        }
    }

    /// Aquí no suena: enseña dónde se abre y busca otra versión que sí.
    fn unfold(&mut self, which: usize, i: usize, song: &Song) {
        let quick = which == QUICK;
        let open = self.find_get(quick, false, |g| {
            g.get_open_at() == i as i32 && g.get_open_list() == SHELVES[which]
        });
        self.fold();
        if open {
            return;
        }
        self.find_ui(quick, |g| {
            g.set_open_list(SHELVES[which].into());
            g.set_open_at(i as i32);
        });
        self.look_twin(which, song.clone());
    }

    fn look_twin(&mut self, which: usize, want: Song) {
        let near = [which, FIND].into_iter().flat_map(|n| self.things(n));
        let near = near.filter_map(Thing::song);
        if let Some(twin) = catalog::twin(&want, near, !self.hunting()).cloned() {
            return self.show_twin(Some(twin));
        }
        self.other_state(1);
        // Preguntar ahora cancelaría la búsqueda: se mira con lo que traiga.
        if self.hunting() {
            self.pages.finder.waiting = Some((which, want));
            return;
        }
        let query = Query {
            text: plain(&catalog::plainly(&want), 200),
            kind: What::Song,
            filters: Filters {
                full: true,
                ..Filters::default()
            },
            limit: 10,
            ..Query::default()
        };
        let turn = self.pages.finder.unfolded;
        self.pages.finder.seeking = Some((0, want));
        let order = self.ask(Cmd::CatalogSearch(query), move |m, answer| {
            if m.pages.finder.unfolded != turn {
                return;
            }
            // Sin nada, es que ya salió con un aviso.
            let Some((_, want)) = m.pages.finder.seeking.take() else {
                return;
            };
            match answer {
                Ok(Answer::Catalog(found)) => {
                    let songs: Vec<Song> = found.songs.into_iter().map(Song::clean).collect();
                    m.show_twin(catalog::twin(&want, &songs, true).cloned());
                }
                // Otra página de la búsqueda ocupó su lugar: se mira al acabar.
                Ok(_) if m.hunting() => m.pages.finder.waiting = Some((which, want)),
                // Nadie contestó: no se dice nada.
                _ => m.other_state(0),
            }
        });
        if let Some(seeking) = &mut self.pages.finder.seeking {
            seeking.0 = order;
        }
    }

    fn show_twin(&mut self, twin: Option<Song>) {
        let state = if twin.is_some() { 2 } else { 3 };
        self.shelve(OTHER, twin.into_iter().map(Thing::Song).collect());
        self.other_state(state);
        self.thing_cover("other", 0);
    }

    fn other_state(&self, state: i32) {
        for quick in [false, true] {
            self.find_ui(quick, |g| g.set_other_state(state));
        }
    }

    /// Abre una canción en otro servicio. El enlace exacto se busca al pulsar.
    fn open_song(&mut self, song: &Song, service: Service) {
        if let Some((url, true)) = song.link(service) {
            return self.leave(service, url);
        }
        self.say(&tf!("Abriendo {}…", service.label()));
        let known = song.link(service).map(|(url, _)| url.to_owned());
        let song = song.clone();
        self.ask(Cmd::CatalogOpenLink { song, service }, move |m, answer| {
            let url = match answer {
                Ok(Answer::OpenLink { url, .. }) => Some(url),
                _ => known,
            };
            m.leave(service, &url.unwrap_or_default());
        });
    }

    fn leave(&self, service: Service, url: &str) {
        if !url.starts_with(service.home()) || !go_out(url) {
            self.say(t!("No se pudo abrir ese enlace."));
        }
    }

    /// El enlace `n` de un artista o de un álbum.
    fn open_site(&self, sites: &[Site], n: i32) {
        let service = at(&Service::ALL, n).copied();
        let site = sites.iter().find_map(|site| match site {
            Site::Outside {
                service: s, url, ..
            } if Some(*s) == service => Some((*s, url)),
            _ => None,
        });
        if let Some((service, url)) = site {
            self.leave(service, url);
        }
    }
}

// ----------------------------------------------------- artista y álbum

impl Music {
    /// Abre la página de un artista o de un álbum, y recuerda por dónde se
    /// vino.
    fn visit(&mut self, to: Place) {
        let page = self.lily(-1, |g| g.get_page());
        let finder = &mut self.pages.finder;
        let from = match &finder.here {
            // Sin ventana manda lo último que se abrió.
            Some(here) if matches!(page, -1 | 11 | 12) => here.clone(),
            _ => Place::Page(page.max(0)),
        };
        finder.trail.extend(Some(from).filter(|from| *from != to));
        if finder.trail.len() > STEPS {
            finder.trail.remove(0);
        }
        self.arrive(to);
    }

    fn back(&mut self) {
        if let Some(to) = self.pages.finder.trail.pop() {
            self.arrive(to);
        }
    }

    /// Se eligió una página en la barra: ya no hay a dónde volver.
    pub(super) fn forget_trail(&mut self) {
        self.pages.finder.trail.clear();
        self.find_ui(false, |g| g.set_can_back(false));
    }

    fn arrive(&mut self, to: Place) {
        let back = !self.pages.finder.trail.is_empty();
        self.find_ui(false, |g| g.set_can_back(back));
        self.fold();
        let page = match &to {
            Place::Page(page) => *page,
            Place::Artist(..) => 11,
            Place::Album(..) => 12,
        };
        self.main(|g| g.set_page(page));
        self.pages.finder.here = Some(to.clone());
        self.page(page);
        match to {
            Place::Page(_) => {}
            // Al volver de uno de sus discos, sigue como estaba.
            Place::Artist(id, name) => {
                if self.pages.finder.artist_of.as_ref() != self.pages.finder.here.as_ref() {
                    self.load_artist(id, name);
                }
            }
            Place::Album(id, title, artist) => {
                if self.pages.finder.album_of.as_ref() != self.pages.finder.here.as_ref() {
                    self.load_album(id, title, artist);
                }
            }
        }
    }

    /// La tarjeta que ya se vio de una página: con ella se pinta su cabecera
    /// mientras llega lo demás.
    fn card_of(&self, bare: &Thing) -> Option<&Thing> {
        [ARTISTS, ALBUMS, WORKS, WEEK, YOURS]
            .into_iter()
            .flat_map(|n| self.things(n))
            .find(|thing| thing.same(bare))
    }

    fn load_artist(&mut self, id: String, name: String) {
        let bare = Thing::Artist(ArtistCard {
            id: id.clone(),
            name: name.clone(),
            ..ArtistCard::default()
        });
        let item = self.dressed_thing(ARTISTS, self.card_of(&bare).unwrap_or(&bare));
        self.pages.finder.artist_of = Some(Place::Artist(id.clone(), name.clone()));
        self.pages.finder.artist = Artist::default();
        self.find_ui(false, |g| {
            g.set_artist(item);
            g.set_artist_state(0);
            g.set_artist_late(false);
            g.set_artist_line(SharedString::new());
            g.set_photo_by(SharedString::new());
            g.set_credits(SharedString::new());
        });
        self.shelve(FAME, Vec::new());
        self.shelve(WORKS, Vec::new());
        self.ask_artist(id, name, false);
    }

    /// Con `again` es la segunda vez: si no llega nada mejor, se queda lo que
    /// había.
    fn ask_artist(&mut self, id: String, name: String, again: bool) {
        let place = Place::Artist(id.clone(), name.clone());
        self.ask(Cmd::CatalogArtist { artist: id, name }, move |m, answer| {
            if m.pages.finder.artist_of.as_ref() != Some(&place) {
                return;
            }
            let late = matches!(&answer, Ok(Answer::Artist(a)) if half(&a.errors));
            let state = match answer {
                Ok(Answer::Artist(artist)) => m.show_artist(artist, again),
                Err(fault) => why([&fault]),
                Ok(_) => 3,
            };
            if again && state != 1 {
                return;
            }
            m.find_ui(false, |g| {
                g.set_artist_late(late);
                g.set_artist_state(state);
            });
            if state != 1 {
                // Al volver a entrar se pregunta otra vez.
                m.pages.finder.artist_of = None;
            } else if late && !again {
                m.half_page(place);
            }
        });
    }

    /// A esta página le faltan cosas que aún pueden llegar.
    fn half_page(&mut self, place: Place) {
        let finder = &mut self.pages.finder;
        if !finder.halves.contains(&place) {
            finder.halves.push(place);
        }
        later(&finder.half, HALF, Self::ask_halves);
    }

    /// Pide otra vez, y es la última, lo que llegó a medias y aún se ve.
    fn ask_halves(&mut self) {
        for place in std::mem::take(&mut self.pages.finder.halves) {
            let finder = &self.pages.finder;
            if ![&finder.artist_of, &finder.album_of].contains(&&Some(place.clone())) {
                continue;
            }
            match place {
                Place::Artist(id, name) => self.ask_artist(id, name, true),
                Place::Album(id, title, artist) => self.ask_album(id, title, artist, true),
                Place::Page(_) => {}
            }
        }
    }

    /// Devuelve cómo queda la página: 1 lista o, si no, [`why`].
    fn show_artist(&mut self, mut artist: Artist, again: bool) -> i32 {
        if artist.top.is_empty() && artist.albums.is_empty() {
            return why(artist.errors.iter().map(|d| &d.fault));
        }
        let mut item = catalog::artist_page(&artist);
        if let Some(cover) = self.pages.covers.of(&art_of(&artist.card.art)) {
            (item.art, item.tint) = (cover.image.clone(), cover.tint);
        }
        self.find_ui(false, |g| {
            g.set_artist(item);
            g.set_photo_by(artist.photo_by.as_str().into());
        });
        let songs = std::mem::take(&mut artist.top).into_iter().take(WORKED);
        let songs = songs.map(|s| Thing::Song(s.clean())).collect();
        let albums = std::mem::take(&mut artist.albums);
        let newest = albums.iter().find(|a| !a.id.is_empty()).cloned();
        let name = artist.card.name.clone();
        self.pages.finder.artist = artist;
        self.shelve(FAME, songs);
        let albums = albums.into_iter().take(WORKED).map(Thing::Album);
        self.shelve(WORKS, albums.collect());
        self.head_cover();
        self.often(&name);
        if let Some(newest) = newest {
            self.credit_artist(newest, again);
        }
        1
    }

    /// «Lo escuchas a menudo», si es verdad.
    fn often(&mut self, name: &str) {
        let (mine, place) = (catalog::words(name), self.pages.finder.artist_of.clone());
        let history = Cmd::History {
            offset: 0,
            limit: MAX_PAGE,
        };
        self.ask(history, move |m, answer| {
            let Ok(Answer::Tracks { tracks, .. }) = answer else {
                return;
            };
            let heard = tracks
                .iter()
                .filter(|t| catalog::words(&t.artist) == mine)
                .count();
            if heard >= 3 && m.pages.finder.artist_of == place {
                let line = t!("Lo escuchas a menudo");
                m.find_ui(false, |g| g.set_artist_line(line.into()));
            }
        });
    }

    /// Quién hizo su último disco.
    fn credit_artist(&mut self, newest: AlbumCard, again: bool) {
        let place = self.pages.finder.artist_of.clone();
        let AlbumCard {
            id: album,
            title,
            artist,
            ..
        } = newest;
        let of = title.clone();
        let cmd = Cmd::CatalogAlbum {
            album,
            title,
            artist,
        };
        self.ask(cmd, move |m, answer| {
            if let Ok(Answer::Album(album)) = answer
                && m.pages.finder.artist_of == place
            {
                let line = catalog::credit_line(&album.credits);
                m.find_ui(false, |g| {
                    g.set_credits_of(of.into());
                    g.set_credits(line);
                });
                if let Some(place) = place.filter(|_| half(&album.errors) && !again) {
                    m.half_page(place);
                }
            }
        });
    }

    fn load_album(&mut self, id: String, title: String, artist: String) {
        let bare = Thing::Album(AlbumCard {
            id: id.clone(),
            title: title.clone(),
            artist: artist.clone(),
            ..AlbumCard::default()
        });
        let known = self.card_of(&bare);
        let item = self.dressed_thing(ALBUMS, known.unwrap_or(&bare));
        let line = match known {
            Some(Thing::Album(card)) => catalog::album_line(card),
            _ => SharedString::new(),
        };
        self.pages.finder.album_of = Some(Place::Album(id.clone(), title.clone(), artist.clone()));
        self.pages.finder.album = AlbumCard {
            artist: artist.clone(),
            ..AlbumCard::default()
        };
        self.find_ui(false, |g| {
            g.set_album(item);
            g.set_album_line(line);
            // Lo del disco anterior no vale para este.
            g.set_album_size(SharedString::new());
            g.set_album_label(SharedString::new());
            g.set_made_by(ModelRc::default());
            g.set_tracks_here(0);
            g.set_album_late(false);
            g.set_album_state(0);
        });
        self.shelve(TRACKS, Vec::new());
        self.ask_album(id, title, artist, false);
    }

    fn ask_album(&mut self, id: String, title: String, artist: String, again: bool) {
        let place = Place::Album(id.clone(), title.clone(), artist.clone());
        let cmd = Cmd::CatalogAlbum {
            album: id,
            title,
            artist,
        };
        self.ask(cmd, move |m, answer| {
            if m.pages.finder.album_of.as_ref() != Some(&place) {
                return;
            }
            let late = matches!(&answer, Ok(Answer::Album(a)) if half(&a.errors));
            let state = match answer {
                Ok(Answer::Album(album)) => {
                    m.show_album(album);
                    1
                }
                _ if again => return,
                Err(fault) => {
                    if fault.code == Code::Disabled {
                        m.say(t!(
                            "Para ver un álbum, enciende el catálogo en Ajustes › LilyMusic."
                        ));
                    }
                    why([&fault])
                }
                Ok(_) => 3,
            };
            m.find_ui(false, |g| {
                g.set_album_late(late);
                g.set_album_state(state);
            });
            if state != 1 {
                m.pages.finder.album_of = None;
            } else if late && !again {
                m.half_page(place);
            }
        });
    }

    fn show_album(&mut self, album: Album) {
        let mut item = catalog::album(&album.card, false);
        if let Some(cover) = self.pages.covers.of(&art_of(&album.card.art)) {
            (item.art, item.tint) = (cover.image.clone(), cover.tint);
        }
        let songs: Vec<Song> = album
            .songs
            .into_iter()
            .take(SUNG)
            .map(Song::clean)
            .collect();
        let here = songs.iter().filter(|s| s.track().is_some()).count();
        let made = ModelRc::new(VecModel::from(catalog::made_by(&album.credits)));
        self.find_ui(false, |g| {
            g.set_album(item);
            g.set_album_line(catalog::album_line(&album.card));
            g.set_album_size(catalog::album_size(&songs));
            g.set_album_label(album.label.as_str().into());
            g.set_made_by(made);
            g.set_tracks_here(here as i32);
        });
        self.pages.finder.album = album.card;
        self.shelve(TRACKS, songs.into_iter().map(Thing::Song).collect());
        self.head_cover();
    }

    /// Pone todo lo que suene de un estante.
    fn play_things(&mut self, which: usize) {
        let songs = self.things(which).iter().filter_map(Thing::song);
        let (tracks, _) = catalog::playable(songs, 0);
        self.play_queue(tracks, 0);
    }

    /// Lo suyo que suena y música libre de su estilo, barajado.
    fn mix_artist(&mut self) {
        let songs = self.things(FAME).iter().filter_map(Thing::song);
        let (mine, _) = catalog::playable(songs, 0);
        let artist = &self.pages.finder.artist;
        let style = artist.genres.first().unwrap_or(&artist.card.name);
        let Some(cmd) = self.free_search(plain(style, 80), 0) else {
            return self.play_queue(mine, 0);
        };
        self.ask(cmd, move |m, answer| {
            use rand::seq::SliceRandom;
            let found = match answer {
                Ok(Answer::Tracks { tracks, .. }) => tracks,
                Err(fault) if mine.is_empty() => return m.complain(&fault),
                _ => Vec::new(),
            };
            let mut all = home_mix::fill_up(&mine, found);
            all.extend(mine);
            if all.is_empty() {
                return m.say(t!("No encontramos música libre de ese estilo."));
            }
            all.shuffle(&mut rand::thread_rng());
            m.play_queue(all, 0);
        });
    }

    // ---- Órdenes

    pub(super) fn act_find(&mut self, name: &str, n: i32, text: &str) {
        match name {
            "find" => self.find(n == 1, text),
            "quick" => self.quick(text),
            "finder" => self.toggle_finder(),
            "slim" => {
                self.prefs.slim = n == 1;
                self.keep();
            }
            "back" => self.back(),
            "rights" => {
                if !go_out(&self.pages.finder.rights) {
                    self.say(t!("Esa canción no tiene página."));
                }
            }
            "forget-asked" => {
                self.pages.finder.asked.clear();
                self.show_asked();
            }
            "artist" | "album" | "found-list" => {
                if let Ok(i) = usize::try_from(n) {
                    self.act_thing(text, i, "open");
                }
            }
            "artist-again" | "album-again" => {
                if let Some(here) = self.pages.finder.here.clone() {
                    self.arrive(here);
                }
            }
            "artist-songs" => {
                let name = match &self.pages.finder.here {
                    Some(Place::Artist(_, name)) => name.clone(),
                    _ => return,
                };
                self.find_song(&name);
            }
            "play-artist" => self.play_things(FAME),
            "play-album" => self.play_things(TRACKS),
            "mix-artist" => self.mix_artist(),
            "artist-open" => self.open_site(&self.pages.finder.artist.sites, n),
            "album-open" => self.open_site(&self.pages.finder.album.sites, n),
            "album-artist" => {
                let card = &self.pages.finder.album;
                self.visit(Place::Artist(card.artist_id.clone(), card.artist.clone()));
            }
            "keep-album" => {
                let songs = self.things(TRACKS).iter().filter_map(Thing::song);
                let (tracks, _) = catalog::playable(songs, usize::MAX);
                let title = plain(&self.pages.finder.album.title, 60);
                if !tracks.is_empty() {
                    self.new_list(title, tracks, false);
                }
            }
            "mix" => self.play_mix(n),
            "fresh" => self.ask_fresh(),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- inicio

impl Music {
    /// Las mezclas de esta hora y las novedades: al abrir Inicio.
    pub(super) fn propose(&mut self) {
        self.ask_fresh();
        // Adivinando, lo último que se oyó sería la respuesta.
        if self.veiled() {
            return;
        }
        let (offset, limit) = (0, MAX_PAGE);
        self.ask(Cmd::History { offset, limit }, move |m, answer| {
            let Ok(Answer::Tracks { tracks: heard, .. }) = answer else {
                return;
            };
            m.ask(Cmd::Favorites { offset, limit }, move |m, answer| {
                let liked = match answer {
                    Ok(Answer::Tracks { tracks, .. }) => tracks,
                    _ => Vec::new(),
                };
                let (_, month, day, hour) = local_date();
                m.pages.finder.mixes = home_mix::mixes(&heard, &liked, hour, month * 31 + day);
                m.show_mixes();
            });
        });
    }

    pub(super) fn show_mixes(&self) {
        let finder = &self.pages.finder;
        let first = self.queue.first().map(key);
        for (i, mix) in finder.mixes.iter().enumerate() {
            let on = finder.mixed.as_ref();
            let item = FindItem {
                title: mix.name().into(),
                who: mix.about().into(),
                version: i32::from(mix.mood),
                current: on
                    .is_some_and(|(mood, key)| *mood == mix.mood && first.as_ref() == Some(key)),
                ..FindItem::default()
            };
            match finder.mix_rows.row_data(i) {
                Some(old) if old == item => {}
                Some(_) => finder.mix_rows.set_row_data(i, item),
                None => finder.mix_rows.push(item),
            }
        }
        let own = finder.mixes.iter().any(Mix::own);
        self.find_ui(false, |g| g.set_mixes_own(own));
    }

    /// Pone una mezcla. Lo que falta hasta llenarla se busca en las fuentes
    /// libres y va detrás; una propuesta es solo eso.
    fn play_mix(&mut self, n: i32) {
        let finder = &self.pages.finder;
        let Some(mix) = at(&finder.mixes, n).cloned() else {
            return;
        };
        if at(&finder.mix_rows.iter().collect::<Vec<_>>(), n).is_some_and(|m| m.current) {
            return self.command("toggle", false);
        }
        let mood = mix.mood;
        if mix.own() {
            self.pages.finder.mixed = mix.songs.first().map(|t| (mood, key(t)));
            self.play_queue(mix.songs.clone(), 0);
        }
        // Cada día, otra página de resultados.
        let (_, _, day, _) = local_date();
        let Some(cmd) = self.free_search(mix.query().into(), day % 3) else {
            return;
        };
        self.ask(cmd, move |m, answer| {
            let found = match answer {
                Ok(Answer::Tracks { tracks, .. }) => tracks,
                Err(fault) if !mix.own() => return m.complain(&fault),
                _ => return,
            };
            let tracks = home_mix::fill_up(&mix.songs, found);
            if mix.own() {
                // Si mientras tanto se puso otra cosa, no se le añade nada.
                let still = m.queue.first().is_some_and(|t| t.same(&mix.songs[0]));
                if still && !tracks.is_empty() {
                    m.tell(Cmd::QueueAdd {
                        tracks,
                        next: false,
                    });
                }
                return;
            }
            let Some(first) = tracks.first().map(key) else {
                return m.say(t!("Nada por aquí"));
            };
            m.pages.finder.mixed = Some((mood, first));
            m.play_queue(tracks, 0);
        });
    }

    /// Lo que salió esta semana y lo nuevo de los artistas que se oyen. El
    /// motor lo guarda medio día: preguntar cada vez no cuesta nada.
    fn ask_fresh(&mut self) {
        if !self.prefs.catalog {
            return self.show_fresh(Err(Fault::new(Code::Disabled, "")));
        }
        if self.things(WEEK).is_empty() && self.things(YOURS).is_empty() {
            self.find_ui(false, |g| g.set_fresh_state(0));
        }
        self.ask(Cmd::CatalogFresh { days: 7 }, |m, answer| {
            m.show_fresh(answer);
        });
    }

    fn show_fresh(&mut self, answer: Result<Answer, Fault>) {
        let state = match answer {
            Ok(Answer::Fresh(fresh)) => {
                let none = fresh.week.is_empty() && fresh.yours.is_empty();
                let why = why(fresh.errors.iter().map(|d| &d.fault));
                if none && why != 3 {
                    why
                } else {
                    let news = catalog::news(fresh.yours.len());
                    self.find_ui(false, |g| g.set_news(news.into()));
                    for (which, cards) in [(WEEK, fresh.week), (YOURS, fresh.yours)] {
                        let cards = cards.into_iter().take(NEWS).map(Thing::Album);
                        self.shelve(which, cards.collect());
                    }
                    1
                }
            }
            Err(fault) if fault.code == Code::Disabled => {
                self.find_ui(false, |g| g.set_news(SharedString::new()));
                self.shelve(WEEK, Vec::new());
                self.shelve(YOURS, Vec::new());
                3
            }
            Err(fault) if fault.code == Code::Network => 2,
            _ => 4,
        };
        self.find_ui(false, |g| g.set_fresh_state(state));
    }
}

// --------------------------------------------------- lo que suena ahora

impl Music {
    /// La licencia y la onda de lo que suena. Se piden cuando alguien las va a
    /// ver, y las de una canción no se quedan con la siguiente.
    pub(super) fn about_now(&mut self) {
        let track = self.now.clone().filter(|_| !self.veiled());
        let now = track.as_ref().map(key);
        if now.is_some() && now == self.pages.finder.about {
            return;
        }
        self.pages.finder.about = None;
        self.show_rights(None);
        if let Some(track) = track.filter(|_| self.in_view() && self.engine.is_some()) {
            self.ask_about(track);
        }
    }

    fn ask_about(&mut self, track: Track) {
        let (mine, song) = (key(&track), Song::from(track.clone()));
        self.pages.finder.about = Some(mine.clone());
        // Las emisoras no tienen onda, ni licencia que enseñar.
        if matches!(track.source, Source::Radio | Source::Preview) {
            return;
        }
        if track.source != Source::Local {
            // La que se encontró buscando ya trae su licencia.
            let shelves = self.pages.finder.shelves.iter();
            let known = shelves
                .flat_map(|shelf| &shelf.things)
                .filter_map(Thing::song)
                .find(|s| s.rights().is_some() && catalog::holds(s, &track))
                .cloned();
            if let Some(known) = known {
                self.show_rights(Some((&track, &known)));
            } else {
                let (key, song) = (mine.clone(), song.clone());
                self.ask(Cmd::CatalogSong { song }, move |m, answer| {
                    if m.pages.finder.about.as_ref() != Some(&key) {
                        return;
                    }
                    match answer {
                        Ok(Answer::Song(song)) => m.show_rights(Some((&track, &song.clean()))),
                        // Hay que enseñarla: se pide otra vez en cuanto se pueda.
                        _ => m.pages.finder.about = None,
                    }
                });
            }
        }
        self.ask(Cmd::Wave { song }, move |m, answer| {
            if let Ok(Answer::Wave { peaks }) = answer
                && m.pages.finder.about.as_ref() == Some(&mine)
            {
                let peaks = ModelRc::new(VecModel::from(peaks));
                m.find_ui(false, |g| g.set_peaks(peaks));
            }
        });
    }

    /// Sin nada, se borran la licencia y la onda.
    fn show_rights(&mut self, of: Option<(&Track, &Song)>) {
        let known = of.and_then(|(track, song)| Some((track, song.rights()?)));
        let (whole, short) = known.map_or_else(Default::default, |(t, r)| catalog::rights(t, r));
        // Su página manda; sin ella, la de la licencia.
        self.pages.finder.rights = known.map_or_else(String::new, |(track, rights)| {
            if track.link.is_empty() {
                rights.url.clone()
            } else {
                track.link.clone()
            }
        });
        self.find_ui(false, |g| {
            g.set_rights(whole);
            g.set_rights_short(short);
            if of.is_none() {
                g.set_peaks(ModelRc::default());
            }
        });
    }

    /// Se encendió o se apagó algo suyo en Ajustes.
    pub(super) fn catalog_changed(&mut self) {
        self.tell(self.catalog_config());
        if self.engine.is_some() {
            self.ask_fresh();
        }
    }

    /// Lo que se le cuenta al motor del catálogo.
    pub(in super::super) fn catalog_config(&self) -> Cmd {
        let p = &self.prefs;
        let mine = Service::ALL.into_iter().zip(p.services);
        Cmd::CatalogConfig {
            on: Some(p.catalog),
            services: Some(mine.filter_map(|(s, on)| on.then_some(s)).collect()),
            country: country(),
            // Los fragmentos de Apple piden su insignia oficial.
            previews: Some(false),
        }
    }
}

// ----------------------------------------------------- buscador flotante

impl Music {
    /// El atajo lo abre y lo cierra.
    pub(in super::super) fn toggle_finder(&mut self) {
        if self.pages.finder.window.is_some() {
            self.close_finder();
        } else if !self.veiled && !self.silent() {
            self.open_finder();
        }
    }

    fn open_finder(&mut self) {
        let Some(w) = self.w.upgrade() else { return };
        let made = match crate::ui::popup(LilyFinder::new) {
            Ok(made) => made,
            Err(e) => return eprintln!("lily: no se pudo crear el buscador flotante: {e}"),
        };
        crate::plugins::inherit(&w, &made.global::<Theme>());
        connect(&made.global::<Lily>(), false);
        made.global::<Lily>()
            .set_tint(w.global::<Lily>().get_tint());
        let g = made.global::<LilyFind>();
        let shelves = &self.pages.finder.shelves;
        g.set_songs(ModelRc::from(shelves[QUICK].model.clone()));
        g.set_other(ModelRc::from(shelves[OTHER].model.clone()));
        let weak = made.as_weak();
        made.on_drag(move || {
            if let Some(made) = weak.upgrade() {
                made.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        });
        made.on_leave(|| with(Self::close_finder));
        made.on_expand(|| with(Self::expand_finder));
        // Al irse a otra ventana se cierra; antes de tener el foco, no.
        let had = Cell::new(false);
        made.window().on_winit_window_event(move |_, event| {
            if let WindowEvent::Focused(on) = event
                && had.replace(*on)
                && !on
            {
                with(Self::close_finder);
            }
            EventResult::Propagate
        });
        made.window().on_close_requested(|| {
            with(Self::close_finder);
            CloseRequestResponse::HideWindow
        });
        if let Some(at) = above(&w) {
            made.window().set_position(at);
        }
        if let Err(e) = made.show() {
            return eprintln!("lily: no se pudo mostrar el buscador flotante: {e}");
        }
        if let Some(hwnd) = crate::system::native_hwnd(made.window()) {
            crate::system::round_window(hwnd, w.global::<Theme>().get_divider());
            crate::system::bring_to_front(hwnd);
        }
        self.pages.finder.window = Some(made);
        self.show();
        self.quick("");
    }

    pub(in super::super) fn close_finder(&mut self) {
        let Some(made) = self.pages.finder.window.take() else {
            return;
        };
        let _ = made.hide();
        // Fuera de aquí dentro: puede estar en medio de su propio clic.
        Timer::single_shot(Duration::ZERO, move || drop(made));
        let hunt = self.hunt(true);
        hunt.turn += 1;
        hunt.hold.stop();
        (hunt.held, hunt.query) = (None, Query::default());
        if std::mem::take(&mut hunt.order) != 0 {
            self.tell(Cmd::CatalogCancel);
        }
        self.fold();
        self.shelve(QUICK, Vec::new());
        if !self.in_view() {
            self.drop_covers();
        }
    }

    /// Lo escrito, en la ventana de DisCol y con todo lo que se encuentre.
    fn expand_finder(&mut self) {
        let Some(made) = &self.pages.finder.window else {
            return;
        };
        let text = made.global::<Lily>().get_query();
        self.close_finder();
        Timer::single_shot(Duration::ZERO, crate::ui::show_main);
        self.main(|g| g.set_page(1));
        self.opened();
        self.find_all(&text);
    }

    /// Se escribió en el flotante. Sin nada escrito, lo último que sonó.
    fn quick(&mut self, text: &str) {
        let query = Query {
            text: plain(text, 500),
            kind: What::Song,
            limit: 8,
            ..Query::default()
        };
        let empty = query.text.is_empty();
        self.start(true, query);
        if !empty {
            return;
        }
        let turn = self.hunt(true).turn;
        if self.veiled() {
            return self.shelve(QUICK, Vec::new());
        }
        let history = Cmd::History {
            offset: 0,
            limit: 5,
        };
        self.ask(history, move |m, answer| {
            if m.hunt(true).turn == turn
                && let Ok(Answer::Tracks { tracks, .. }) = answer
            {
                let songs = tracks.into_iter().filter_map(Track::clean);
                let songs = songs.map(|t| Thing::Song(Song::from(t)));
                m.shelve(QUICK, songs.collect());
            }
        });
    }
}

/// Centrado y algo arriba, en la pantalla donde está DisCol.
fn above(w: &AppWindow) -> Option<PhysicalPosition> {
    let wide = 570. * w.window().scale_factor();
    w.window()
        .with_winit_window(|w| {
            let screen = w.current_monitor().or_else(|| w.primary_monitor())?;
            let (at, size) = (screen.position(), screen.size());
            Some(PhysicalPosition::new(
                at.x + (size.width as f32 - wide) as i32 / 2,
                at.y + size.height as i32 / 5,
            ))
        })
        .flatten()
}

#[cfg(feature = "mock")]
impl Music {
    /// Muestras para la app falsa, como si el motor acabara de contestar.
    pub(super) fn demo_finder(
        &mut self,
        heard: &[Track],
        found: Found,
        artist: Artist,
        album: Album,
        fresh: dl_music::proto::Fresh,
    ) {
        let first = found.songs.iter().take(5).cloned();
        self.shelve(QUICK, first.map(Thing::Song).collect());
        self.hunt(false).query.text = "luna".into();
        self.show_found(false, found, true);
        let states = (self.show_artist(artist, true), 1);
        self.show_album(album);
        self.show_fresh(Ok(Answer::Fresh(fresh)));
        self.pages.finder.mixes = home_mix::mixes(heard, &[], 21, 0);
        self.show_mixes();
        self.find_ui(false, |g| {
            g.set_artist_state(states.0);
            g.set_album_state(states.1);
            g.set_artist_line(t!("Lo escuchas a menudo").into());
        });
    }
}

#[cfg(test)]
#[path = "finder_tests.rs"]
mod tests;
