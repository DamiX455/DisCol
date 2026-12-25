//! Las páginas de LilyMusic: inicio, búsqueda, biblioteca, listas, importar,
//! cola, sonido y resumen. Cada lista guarda sus canciones y las filas que se
//! ven; las carátulas se piden al pintar la fila y caben en unos pocos MB.

use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    rc::Rc,
};

use dl_music::{
    friends,
    proto::{
        Answer, Cmd, Format, Import, LyricHit, MAX_PAGE, Playlist, Queue, Repeat, Source, Stats,
        Top, Track, plain,
    },
};
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::{Mode, Music, Saved, explain, prefs, source_name, with};
use crate::{LilyBar, LilyHit, LilyList, LilySong, bridge::Pixels};

#[path = "catalog.rs"]
mod catalog;
#[cfg(feature = "mock")]
#[path = "demo.rs"]
mod demo;
#[path = "finder.rs"]
mod finder;
#[cfg(test)]
#[path = "flow_tests.rs"]
mod flow_tests;
#[path = "home_mix.rs"]
mod home_mix;

const RECENT: usize = 0;
const STATIONS: usize = 1;
const RESULTS: usize = 2;
const SHELF: usize = 3;
const LIST: usize = 4;
const FOUND: usize = 5;
const QUEUE: usize = 6;
const TOP: usize = 7;
/// Los nombres con los que la interfaz llama a cada lista.
const NAMES: [&str; 8] = [
    "recent", "stations", "results", "shelf", "list", "found", "queue", "top",
];
/// Filas de una lista larga: más allá, se pone entera pero no se enseña.
const MAX_ROWS: usize = 1000;
/// Canciones que se piden de una vez.
const PAGE: u32 = 100;
/// Accesos rápidos de Inicio que son canciones.
const QUICK: usize = 5;
/// Faltando estas filas para el final se pide la página siguiente.
const AHEAD: usize = 15;
/// Carátulas en memoria, en bytes.
const COVERS: usize = 3 * 1024 * 1024;
/// Carátulas que se preparan a la vez.
const FLYING: usize = 4;
/// Un archivo de carátula más grande que esto no se abre.
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// Lo que se ve y lo que se busca de cada género.
const GENRES: [(&str, &str); 12] = [
    ("Lo-fi", "lofi"),
    ("Electrónica", "electronic"),
    ("Rock", "rock"),
    ("Hip-hop", "hip hop"),
    ("Pop", "pop"),
    ("Jazz", "jazz"),
    ("Clásica", "classical"),
    ("Ambiente", "ambient"),
    ("Folk", "folk"),
    ("Metal", "metal"),
    ("Latina", "latin"),
    ("Banda sonora", "soundtrack"),
];

/// Plano, graves, voces, sonrisa, suave y auriculares, en dB.
const PRESETS: [[f32; 10]; 6] = [
    [0.; 10],
    [6., 5., 4., 2., 0., 0., 0., 0., 0., 0.],
    [-3., -2., -1., 1., 3., 4., 4., 3., 1., 0.],
    [5., 4., 2., 0., -2., -2., 0., 2., 4., 5.],
    [1., 1., 0., 0., 0., -1., -2., -3., -4., -5.],
    [4., 3., 1., 0., -1., 0., 1., 2., 3., 2.],
];

type Key = (Source, String);

fn key(track: &Track) -> Key {
    (track.source, track.id.clone())
}

#[derive(Default)]
struct Rows {
    tracks: Vec<Track>,
    model: Rc<VecModel<LilySong>>,
    /// Las que hay en total, aunque no estén todas aquí.
    total: usize,
    /// Ya se pidió la página siguiente.
    asked: bool,
}

/// Guardar lo importado: solo está hecho cuando el motor lo dice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Save {
    #[default]
    No,
    Going,
    Done,
}

/// Las carátulas del catálogo se piden por su nombre y no por una canción:
/// aquí van como si fueran una, de una fuente que no se escucha entera.
fn art_of(art: &str) -> Track {
    Track {
        source: Source::Preview,
        id: art.into(),
        title: String::new(),
        artist: String::new(),
        album: String::new(),
        dur_ms: 0,
        art: String::new(),
        genre: String::new(),
        link: String::new(),
    }
}

struct Cover {
    key: Key,
    image: slint::Image,
    tint: Color,
    /// El lado con el que se pidió.
    side: u32,
    bytes: usize,
}

/// Para quién es una carátula.
#[derive(Clone, Copy, PartialEq, Eq)]
enum To {
    Rows,
    /// Lo que suena, en grande.
    Now,
    /// El artista o el álbum de la página abierta.
    Head,
}

#[derive(Default)]
struct Covers {
    /// De la más antigua a la más nueva.
    have: VecDeque<Cover>,
    /// La última que se pide es la primera que se busca: es la que se ve.
    wanted: Vec<(Track, u32)>,
    flying: Vec<(Key, u32)>,
    /// Canciones sin carátula: no se vuelve a preguntar.
    none: HashSet<Key>,
    /// Las últimas filas de esta página que salieron a la vista.
    seen: VecDeque<(String, usize)>,
    /// Se soltaron al esconderse la ventana.
    lost: bool,
}

impl Covers {
    fn of(&self, track: &Track) -> Option<&Cover> {
        let mine = |c: &&Cover| c.key.0 == track.source && c.key.1 == track.id;
        self.have.iter().find(mine)
    }
}

#[derive(Default)]
pub(super) struct Library {
    rows: [Rows; 8],
    lists: Vec<Playlist>,
    /// La lista abierta, por su identificador.
    open: Option<i64>,
    /// Cambia con cada cambio de la lista abierta. Las posiciones que se
    /// pidieron con otro número ya no valen.
    list_turn: u64,
    /// Las filas de la lista abierta son las que tiene el motor.
    steady: bool,
    /// El número de la orden de la búsqueda en curso; 0, ninguna.
    search: u64,
    /// Cuenta las búsquedas: lo que llegue de una anterior ya no vale.
    search_turn: u64,
    /// Lo que se ve ya es de la búsqueda en curso.
    search_shown: bool,
    hits: Vec<LyricHit>,
    import: Option<Import>,
    importing: u64,
    import_turn: u64,
    saved: Save,
    month: Option<(i32, u32)>,
    /// Los gustos propios y los nombres de los que salen.
    taste: Option<(friends::Taste, Vec<String>)>,
    devices: Vec<String>,
    /// La carátula grande de lo que suena, y con qué lado se pidió.
    big: Option<(Key, u32)>,
    covers: Covers,
    finder: finder::Finder,
    doubles: Vec<u32>,
    hosts: Vec<String>,
    /// La clave de Jamendo está puesta.
    has_key: bool,
}

impl Library {
    /// La próxima vez se vuelve a pedir la carátula grande.
    pub(super) fn forget_cover(&mut self) {
        self.big = None;
    }
}

/// Lo que se hace en `ui`, donde están el chat y los amigos.
pub(crate) enum Social {
    Act(String, i32),
    /// Preparar la tarjeta de una canción, con el trozo de letra que suena.
    Card(Track, Vec<String>),
    /// Preparar una lista compartida: nombre y canciones.
    List(String, Vec<Track>),
    /// Se abrió la página de amigos, o cambió un ajuste suyo.
    Page,
    /// Suena otra canción.
    Song,
}

thread_local! {
    static SOCIAL: std::cell::Cell<Option<fn(Social)>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn on_social(f: fn(Social)) {
    SOCIAL.set(Some(f));
}

pub(super) fn social(what: Social) {
    if let Some(f) = SOCIAL.get() {
        // Fuera de la música: allí se vuelve a entrar en ella.
        slint::Timer::single_shot(std::time::Duration::ZERO, move || f(what));
    }
}

/// Un color propio de cada canción, para mientras no hay carátula.
pub(crate) fn tint(track: &Track) -> Color {
    hue(&track.artist, &track.title)
}

fn hue(artist: &str, title: &str) -> Color {
    let hash = artist
        .bytes()
        .chain(title.bytes())
        .fold(0x811C_9DC5_u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        });
    Color::from_hsva((hash % 360) as f32, 0.5, 0.72, 1.)
}

fn row(track: &Track) -> LilySong {
    LilySong {
        title: if track.title.is_empty() {
            t!("Canción sin título").into()
        } else {
            track.title.as_str().into()
        },
        artist: track.artist.as_str().into(),
        album: track.album.as_str().into(),
        length: match (track.source, track.dur_ms) {
            // Vacío quiere decir «en directo».
            (Source::Radio, _) => SharedString::new(),
            (_, 0) => "–:––".into(),
            (_, ms) => dl_music::clock(ms).into(),
        },
        source: source_name(track.source).into(),
        mark: SharedString::new(),
        art: Default::default(),
        tint: tint(track),
        liked: false,
        current: false,
        picked: false,
    }
}

/// `2 h 05 min` o `41 min`.
fn long(ms: u64) -> String {
    let minutes = ms / 60_000;
    if minutes >= 60 {
        format!("{} h {:02} min", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

pub(crate) fn songs(n: usize) -> String {
    if n == 1 {
        t!("1 canción").to_owned()
    } else {
        tf!("{} canciones", n)
    }
}

fn strings(list: impl IntoIterator<Item = impl Into<SharedString>>) -> ModelRc<SharedString> {
    let list: Vec<SharedString> = list.into_iter().map(Into::into).collect();
    ModelRc::new(VecModel::from(list))
}

/// Año y mes de ahora, en hora local.
fn this_month() -> (i32, u32) {
    let (year, month, _, _) = super::stage::local_date();
    (year, month)
}

fn before(year: i32, month: u32) -> (i32, u32) {
    if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    }
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => t!("Enero"),
        2 => t!("Febrero"),
        3 => t!("Marzo"),
        4 => t!("Abril"),
        5 => t!("Mayo"),
        6 => t!("Junio"),
        7 => t!("Julio"),
        8 => t!("Agosto"),
        9 => t!("Septiembre"),
        10 => t!("Octubre"),
        11 => t!("Noviembre"),
        _ => t!("Diciembre"),
    }
}

/// El color que más se repite, dentro de un brillo cómodo.
pub(crate) fn dominant(p: &Pixels) -> Color {
    let mut bins = [(0u32, 0u32, 0u32, 0u32); 512];
    let stride = if matches!(p, Pixels::Rgb(_)) { 3 } else { 4 };
    // Con uno de cada tres píxeles sale lo mismo.
    for rgb in p.as_bytes().chunks_exact(stride).step_by(3) {
        let [r, g, b] = [rgb[0], rgb[1], rgb[2]].map(u32::from);
        // Los grises y negros de los bordes no mandan sobre un color vivo.
        let weight = 1 + (r.max(g).max(b) - r.min(g).min(b)) / 24;
        let bin = &mut bins[((r >> 5) * 64 + (g >> 5) * 8 + (b >> 5)) as usize];
        bin.0 += weight;
        bin.1 += r * weight;
        bin.2 += g * weight;
        bin.3 += b * weight;
    }
    let (n, r, g, b) = bins.into_iter().max().unwrap_or_default();
    if n == 0 {
        return Default::default();
    }
    let channel = |v: u32| ((v / n) * 3 / 4 + 60) as u8;
    Color::from_rgb_u8(channel(r), channel(g), channel(b))
}

/// Abre la imagen que dejó el motor. Bloquea.
pub(crate) fn open_cover(path: &str, side: u32) -> Option<Pixels> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    crate::images::decode(&bytes, side, side).ok()
}

/// Un nombre de archivo sin nada raro, para proponerlo al exportar.
fn file_name(name: &str) -> String {
    let clean: String = plain(name, 80)
        .chars()
        .map(|c| if r#"\/:*?"<>|"#.contains(c) { '-' } else { c })
        .collect();
    let clean = clean.trim_matches(['.', ' ']);
    if clean.is_empty() {
        "LilyMusic".into()
    } else {
        clean.into()
    }
}

fn list_note(list: &Playlist) -> String {
    if list.dur_ms == 0 {
        songs(list.count as usize)
    } else {
        format!("{} · {}", songs(list.count as usize), long(list.dur_ms))
    }
}

fn list_tint(list: &Playlist) -> Color {
    // El ángulo áureo separa bien los colores de listas seguidas.
    let hue = (list.id.unsigned_abs() % 3600) as f32 * 137.5 + 250.;
    Color::from_hsva(hue % 360., 0.52, 0.78, 1.)
}

/// La cola que sale de pulsar la fila `i`, y por dónde empieza. Las emisoras
/// que haya entre medias se saltan; una canción repetida empieza en la fila
/// pulsada y no en la primera igual.
fn from_here(tracks: &[Track], i: usize) -> (Vec<Track>, usize) {
    let song = |t: &&Track| t.source != Source::Radio;
    let index = tracks.iter().take(i).filter(song).count();
    (tracks.iter().filter(song).cloned().collect(), index)
}

/// La posición `n` que llega de la interfaz, si cabe.
fn at<T>(list: &[T], n: i32) -> Option<&T> {
    list.get(usize::try_from(n).ok()?)
}

// -------------------------------------------------------------- las filas

impl Music {
    /// Une cada lista con la ventana y copia los ajustes.
    pub(super) fn fill(&mut self) {
        let models: Vec<ModelRc<LilySong>> = self
            .pages
            .rows
            .iter()
            .map(|r| ModelRc::from(r.model.clone()))
            .collect();
        self.pages.has_key = prefs::jamendo().is_some();
        let genres = strings(GENRES.map(|(name, _)| t!(name)));
        self.main(|g| {
            g.set_recent(models[RECENT].clone());
            g.set_stations(models[STATIONS].clone());
            g.set_results(models[RESULTS].clone());
            g.set_shelf_songs(models[SHELF].clone());
            g.set_list_songs(models[LIST].clone());
            g.set_import_found(models[FOUND].clone());
            g.set_queue(models[QUEUE].clone());
            g.set_top_songs(models[TOP].clone());
            g.set_genres(genres);
            g.set_engine(0);
        });
        self.bind_bars();
        self.fill_finder();
        self.fill_prefs();
        self.show();
        self.show_queue();
    }

    fn put(&mut self, which: usize, tracks: Vec<Track>, total: usize) {
        let tracks: Vec<Track> = tracks
            .into_iter()
            .filter_map(Track::clean)
            .take(MAX_ROWS)
            .collect();
        let rows = self.dressed(which, 0, &tracks);
        let r = &mut self.pages.rows[which];
        r.total = total.max(tracks.len());
        r.tracks = tracks;
        r.asked = false;
        r.model.set_vec(rows);
        self.flag_liked(which, 0);
    }

    fn append(&mut self, which: usize, tracks: Vec<Track>) {
        let from = self.pages.rows[which].tracks.len();
        let tracks: Vec<Track> = tracks
            .into_iter()
            .filter_map(Track::clean)
            .take(MAX_ROWS.saturating_sub(from))
            .collect();
        let rows = self.dressed(which, from, &tracks);
        let r = &mut self.pages.rows[which];
        r.asked = false;
        r.model.extend(rows);
        r.tracks.extend(tracks);
        r.total = r.total.max(r.tracks.len());
        self.flag_liked(which, from);
    }

    /// Las filas nuevas de una lista, desde la `from`, con las carátulas que
    /// ya estén.
    fn dressed(&self, which: usize, from: usize, tracks: &[Track]) -> Vec<LilySong> {
        let dress = |(i, track): (usize, &Track)| {
            let mut song = row(track);
            song.current = self.is_current(which, from + i, track);
            if let Some(c) = self.pages.covers.of(track) {
                song.art = c.image.clone();
                song.tint = c.tint;
            }
            song
        };
        tracks.iter().enumerate().map(dress).collect()
    }

    /// ¿Es la que suena? En la cola, una repetida solo lo es en su sitio.
    fn is_current(&self, which: usize, i: usize, track: &Track) -> bool {
        let Some(now) = self.now.as_ref().filter(|_| !self.veiled()) else {
            return false;
        };
        let place = self
            .index
            .filter(|at| self.queue.get(*at).is_some_and(|t| t.same(now)));
        match place {
            Some(at) if which == QUEUE => at == i,
            _ => now.same(track),
        }
    }

    /// Cambia las filas de una canción en todas las listas.
    fn each_row(&self, which: impl Fn(&Track) -> bool, change: impl Fn(&mut LilySong)) {
        for r in &self.pages.rows {
            for (i, track) in r.tracks.iter().enumerate() {
                if which(track)
                    && let Some(old) = r.model.row_data(i)
                {
                    let mut new = old.clone();
                    change(&mut new);
                    if new != old {
                        r.model.set_row_data(i, new);
                    }
                }
            }
        }
    }

    pub(super) fn mark_current(&self) {
        for (which, r) in self.pages.rows.iter().enumerate() {
            for (i, track) in r.tracks.iter().enumerate() {
                let on = self.is_current(which, i, track);
                if let Some(mut song) = r.model.row_data(i)
                    && song.current != on
                {
                    song.current = on;
                    r.model.set_row_data(i, song);
                }
            }
        }
        self.mark_things();
    }

    pub(super) fn mark_liked(&mut self, track: &Track, on: bool) {
        self.each_row(|t| t.same(track), |song| song.liked = on);
        self.like_things(track, on);
        if self.shelf() == 0 && self.page_is(2) {
            self.load_shelf(0);
        }
    }

    /// Pregunta cuáles de las filas desde `from` son favoritas.
    fn flag_liked(&mut self, which: usize, from: usize) {
        let tracks: Vec<Track> = self.pages.rows[which]
            .tracks
            .iter()
            .skip(from)
            .take(MAX_PAGE as usize)
            .cloned()
            .collect();
        if tracks.is_empty() || self.engine.is_none() {
            return;
        }
        let asked = tracks.clone();
        self.ask(Cmd::IsFavorite { tracks }, move |m, answer| {
            let Ok(Answer::Flags { flags }) = answer else {
                return;
            };
            let r = &m.pages.rows[which];
            for (i, (track, liked)) in asked.iter().zip(flags).enumerate() {
                let i = from + i;
                // Mientras tanto la lista pudo cambiar.
                if liked
                    && r.tracks.get(i).is_some_and(|t| t.same(track))
                    && let Some(mut song) = r.model.row_data(i)
                {
                    song.liked = true;
                    r.model.set_row_data(i, song);
                }
            }
        });
    }

    fn page_is(&self, page: i32) -> bool {
        self.in_view() && self.lily(0, |g| g.get_page()) == page
    }

    fn shelf(&self) -> i32 {
        self.lily(0, |g| g.get_shelf())
    }
}

// -------------------------------------------------------------- carátulas

impl Music {
    fn scale(&self) -> f32 {
        self.w.upgrade().map_or(1., |w| w.window().scale_factor())
    }

    /// Una fila sale a la vista.
    pub(super) fn need_art(&mut self, list: &str, i: usize) {
        if self.fake {
            return;
        }
        // Las de votar son las de la cola.
        let list = if list == "vote" { "queue" } else { list };
        let seen = &mut self.pages.covers.seen;
        seen.retain(|(l, n)| (l.as_str(), *n) != (list, i));
        seen.push_back((list.to_owned(), i));
        if seen.len() > 60 {
            seen.pop_front();
        }
        self.more(list, i);
        self.row_cover(list, i);
    }

    fn row_cover(&mut self, list: &str, i: usize) {
        let Some(which) = NAMES.iter().position(|n| *n == list) else {
            return self.thing_cover(list, i);
        };
        let Some(track) = self.pages.rows[which].tracks.get(i).cloned() else {
            return;
        };
        let side = match which {
            STATIONS => 160.,
            RECENT => 56.,
            _ => 48.,
        };
        let side = (side * self.scale()).round().clamp(32., 256.) as u32;
        self.want_cover(track, side);
    }

    /// Pide la carátula de una fila que se ve, con ese lado como poco.
    fn want_cover(&mut self, track: Track, mut side: u32) {
        let (covers, key) = (&mut self.pages.covers, key(&track));
        let going = |(k, s): &(Key, u32)| *k == key && *s >= side;
        if covers.none.contains(&key)
            || covers.of(&track).is_some_and(|c| c.side >= side)
            || covers.flying.iter().any(going)
        {
            return;
        }
        if let Some(i) = covers.wanted.iter().position(|(t, _)| t.same(&track)) {
            side = side.max(covers.wanted.remove(i).1);
        }
        covers.wanted.push((track, side));
        if covers.wanted.len() > 60 {
            covers.wanted.remove(0);
        }
        self.pump();
    }

    fn pump(&mut self) {
        // Con el motor caído esperan; al volver se piden.
        while self.phase != super::Phase::Recovering && self.pages.covers.flying.len() < FLYING {
            let Some((track, side)) = self.pages.covers.wanted.pop() else {
                return;
            };
            self.pages.covers.flying.push((key(&track), side));
            self.fetch_cover(track, side, To::Rows);
        }
    }

    fn fetch_cover(&mut self, track: Track, side: u32, to: To) {
        let key = key(&track);
        let cmd = if track.source == Source::Preview {
            Cmd::CatalogArt {
                art: track.id,
                large: side > 250,
            }
        } else {
            Cmd::Art { track }
        };
        self.ask(cmd, move |m, answer| {
            let path = match answer {
                Ok(Answer::Art { path }) => path,
                Ok(_) => return m.cover_here(key, side, None, to, true),
                Err(fault) => {
                    // Sin conexión, en cambio, se vuelve a intentar.
                    let gone = fault.code == dl_music::proto::Code::NotFound;
                    return m.cover_here(key, side, None, to, gone);
                }
            };
            let lost = key.clone();
            let spawned = std::thread::Builder::new()
                .name("lily-caratula".into())
                .stack_size(512 * 1024)
                .spawn(move || {
                    let pixels = open_cover(&path, side);
                    let _ = slint::invoke_from_event_loop(move || {
                        with(move |m| m.cover_here(key, side, pixels, to, false));
                    });
                });
            if spawned.is_err() {
                m.cover_here(lost, side, None, to, false);
            }
        });
    }

    fn cover_here(&mut self, key: Key, side: u32, pixels: Option<Pixels>, to: To, none: bool) {
        match to {
            To::Now => return self.big_here(&key, pixels),
            To::Head => return self.head_here(&key, pixels),
            To::Rows => {}
        }
        let covers = &mut self.pages.covers;
        let landed = covers.flying.iter().position(|f| f.0 == key && f.1 == side);
        if let Some(i) = landed {
            covers.flying.swap_remove(i);
        }
        if none && covers.none.len() < 2_000 {
            covers.none.insert(key.clone());
        }
        // Con la ventana cerrada ya no hace falta.
        if let Some(pixels) = pixels.filter(|_| self.in_view() || self.finding()) {
            let (image, tint) = (pixels.image(), dominant(&pixels));
            self.each_row(
                |t| t.source == key.0 && t.id == key.1,
                |song| {
                    song.art = image.clone();
                    song.tint = tint;
                },
            );
            self.cover_things(&key, Some((&image, tint)));
            let covers = &mut self.pages.covers;
            // La misma, más pequeña, ya no se ve en ningún sitio.
            covers.have.retain(|c| c.key != key);
            covers.have.push_back(Cover {
                key,
                image,
                tint,
                side,
                bytes: pixels.as_bytes().len(),
            });
            self.trim_covers();
        }
        self.pump();
    }

    /// Suelta las más antiguas; sus filas la volverán a pedir al salir.
    fn trim_covers(&mut self) {
        let mut bytes: usize = self.pages.covers.have.iter().map(|c| c.bytes).sum();
        while bytes > COVERS {
            let Some(old) = self.pages.covers.have.pop_front() else {
                return;
            };
            bytes -= old.bytes;
            self.each_row(
                |t| t.source == old.key.0 && t.id == old.key.1,
                |song| song.art = Default::default(),
            );
            self.cover_things(&old.key, None);
        }
    }

    /// La ventana se escondió: fuera todas, y la de lo que suena, pequeña.
    pub(super) fn drop_covers(&mut self) {
        let covers = &mut self.pages.covers;
        covers.wanted.clear();
        covers.none.clear();
        covers.lost = true;
        if !covers.have.is_empty() {
            covers.have.clear();
            self.each_row(|_| true, |song| song.art = Default::default());
        }
        self.uncover_things();
        self.cover();
    }

    /// La carátula de lo que suena, del tamaño que haga falta ahora, y lo
    /// demás que se soltó al esconder la ventana.
    pub(super) fn cover(&mut self) {
        if self.fake {
            return;
        }
        self.about_now();
        self.big_cover();
        if self.in_view() && std::mem::take(&mut self.pages.covers.lost) {
            for (list, i) in self.pages.covers.seen.clone() {
                self.row_cover(&list, i);
            }
            self.recover_head();
        }
    }

    fn big_cover(&mut self) {
        let Some(track) = self.now.clone().filter(|_| !self.veiled()) else {
            self.pages.big = None;
            self.both(|g| {
                g.set_art(Default::default());
                g.set_tint(Default::default());
            });
            return;
        };
        let side = if self.in_view() { 480. } else { 96. };
        let side = (side * self.scale()).round().clamp(64., 720.) as u32;
        let key = key(&track);
        match &self.pages.big {
            Some((k, s)) if *k == key && *s == side => return,
            Some((k, _)) if *k == key => {}
            _ => {
                let tint = tint(&track);
                self.both(|g| {
                    g.set_art(Default::default());
                    g.set_tint(tint);
                });
            }
        }
        // El motor no se abre solo para esto.
        if self.engine.is_some() {
            self.pages.big = Some((key, side));
            self.fetch_cover(track, side, To::Now);
        }
    }

    fn big_here(&mut self, key: &Key, pixels: Option<Pixels>) {
        let mine = !self.veiled() && self.pages.big.as_ref().is_some_and(|(k, _)| k == key);
        if let Some(pixels) = pixels.filter(|_| mine) {
            let (image, tint) = (pixels.image(), dominant(&pixels));
            self.both(|g| {
                g.set_art(image.clone());
                g.set_tint(tint);
            });
        }
    }
}

// ---------------------------------------------------------------- páginas

impl Music {
    /// El motor acaba de contestar: ahora se puede pedir lo que faltaba.
    pub(super) fn awake(&mut self) {
        if let Some(track) = self.now.clone() {
            self.ask(
                Cmd::IsFavorite {
                    tracks: vec![track],
                },
                |m, answer| {
                    if let Ok(Answer::Flags { flags }) = answer {
                        m.liked = flags.first() == Some(&true);
                        m.show();
                    }
                },
            );
            self.cover();
        }
        self.pump();
        // La lista abierta se quedó a medias con el motor anterior.
        if !self.pages.steady && self.page_is(3) {
            self.reload_list();
        }
    }

    /// Se abrió la ventana del reproductor.
    pub(super) fn opened(&mut self) {
        let (_, _, _, hour) = super::stage::local_date();
        let hello = match hour {
            5..=11 => t!("Buenos días"),
            12..=19 => t!("Buenas tardes"),
            _ => t!("Buenas noches"),
        };
        self.main(|g| {
            g.set_opened(true);
            g.set_hello(hello.into());
            g.set_visiting(false);
            g.set_peeking(false);
        });
        if !self.ensure() {
            return self.wake_lily();
        }
        self.load_lists();
        self.page(self.lily(0, |g| g.get_page()));
    }

    pub(super) fn closed(&mut self) {
        // Al abrir otra vez, cada fila vuelve a pedir la suya.
        self.pages.covers.seen.clear();
        self.drop_covers();
        self.listen();
        self.verse(true);
        self.wake_lily();
    }

    fn page(&mut self, page: i32) {
        self.pages.covers.seen.clear();
        self.cover();
        self.listen();
        self.verse(true);
        self.wake_lily();
        match page {
            0 => self.home(),
            2 => self.load_shelf(self.shelf()),
            7 => self.fetch_words(),
            8 => self.load_devices(),
            9 => {
                let (year, month) = self.pages.month.unwrap_or_else(this_month);
                self.load_month(year, month);
            }
            10 => {
                self.load_taste();
                social(Social::Page);
            }
            _ => {}
        }
    }

    fn home(&mut self) {
        self.recent_soon();
        self.propose();
        if self.pages.rows[STATIONS].tracks.is_empty() && self.prefs.has(Source::Radio) {
            // Cada día, emisoras de otro estilo.
            let (_, month, day, _) = super::stage::local_date();
            let pick = (month * 31 + day) as usize % GENRES.len();
            let cmd = Cmd::Search {
                query: GENRES[pick].1.into(),
                sources: vec![Source::Radio],
                limit: 12,
                page: 0,
            };
            self.busy(true);
            self.ask(cmd, |m, answer| {
                m.busy(false);
                if let Ok(Answer::Tracks { tracks, .. }) = answer {
                    let total = tracks.len();
                    m.put(STATIONS, tracks, total);
                }
            });
        }
    }

    pub(super) fn recent_soon(&mut self) {
        // Adivinando, la última oída sería la respuesta.
        if !self.page_is(0) || self.veiled() {
            return;
        }
        let cmd = Cmd::History {
            offset: 0,
            limit: 12,
        };
        self.ask(cmd, |m, answer| {
            if let Ok(Answer::Tracks { tracks, .. }) = answer {
                let old = &m.pages.rows[RECENT].tracks;
                let same =
                    old.len() == tracks.len() && old.iter().zip(&tracks).all(|(a, b)| a.same(b));
                if !same {
                    let total = tracks.len();
                    m.put(RECENT, tracks, total);
                    // Los accesos de Inicio cambian sin volver a nacer.
                    for i in (0..QUICK).rev() {
                        m.need_art("recent", i);
                    }
                }
            }
        });
    }

    fn busy(&self, on: bool) {
        self.main(|g| g.set_busy(on));
    }

    /// Pide la página siguiente de una lista larga al acercarse al final.
    fn more(&mut self, list: &str, i: usize) {
        let Some(which) = NAMES.iter().position(|n| *n == list) else {
            return self.more_things(list, i);
        };
        let r = &self.pages.rows[which];
        let have = r.tracks.len();
        if r.asked || i + AHEAD < have || have >= r.total.min(MAX_ROWS) || have == 0 {
            return;
        }
        let (shelf, open) = (self.shelf(), self.pages.open);
        let turn = self.pages.list_turn;
        let (offset, limit) = (have as u32, PAGE);
        let cmd = match (which, shelf, open) {
            (SHELF, 0, _) => Cmd::Favorites { offset, limit },
            (SHELF, 1, _) => Cmd::History { offset, limit },
            (SHELF, ..) => Cmd::Local { offset, limit },
            (LIST, _, Some(playlist)) => Cmd::PlaylistGet {
                playlist,
                offset,
                limit,
            },
            _ => return,
        };
        self.pages.rows[which].asked = true;
        self.ask(cmd, move |m, answer| {
            let still = m.pages.rows[which].tracks.len() == have
                && (which != SHELF || m.shelf() == shelf)
                && (which != LIST || (m.pages.open, m.pages.list_turn) == (open, turn));
            match answer {
                Ok(Answer::Tracks { tracks, .. }) if still => {
                    let empty = tracks.is_empty();
                    m.append(which, tracks);
                    // Nada nuevo: no se pregunta otra vez.
                    m.pages.rows[which].asked = empty;
                }
                _ => m.pages.rows[which].asked = false,
            }
        });
    }

    fn load_shelf(&mut self, shelf: i32) {
        let (offset, limit) = (0, PAGE);
        let cmd = match shelf {
            0 => Cmd::Favorites { offset, limit },
            1 => Cmd::History { offset, limit },
            _ => Cmd::Local { offset, limit },
        };
        self.ask(cmd, move |m, answer| match answer {
            Ok(Answer::Tracks { tracks, total, .. }) if m.shelf() == shelf => {
                m.put(SHELF, tracks, total as usize);
                m.main(|g| g.set_shelf_total(total as i32));
            }
            Ok(_) => {}
            Err(fault) => m.complain(&fault),
        });
        if shelf == 2 {
            self.load_folders();
        }
    }

    pub(super) fn load_folders(&mut self) {
        self.ask(Cmd::Folders, |m, answer| {
            if let Ok(Answer::Folders { folders }) = answer {
                m.main(|g| g.set_folders(strings(folders)));
            }
        });
    }

    fn load_devices(&mut self) {
        self.ask(Cmd::Devices, |m, answer| {
            let Ok(Answer::Devices { devices, current }) = answer else {
                return;
            };
            let at = current
                .and_then(|name| devices.iter().position(|d| *d == name))
                .map_or(0, |i| i as i32 + 1);
            let mut names = vec![t!("La que use Windows").to_owned()];
            names.extend(devices.iter().map(|d| plain(d, 100)));
            m.main(|g| {
                g.set_devices(strings(names));
                g.set_device(at);
            });
            m.pages.devices = devices;
        });
    }

    // ---- Listas

    fn load_lists(&mut self) {
        self.ask(Cmd::PlaylistList, |m, answer| {
            if let Ok(Answer::Playlists { playlists }) = answer {
                m.pages.lists = playlists;
                m.show_lists();
            }
        });
    }

    fn show_lists(&self) {
        let rows: Vec<LilyList> = self
            .pages
            .lists
            .iter()
            .map(|l| LilyList {
                name: plain(&l.name, 80).into(),
                note: list_note(l).into(),
                tint: list_tint(l),
            })
            .collect();
        let at = self.open_list();
        self.main(|g| {
            g.set_lists(ModelRc::new(VecModel::from(rows)));
            g.set_list_index(at.map_or(-1, |i| i as i32));
            if let Some(list) = at.and_then(|i| self.pages.lists.get(i)) {
                g.set_list_name(plain(&list.name, 80).into());
                g.set_list_note(list_note(list).into());
                g.set_list_total(list.count as i32);
            }
        });
    }

    fn open_list(&self) -> Option<usize> {
        let id = self.pages.open?;
        self.pages.lists.iter().position(|l| l.id == id)
    }

    fn list_id(&self, n: i32) -> Option<i64> {
        at(&self.pages.lists, n).map(|l| l.id)
    }

    fn show_list(&mut self, id: i64) {
        self.pages.open = Some(id);
        self.put(LIST, Vec::new(), 0);
        self.unsettle();
        self.main(|g| g.set_page(3));
        self.show_lists();
        self.reload_list();
    }

    /// La lista abierta es otra o va a cambiar: las posiciones que se sabían
    /// dejan de valer hasta volver a leerla.
    fn unsettle(&mut self) {
        self.pages.list_turn += 1;
        self.pages.steady = false;
        self.pages.doubles.clear();
        self.main(|g| g.set_repeated(-1));
    }

    fn reload_list(&mut self) {
        let Some(playlist) = self.pages.open else {
            return;
        };
        let turn = self.pages.list_turn;
        let have = self.pages.rows[LIST].tracks.len() as u32;
        let cmd = Cmd::PlaylistGet {
            playlist,
            offset: 0,
            limit: have.clamp(PAGE, MAX_PAGE),
        };
        self.ask(cmd, move |m, answer| match answer {
            Ok(Answer::Tracks { tracks, total, .. })
                if m.pages.open == Some(playlist) && m.pages.list_turn == turn =>
            {
                m.put(LIST, tracks, total as usize);
                m.pages.steady = true;
            }
            Ok(_) => {}
            Err(fault) => m.complain(&fault),
        });
    }

    /// El motor devolvió una lista cambiada.
    fn list_changed(&mut self, list: Playlist) {
        match self.pages.lists.iter_mut().find(|l| l.id == list.id) {
            Some(old) => *old = list,
            None => self.pages.lists.insert(0, list),
        }
        self.show_lists();
    }

    pub(crate) fn new_list(&mut self, name: String, tracks: Vec<Track>, open: bool) {
        self.make_list(name, tracks, move |m, id| {
            if let Some(id) = id.filter(|_| open) {
                m.show_list(id);
            }
        });
    }

    /// Crea una lista. `then` recibe su identificador, o nada si no se pudo.
    fn make_list(
        &mut self,
        name: String,
        tracks: Vec<Track>,
        then: impl FnOnce(&mut Self, Option<i64>) + 'static,
    ) {
        let count = tracks.len();
        let cmd = Cmd::PlaylistCreate { name, tracks };
        self.ask(cmd, move |m, answer| match answer {
            Ok(Answer::Playlist(list)) => {
                let id = list.id;
                if count > 0 {
                    m.say(&tf!("Guardada en «{}».", plain(&list.name, 60)));
                }
                m.list_changed(list);
                then(m, Some(id));
            }
            Ok(_) => then(m, None),
            Err(fault) => {
                m.complain(&fault);
                then(m, None);
            }
        });
    }

    fn add_to(&mut self, playlist: i64, tracks: Vec<Track>) {
        self.edit_list(playlist, Cmd::PlaylistAdd { playlist, tracks }, |list| {
            tf!("Añadida a «{}».", plain(&list.name, 60))
        });
    }

    /// Una orden que cambia lo que hay en una lista. Si es la abierta, no se
    /// vuelve a tocar nada por su posición hasta leerla otra vez.
    fn edit_list(
        &mut self,
        playlist: i64,
        cmd: Cmd,
        done: impl FnOnce(&Playlist) -> String + 'static,
    ) {
        if self.pages.open == Some(playlist) {
            self.unsettle();
        }
        self.ask(cmd, move |m, answer| {
            match answer {
                Ok(Answer::Playlist(list)) => {
                    m.say(&done(&list));
                    m.list_changed(list);
                }
                Ok(_) => {}
                Err(fault) => m.complain(&fault),
            }
            if m.pages.open == Some(playlist) {
                m.reload_list();
            }
        });
    }

    fn cut_from(&mut self, playlist: i64, positions: Vec<u32>) {
        let count = positions.len();
        let cmd = Cmd::PlaylistRemove {
            playlist,
            positions,
        };
        self.edit_list(playlist, cmd, move |_| {
            tf!("Quitadas de la lista: {}.", count)
        });
    }

    fn find_doubles(&mut self) {
        let Some(playlist) = self.pages.open else {
            return;
        };
        let turn = self.pages.list_turn;
        self.ask(
            Cmd::Duplicates { playlist },
            move |m, answer| match answer {
                // Si la lista cambió mientras tanto, esas posiciones son de otra.
                Ok(Answer::Duplicates { groups }) if m.pages.list_turn == turn => {
                    // La primera de cada grupo se queda.
                    let extra: Vec<u32> = groups
                        .iter()
                        .flat_map(|g| g.iter().skip(1).copied())
                        .collect();
                    let r = &m.pages.rows[LIST];
                    for i in 0..r.tracks.len() {
                        if let Some(mut song) = r.model.row_data(i) {
                            let mark = if extra.contains(&(i as u32)) {
                                t!("Repetida")
                            } else {
                                ""
                            };
                            if song.mark != mark {
                                song.mark = mark.into();
                                r.model.set_row_data(i, song);
                            }
                        }
                    }
                    m.main(|g| g.set_repeated(extra.len() as i32));
                    m.pages.doubles = extra;
                }
                Ok(_) => {}
                Err(fault) => m.complain(&fault),
            },
        );
    }

    fn export(&mut self, kind: i32) {
        let (Some(playlist), Some(w)) = (self.pages.open, self.w.upgrade()) else {
            return;
        };
        let (format, ext) = match kind {
            0 => (Format::Json, "json"),
            1 => (Format::M3u8, "m3u8"),
            _ => (Format::Csv, "csv"),
        };
        let name = self
            .open_list()
            .and_then(|i| self.pages.lists.get(i))
            .map_or_else(|| file_name(""), |l| file_name(&l.name));
        crate::files::ask(
            &w,
            move |d| {
                d.set_file_name(format!("{name}.{ext}"))
                    .add_filter(ext, &[ext])
                    .save_file()
            },
            move |_, path: PathBuf| {
                with(move |m| {
                    let cmd = Cmd::Export {
                        playlist,
                        format,
                        path: path.to_string_lossy().into_owned(),
                    };
                    m.ask(cmd, |m, answer| match answer {
                        Ok(Answer::Exported { count, .. }) => {
                            m.say(&tf!("Lista guardada: {}.", songs(count as usize)));
                        }
                        Ok(_) => {}
                        Err(fault) => m.complain(&fault),
                    });
                });
            },
        );
    }

    // ---- Buscar

    /// Busca en las letras (1) o en las emisoras (0). Lo demás es cosa del
    /// buscador.
    fn search(&mut self, by: i32, query: &str) {
        let query = plain(query, 200);
        self.main(|g| g.set_search_note(SharedString::new()));
        self.pages.search = 0;
        self.pages.search_turn += 1;
        self.pages.search_shown = false;
        let turn = self.pages.search_turn;
        self.busy(!query.is_empty());
        // Lo de antes se queda hasta que llegue lo nuevo.
        if query.is_empty() {
            return self.nothing(by);
        }
        let cmd = if by == 1 {
            Cmd::SearchLyric { text: query }
        } else {
            Cmd::Search {
                query,
                sources: vec![Source::Radio],
                limit: 25,
                page: 0,
            }
        };
        let asked = self.ask(cmd, move |m, answer| {
            // Ya se está buscando otra cosa.
            if m.pages.search_turn != turn {
                return;
            }
            m.busy(false);
            let note = match answer {
                Ok(Answer::Tracks { tracks, errors, .. }) => {
                    let count = tracks.len();
                    m.put(RESULTS, tracks, count);
                    errors.iter().map(explain).collect::<Vec<_>>().join("  ")
                }
                Ok(Answer::LyricHits { hits }) => {
                    let none = hits.is_empty();
                    m.show_hits(hits);
                    if none {
                        t!("Nada con esas palabras. Prueba con las del estribillo o las del título.").into()
                    } else {
                        String::new()
                    }
                }
                Ok(_) => String::new(),
                Err(fault) => {
                    if !m.pages.search_shown {
                        m.nothing(by);
                    }
                    explain(&fault)
                }
            };
            m.main(|g| g.set_search_note(note.into()));
        });
        if self.pages.search_turn == turn {
            self.pages.search = asked;
        }
    }

    fn nothing(&mut self, by: i32) {
        if by == 1 {
            self.show_hits(Vec::new());
        } else {
            self.put(RESULTS, Vec::new(), 0);
        }
    }

    /// Lo de una fuente que ya contestó, mientras llegan las demás.
    pub(super) fn some_results(&mut self, search: u64, tracks: Vec<Track>) {
        if search != self.pages.search || search == 0 {
            return;
        }
        if std::mem::replace(&mut self.pages.search_shown, true) {
            self.append(RESULTS, tracks);
        } else {
            let count = tracks.len();
            self.put(RESULTS, tracks, count);
        }
    }

    fn show_hits(&mut self, mut hits: Vec<LyricHit>) {
        hits.truncate(50);
        let rows: Vec<LilyHit> = hits
            .iter()
            .map(|h| LilyHit {
                title: plain(&h.title, 200).into(),
                artist: plain(&h.artist, 200).into(),
                line: plain(&h.line, 200).into(),
                mine: h.track.is_some(),
            })
            .collect();
        self.main(|g| g.set_hits(ModelRc::new(VecModel::from(rows))));
        self.pages.hits = hits;
    }

    /// Una búsqueda en las fuentes de música libre que estén encendidas.
    fn free_search(&self, query: String, page: u32) -> Option<Cmd> {
        let mut sources = self.prefs.sources();
        // Ni las emisoras, que no se acaban, ni lo que ya se tiene.
        sources.retain(|s| !matches!(s, Source::Radio | Source::Local));
        if sources.is_empty() {
            self.say(t!("Enciende alguna fuente en Ajustes › LilyMusic."));
            return None;
        }
        Some(Cmd::Search {
            query,
            sources,
            limit: 25,
            page,
        })
    }

    fn surprise(&mut self) {
        use rand::{Rng, seq::SliceRandom};
        let mut rng = rand::thread_rng();
        let (name, query) = GENRES[rng.gen_range(0..GENRES.len())];
        let Some(cmd) = self.free_search(query.into(), rng.gen_range(0..3)) else {
            return;
        };
        self.say(&tf!("Hoy toca: {}", t!(name)));
        self.ask(cmd, |m, answer| match answer {
            Ok(Answer::Tracks { mut tracks, .. }) if !tracks.is_empty() => {
                tracks.shuffle(&mut rand::thread_rng());
                m.play_queue(tracks, 0);
            }
            Ok(_) => m.say(t!("Nada por aquí")),
            Err(fault) => m.complain(&fault),
        });
    }

    // ---- Importar

    fn import(&mut self, cmd: Cmd) {
        if self.pages.importing != 0 {
            return;
        }
        self.pages.import = None;
        self.put(FOUND, Vec::new(), 0);
        self.main(|g| {
            g.set_import_progress(0.);
            g.set_import_note(SharedString::new());
            g.set_import_name(SharedString::new());
            g.set_import_missing(Default::default());
        });
        self.pages.import_turn += 1;
        self.set_saved(Save::No);
        let asked = self.ask(cmd, |m, answer| {
            m.pages.importing = 0;
            m.main(|g| g.set_import_progress(-1.));
            match answer {
                Ok(Answer::Import(import)) => m.imported(import),
                Ok(_) => {}
                Err(fault) => m.complain(&fault),
            }
        });
        self.pages.importing = asked;
    }

    pub(super) fn progress(&mut self, order: u64, done: u32, total: u32) {
        if order == self.pages.importing && order != 0 {
            let part = done as f32 / total.max(1) as f32;
            self.main(|g| g.set_import_progress(part));
        }
    }

    pub(super) fn imported(&mut self, import: Import) {
        let (found, lost) = (import.found.len(), import.missing.len());
        let all = (found + lost).max(1);
        let mut note = tf!("Encontradas: {} de {}.", found, found + lost);
        if import.read < import.total {
            note.push(' ');
            note.push_str(&tf!(
                "Esa página solo enseña en público {} de sus {} canciones.",
                import.read,
                import.total
            ));
        }
        let missing: Vec<LilyHit> = import
            .missing
            .iter()
            .take(500)
            .map(|x| LilyHit {
                title: plain(&x.title, 200).into(),
                artist: plain(&x.artist, 200).into(),
                ..Default::default()
            })
            .collect();
        let name = match plain(&import.name, 80) {
            name if name.is_empty() => t!("Lista importada").to_owned(),
            name => name,
        };
        self.put(FOUND, import.found.clone(), found);
        self.main(|g| {
            g.set_import_name(name.into());
            g.set_import_note(note.into());
            g.set_import_part(found as f32 / all as f32);
            g.set_import_missing(ModelRc::new(VecModel::from(missing)));
        });
        self.pages.import = Some(import);
        self.pages.import_turn += 1;
        self.set_saved(Save::No);
    }

    fn set_saved(&mut self, saved: Save) {
        self.pages.saved = saved;
        self.main(|g| g.set_import_saved(saved == Save::Done));
    }

    fn save_import(&mut self) {
        let Some(import) = &self.pages.import else {
            return;
        };
        if self.pages.saved != Save::No {
            return;
        }
        let tracks = import.found.clone();
        let turn = self.pages.import_turn;
        let name = self.lily(SharedString::new(), |g| g.get_import_name());
        self.set_saved(Save::Going);
        self.make_list(name.into(), tracks, move |m, id| {
            // Mientras tanto se pudo importar otra.
            if m.pages.import_turn == turn {
                m.set_saved(if id.is_some() { Save::Done } else { Save::No });
            }
        });
    }

    // ---- Resumen

    fn load_month(&mut self, year: i32, month: u32) {
        if self.pages.month.replace((year, month)) != Some((year, month)) {
            // Lo que se ve es de otro mes: fuera, hasta que llegue el suyo.
            self.put(TOP, Vec::new(), 0);
            self.main(|g| {
                g.set_month_time(SharedString::new());
                g.set_month_note(SharedString::new());
            });
        }
        let last = (year, month) >= this_month();
        self.main(|g| {
            g.set_month(format!("{} {year}", month_name(month)).into());
            g.set_month_last(last);
        });
        self.ask(Cmd::Stats { year, month }, move |m, answer| match answer {
            Ok(Answer::Stats(stats)) if m.pages.month == Some((year, month)) => {
                m.show_month(&stats);
            }
            Ok(_) => {}
            Err(fault) => m.complain(&fault),
        });
    }

    fn show_month(&mut self, stats: &Stats) {
        let bars = |list: &[Top]| {
            let top = list.first().map_or(1, |t| t.listened_ms.max(1));
            let rows: Vec<LilyBar> = list
                .iter()
                .take(5)
                .map(|t| LilyBar {
                    name: plain(&t.name, 100).into(),
                    note: long(t.listened_ms).into(),
                    part: (t.listened_ms as f64 / top as f64).min(1.) as f32,
                })
                .collect();
            ModelRc::new(VecModel::from(rows))
        };
        let peak = stats.hours.iter().copied().max().unwrap_or(0);
        let hours: Vec<f32> = (0..24)
            .map(|h| {
                let ms = stats.hours.get(h).copied().unwrap_or(0);
                (ms as f64 / peak.max(1) as f64) as f32
            })
            .collect();
        let when = stats.hours.iter().position(|h| peak > 0 && *h == peak);
        let note = tf!(
            "{} de {} artistas, en {} días.",
            songs(stats.tracks as usize),
            stats.artists,
            stats.days
        );
        let top: Vec<_> = stats.top_tracks.iter().take(20).collect();
        let tracks: Vec<Track> = top.iter().map(|t| t.track.clone()).collect();
        self.put(TOP, tracks, top.len());
        let r = &self.pages.rows[TOP];
        for (i, top) in top.iter().enumerate() {
            // Una canción con datos imposibles no entra en la lista.
            if r.tracks.get(i).is_some_and(|t| t.same(&top.track))
                && let Some(mut song) = r.model.row_data(i)
            {
                song.mark = if top.plays == 1 {
                    t!("1 vez").into()
                } else {
                    tf!("{} veces", top.plays).into()
                };
                r.model.set_row_data(i, song);
            }
        }
        let peak = when.map_or_else(String::new, |h| tf!("Sobre todo, a las {} h", h));
        self.main(|g| {
            g.set_month_time(long(stats.listened_ms).into());
            g.set_month_note(note.into());
            g.set_top_artists(bars(&stats.top_artists));
            g.set_top_genres(bars(&stats.top_genres));
            g.set_hours(ModelRc::new(VecModel::from(hours)));
            g.set_peak(peak.into());
        });
    }

    /// El código de gustos sale de este mes y del anterior.
    fn load_taste(&mut self) {
        let (year, month) = this_month();
        self.ask(Cmd::Stats { year, month }, move |m, answer| {
            let Ok(Answer::Stats(now)) = answer else {
                return;
            };
            let (year, month) = before(year, month);
            m.ask(Cmd::Stats { year, month }, move |m, answer| {
                let old = match answer {
                    Ok(Answer::Stats(old)) => old,
                    _ => Stats::default(),
                };
                m.know_taste(&now, &old);
            });
        });
    }

    fn know_taste(&mut self, now: &Stats, old: &Stats) {
        fn both(a: &[Top], b: &[Top]) -> Vec<(String, u64)> {
            let mut out: Vec<(String, u64)> = Vec::new();
            for t in a.iter().chain(b) {
                match out.iter_mut().find(|(name, _)| *name == t.name) {
                    Some((_, ms)) => *ms += t.listened_ms,
                    None => out.push((t.name.clone(), t.listened_ms)),
                }
            }
            out
        }
        let artists = both(&now.top_artists, &old.top_artists);
        let genres = both(&now.top_genres, &old.top_genres);
        let taste = friends::Taste::new(
            artists.iter().map(|(name, ms)| (name.as_str(), *ms)),
            genres.iter().map(|(name, ms)| (name.as_str(), *ms)),
        );
        let code = if taste.is_empty() {
            String::new()
        } else {
            taste.code()
        };
        self.main(|g| g.set_my_code(code.into()));
        let names = artists.into_iter().chain(genres).map(|(name, _)| name);
        self.pages.taste = Some((taste, names.collect()));
    }

    fn compare(&mut self, code: &str) {
        let code = code.trim();
        let mut percent = -1;
        let mine = self.pages.taste.as_ref().filter(|(t, _)| !t.is_empty());
        let note = match (friends::Taste::from_code(code), mine) {
            _ if code.is_empty() => String::new(),
            (None, _) => t!("Ese código no está completo. Pídeselo otra vez.").into(),
            (Some(_), None) => t!("Aún no hay bastante historial tuyo para comparar.").into(),
            (Some(theirs), Some((mine, names))) => {
                percent = i32::from(mine.compare(&theirs));
                let shared = theirs.shares(names.iter().map(String::as_str));
                if shared.is_empty() {
                    t!("Ningún artista ni género en común: hay mucho por descubrir.").into()
                } else {
                    let first: Vec<String> =
                        shared.into_iter().take(5).map(|n| plain(n, 60)).collect();
                    tf!("En común: {}.", first.join(", "))
                }
            }
        };
        self.main(|g| {
            g.set_match(percent);
            g.set_match_note(note.into());
        });
    }

    // ---- Cola

    pub(super) fn queue_changed(&mut self, queue: Queue) {
        // La del motor recién abierto, antes de recibir la suya.
        if self.settling && queue.tracks.is_empty() {
            return;
        }
        let moved = self.index != queue.index.map(|i| i as usize);
        self.index = queue.index.map(|i| i as usize);
        let same = self.queue.len() == queue.tracks.len()
            && self.queue.iter().zip(&queue.tracks).all(|(a, b)| a.same(b));
        self.queue = queue.tracks;
        self.prefs.shuffle = queue.shuffle;
        self.prefs.repeat = match queue.repeat {
            Repeat::Off => 0,
            Repeat::All => 1,
            Repeat::One => 2,
        };
        if same {
            self.show_index();
            if moved {
                self.mark_current();
            }
        } else {
            self.show_queue();
            self.show_mixes();
        }
        self.show();
        self.save_soon();
    }

    /// Por dónde va la cola. Jugando a adivinar, eso sería la respuesta.
    fn show_index(&self) {
        let at = self.index.filter(|_| !self.veiled());
        let at = at.map_or(-1, |i| i as i32);
        self.main(|g| g.set_queue_index(at));
    }

    pub(super) fn show_queue(&mut self) {
        // Siguiendo a alguien que juega a adivinar, la cola es la respuesta:
        // una sola fila sin nombre, ni carátula, ni nada que pulsar.
        if self.veiled() && self.stash.is_some() {
            self.put(QUEUE, Vec::new(), 0);
            if !self.queue.is_empty() {
                self.pages.rows[QUEUE].model.push(LilySong {
                    title: t!("Adivina la canción").into(),
                    length: "–:––".into(),
                    ..Default::default()
                });
            }
            self.show_index();
            return self.count_picks();
        }
        let tracks = self.queue.clone();
        let count = tracks.len();
        let picked = self.picks();
        self.put(QUEUE, tracks, count);
        // Lo elegido para votar sigue elegido aunque cambie el orden.
        if !picked.is_empty() {
            let r = &self.pages.rows[QUEUE];
            for (i, track) in r.tracks.iter().enumerate() {
                if picked.iter().any(|p| p.same(track))
                    && let Some(mut song) = r.model.row_data(i)
                {
                    song.picked = true;
                    r.model.set_row_data(i, song);
                }
            }
        }
        self.show_index();
        self.count_picks();
    }

    /// Las canciones de la cola elegidas para votar.
    pub(crate) fn picks(&self) -> Vec<Track> {
        let r = &self.pages.rows[QUEUE];
        r.tracks
            .iter()
            .enumerate()
            .filter(|(i, _)| r.model.row_data(*i).is_some_and(|song| song.picked))
            .map(|(_, track)| track.clone())
            .collect()
    }

    pub(crate) fn clear_picks(&self) {
        self.each_row(|_| true, |song| song.picked = false);
        self.count_picks();
    }

    pub(crate) fn count_picks(&self) {
        let count = self.picks().len();
        self.main(|g| {
            g.set_picked(count as i32);
            g.set_vote_ready((2..=4).contains(&count) && !g.get_chat_name().is_empty());
        });
    }

    fn pick(&self, i: usize) {
        let r = &self.pages.rows[QUEUE];
        let Some(mut song) = r.model.row_data(i) else {
            return;
        };
        if !song.picked && self.picks().len() >= 4 {
            return self.say(t!("Cuatro como mucho."));
        }
        song.picked = !song.picked;
        r.model.set_row_data(i, song);
        self.count_picks();
    }
}

// ---------------------------------------------------------------- órdenes

impl Music {
    pub(super) fn act(&mut self, name: &str, n: i32, text: &str) {
        match name {
            "page" => {
                self.forget_trail();
                self.page(n);
            }
            "search" => self.find_all(text),
            "genre" => self.find_genre(n, text),
            "surprise" => self.surprise(),
            "hit" => match at(&self.pages.hits, n).cloned() {
                Some(LyricHit {
                    track: Some(track), ..
                }) => self.play_track(track, 0),
                Some(hit) => self.find_song(&format!("{} {}", hit.title, hit.artist)),
                None => {}
            },
            "new-list" | "open-list" | "play-list" | "mix-list" | "share-list" | "rename-list"
            | "delete-list" | "find-repeated" | "drop-repeated" | "export" => {
                self.act_list(name, n, text);
            }
            "shelf" | "play-shelf" | "add-folder" | "forget-folder" => self.act_shelf(name, n),
            "import" | "import-file" | "save-import" | "missing" => {
                self.act_import(name, n, text);
            }
            "eq" | "preset" | "speed" | "bass" | "reverb" | "crossfade" | "normalize"
            | "device" | "volume" => self.act_sound(name, n, text),
            "clear-queue" => {
                self.order(Cmd::QueueClear);
                Saved::forget();
            }
            "card" => {
                if let Some(track) = self.now.clone().filter(|_| !self.veiled()) {
                    let lines = if n == 1 {
                        self.current_lines()
                    } else {
                        Vec::new()
                    };
                    social(Social::Card(track, lines));
                }
            }
            "month" => {
                let (year, month) = self.pages.month.unwrap_or_else(this_month);
                let to = match n {
                    1 if month == 12 => (year + 1, 1),
                    1 => (year, month + 1),
                    _ => before(year, month),
                };
                if to <= this_month() && to.0 >= 2020 {
                    self.load_month(to.0, to.1);
                }
            }
            "month-list" => {
                let tracks = self.pages.rows[TOP].tracks.clone();
                if let Some((year, month)) = self.pages.month.filter(|_| !tracks.is_empty()) {
                    let name = tf!("Lo mejor de {}", format!("{} {year}", month_name(month)));
                    self.new_list(name, tracks, false);
                }
            }
            "dock" => {
                self.prefs.docked = n == 1;
                self.keep();
                self.main(|g| g.set_docked(n == 1));
            }
            "cinema" => self.show_cinema(n > 0),
            "copy-code" => {
                let code = self.lily(SharedString::new(), |g| g.get_my_code());
                self.copy(&code, t!("Código copiado."));
            }
            "compare" => self.compare(text),
            // Lo que necesita el chat o la lista de amigos.
            "share" | "dj" | "follow" | "unfollow" | "vote" | "vote-winner" | "game" => {
                social(Social::Act(name.into(), n));
            }
            _ => self.act_find(name, n, text),
        }
    }

    fn act_list(&mut self, name: &str, n: i32, text: &str) {
        match name {
            "new-list" => self.new_list(t!("Lista nueva").into(), Vec::new(), true),
            "open-list" => {
                if let Some(id) = self.list_id(n) {
                    self.show_list(id);
                }
            }
            "play-list" | "mix-list" => {
                use rand::Rng;
                let Some(playlist) = self.pages.open else {
                    return;
                };
                let mix = name == "mix-list";
                if mix != self.prefs.shuffle {
                    self.command("shuffle", false);
                }
                let count = self.pages.rows[LIST].total.clamp(1, MAX_ROWS);
                let index = if mix {
                    rand::thread_rng().gen_range(0..count) as u32
                } else {
                    0
                };
                self.begin(Cmd::PlaylistPlay { playlist, index }, None);
            }
            "share-list" => {
                let name = self
                    .open_list()
                    .and_then(|i| self.pages.lists.get(i))
                    .map_or_else(String::new, |l| l.name.clone());
                let tracks = self.pages.rows[LIST].tracks.clone();
                social(Social::List(name, tracks));
            }
            "rename-list" => {
                let name = plain(text, 80);
                let Some(playlist) = self.list_id(n).filter(|_| !name.is_empty()) else {
                    return;
                };
                self.ask(Cmd::PlaylistRename { playlist, name }, |m, answer| {
                    if let Err(fault) = answer {
                        m.complain(&fault);
                    }
                    m.load_lists();
                });
            }
            "delete-list" => {
                let Some(playlist) = self.list_id(n) else {
                    return;
                };
                self.ask(Cmd::PlaylistDelete { playlist }, |m, answer| {
                    match answer {
                        Ok(_) => {
                            m.pages.open = None;
                            m.put(LIST, Vec::new(), 0);
                            m.main(|g| g.set_page(0));
                            m.home();
                        }
                        Err(fault) => m.complain(&fault),
                    }
                    m.load_lists();
                });
            }
            "find-repeated" => self.find_doubles(),
            "drop-repeated" => {
                let positions = std::mem::take(&mut self.pages.doubles);
                if let Some(id) = self.pages.open.filter(|_| !positions.is_empty()) {
                    self.cut_from(id, positions);
                }
            }
            "export" => self.export(n),
            _ => {}
        }
    }

    fn act_shelf(&mut self, name: &str, n: i32) {
        match name {
            "shelf" => {
                let n = n.clamp(0, 2);
                self.main(|g| {
                    g.set_shelf(n);
                    g.set_shelf_total(0);
                    g.set_page(2);
                });
                self.put(SHELF, Vec::new(), 0);
                self.load_shelf(n);
            }
            "play-shelf" => {
                let tracks = self.pages.rows[SHELF].tracks.clone();
                self.play_queue(tracks, 0);
            }
            "add-folder" => self.add_folder(),
            _ => {
                let folders = self.lily(ModelRc::default(), |g| g.get_folders());
                let Some(path) = usize::try_from(n).ok().and_then(|n| folders.row_data(n)) else {
                    return;
                };
                let path = path.to_string();
                self.ask(Cmd::ForgetFolder { path }, |m, answer| {
                    if let Err(fault) = answer {
                        m.complain(&fault);
                    }
                    m.folders_changed();
                });
            }
        }
    }

    fn folders_changed(&mut self) {
        if self.page_is(2) && self.shelf() == 2 {
            self.load_shelf(2);
        } else {
            self.load_folders();
        }
    }

    fn add_folder(&mut self) {
        let Some(w) = self.w.upgrade() else { return };
        crate::files::ask(
            &w,
            |d| d.pick_folder(),
            |_, path: PathBuf| {
                with(move |m| {
                    m.say(t!("Leyendo la carpeta…"));
                    let path = path.to_string_lossy().into_owned();
                    m.ask(Cmd::ScanFolder { path }, |m, answer| {
                        match answer {
                            Ok(Answer::Scan { added, skipped, .. }) if skipped > 0 => {
                                m.say(&tf!(
                                    "Añadidas: {}. No se pudieron leer: {}.",
                                    added,
                                    skipped
                                ));
                            }
                            Ok(Answer::Scan { added, .. }) => {
                                m.say(&tf!("Añadidas: {}.", added));
                            }
                            Ok(_) => {}
                            Err(fault) => m.complain(&fault),
                        }
                        m.folders_changed();
                    });
                });
            },
        );
    }

    fn act_import(&mut self, name: &str, n: i32, text: &str) {
        match name {
            "import" => {
                let url = text.trim();
                if !url.starts_with("https://") || url.len() > 500 {
                    return self.say(t!("Pega el enlace entero, con https://."));
                }
                self.import(Cmd::Import {
                    url: url.into(),
                    save: false,
                });
            }
            "import-file" => {
                let Some(w) = self.w.upgrade() else { return };
                crate::files::ask(
                    &w,
                    |d| {
                        d.add_filter(t!("Listas"), &["json", "m3u8", "m3u", "csv"])
                            .pick_file()
                    },
                    |_, path: PathBuf| {
                        with(move |m| {
                            let path = path.to_string_lossy().into_owned();
                            m.import(Cmd::ImportFile { path, save: false });
                        });
                    },
                );
            }
            "save-import" => self.save_import(),
            _ => {
                let import = self.pages.import.as_ref();
                let lost = import.and_then(|x| at(&x.missing, n)).cloned();
                if let Some(lost) = lost {
                    self.find_song(&format!("{} {}", lost.title, lost.artist));
                }
            }
        }
    }

    fn act_sound(&mut self, name: &str, n: i32, text: &str) {
        match name {
            "volume" => {
                self.prefs.volume = n.clamp(0, 100) as u8;
                self.send_volume();
                self.show();
            }
            "eq" | "preset" => {
                if name == "preset" {
                    let Some(preset) = at(&PRESETS, n) else {
                        return;
                    };
                    self.prefs.eq = *preset;
                } else if let Ok(db) = text.parse::<f32>()
                    && db.is_finite()
                    && let Some(band) = usize::try_from(n)
                        .ok()
                        .and_then(|i| self.prefs.eq.get_mut(i))
                {
                    *band = db.clamp(-12., 12.);
                }
                let bands = self.prefs.eq;
                self.tell(Cmd::Eq { bands });
            }
            "speed" | "bass" | "reverb" => {
                match name {
                    "speed" => {
                        self.prefs.speed = n.clamp(50, 200) as u16;
                        // Desde aquí se cuenta con la velocidad nueva.
                        self.pos_ms = self.position();
                        self.since = std::time::Instant::now();
                        self.speed = f32::from(self.prefs.speed) / 100.;
                    }
                    "bass" => self.prefs.bass = n.clamp(0, 100) as u8,
                    _ => self.prefs.reverb = n.clamp(0, 100) as u8,
                }
                self.send_effect();
                self.verse(true);
            }
            "crossfade" => {
                self.prefs.crossfade = n.clamp(0, 12) as u8;
                let ms = u32::from(self.prefs.crossfade) * 1000;
                self.tell(Cmd::Crossfade { ms });
            }
            "normalize" => {
                self.prefs.normalize = n == 1;
                self.tell(Cmd::Normalize { on: n == 1 });
            }
            _ => {
                let device = at(&self.pages.devices, n - 1).cloned();
                self.prefs.device.clone_from(&device);
                self.main(|g| g.set_device(n.max(0)));
                self.order(Cmd::Output { device });
            }
        }
        self.keep();
        if name != "volume" {
            self.fill_prefs();
        }
    }

    fn show_cinema(&mut self, on: bool) {
        if let Some(w) = self.w.upgrade() {
            // Un vídeo del chat también puede tenerla a pantalla completa.
            w.window().set_fullscreen(on || w.get_video_full());
        }
        self.cover();
        self.listen();
        if on {
            self.fetch_words();
        }
        self.verse(true);
        self.wake_lily();
    }

    fn copy(&self, text: &str, done: &str) {
        let copied = self
            .w
            .upgrade()
            .and_then(|w| crate::system::native_hwnd(w.window()))
            .is_some_and(|owner| crate::clipboard::put_text(owner, text));
        self.say(if copied {
            done
        } else {
            t!("No se pudo copiar.")
        });
    }

    /// Una canción de una lista y qué hacer con ella.
    pub(super) fn song(&mut self, list: &str, i: usize, action: &str) {
        let real = if list == "vote" { "queue" } else { list };
        let Some(which) = NAMES.iter().position(|n| *n == real) else {
            return self.act_thing(list, i, action);
        };
        let Some(track) = self.pages.rows[which].tracks.get(i).cloned() else {
            return;
        };
        match action {
            "play" => self.play_from(which, i, track),
            "up" if i > 0 => self.order(Cmd::QueueMove {
                from: i as u32,
                to: i as u32 - 1,
            }),
            "down" if i + 1 < self.queue.len() => self.order(Cmd::QueueMove {
                from: i as u32,
                to: i as u32 + 1,
            }),
            "remove" if which == QUEUE => self.order(Cmd::QueueRemove { index: i as u32 }),
            "remove" if which == LIST => {
                // Recién cambiada, esa fila puede ser ya de otra canción.
                if let Some(id) = self.pages.open.filter(|_| self.pages.steady) {
                    self.cut_from(id, vec![i as u32]);
                }
            }
            "pick" => self.pick(i),
            _ => {
                let model = &self.pages.rows[which].model;
                let liked = model.row_data(i).is_some_and(|song| song.liked);
                self.treat(track, liked, action);
            }
        }
    }

    /// Lo que se puede hacer con una canción, esté en la lista que esté.
    fn treat(&mut self, track: Track, liked: bool, action: &str) {
        match action {
            "next" => self.enqueue(vec![track], true),
            "add" => self.enqueue(vec![track], false),
            "like" => self.like(track, !liked),
            "card" => social(Social::Card(track, Vec::new())),
            "copy" if track.link.is_empty() => {
                let text = format!("{} · {}", track.title, track.artist);
                self.copy(&text, t!("Esa fuente no da enlace: se copió el título."));
            }
            "copy" => self.copy(&track.link, t!("Enlace copiado.")),
            "list-new" => {
                let name = match plain(&track.title, 60) {
                    name if name.is_empty() => t!("Lista nueva").to_owned(),
                    name => name,
                };
                self.new_list(name, vec![track], false);
            }
            _ => {
                let id = action
                    .strip_prefix("list")
                    .and_then(|n| n.parse().ok())
                    .and_then(|n| self.list_id(n));
                if let Some(id) = id {
                    self.add_to(id, vec![track]);
                }
            }
        }
    }

    fn play_from(&mut self, which: usize, i: usize, track: Track) {
        match which {
            // «Suena esta» busca la primera igual: si está repetida, hay que
            // decir cuál.
            QUEUE if self.queue.iter().filter(|t| t.same(&track)).count() > 1 => {
                self.play_queue(self.queue.clone(), i);
            }
            QUEUE => self.play_track(track, 0),
            LIST => {
                if let Some(playlist) = self.pages.open {
                    let index = i as u32;
                    self.begin(Cmd::PlaylistPlay { playlist, index }, Some(track));
                }
            }
            // Una emisora no se acaba: no arrastra a las demás.
            _ if track.source == Source::Radio => self.play_queue(vec![track], 0),
            _ => {
                let (tracks, index) = from_here(&self.pages.rows[which].tracks, i);
                self.play_queue(tracks, index);
            }
        }
    }
}

// ---------------------------------------------------------------- ajustes

impl Music {
    pub(super) fn fill_prefs(&self) {
        let p = &self.prefs;
        let preset = PRESETS.iter().position(|x| *x == p.eq);
        self.both(|g| {
            g.set_shown(p.shown);
            g.set_scale(f32::from(p.size) / 100.);
        });
        self.main(|g| {
            g.set_docked(p.docked);
            g.set_mini(p.mini);
            g.set_walks(p.walks);
            g.set_offset(p.offset);
            g.set_source_names(strings(Source::ALL.map(source_name)));
            g.set_source_on(ModelRc::new(VecModel::from(p.sources.to_vec())));
            g.set_eq(ModelRc::new(VecModel::from(p.eq.to_vec())));
            g.set_eq_preset(preset.map_or(-1, |i| i as i32));
            g.set_bass(f32::from(p.bass));
            g.set_reverb(f32::from(p.reverb));
            g.set_crossfade(f32::from(p.crossfade));
            g.set_normalize(p.normalize);
            g.set_speed(f32::from(p.speed) / 100.);
            g.set_sharing(crate::extras::with(|e| e.music));
            g.set_dj(self.mode == Mode::Dj);
        });
        self.prefs_ui(|g| {
            g.set_colors(p.colors);
            g.set_resume(p.resume);
            g.set_idle(p.idle);
            g.set_duck(p.duck);
            g.set_peek(p.peek);
            g.set_still(p.still);
            g.set_greets(p.greets);
            g.set_looks(p.looks);
            g.set_dances(p.dances);
            g.set_cards(p.cards);
            g.set_floats(p.floats);
            g.set_watch(p.watch);
            g.set_history(p.history);
            g.set_catalog(p.catalog);
            g.set_services(ModelRc::new(VecModel::from(p.services.to_vec())));
            g.set_style(i32::from(p.style));
            g.set_has_key(self.pages.has_key);
        });
    }

    pub(super) fn toggle_pref(&mut self, key: &str) {
        let p = &mut self.prefs;
        let flag = match key {
            "colors" => &mut p.colors,
            "resume" => &mut p.resume,
            "idle" => &mut p.idle,
            "duck" => &mut p.duck,
            "peek" => &mut p.peek,
            "still" => &mut p.still,
            "greets" => &mut p.greets,
            "looks" => &mut p.looks,
            "dances" => &mut p.dances,
            "cards" => &mut p.cards,
            "floats" => &mut p.floats,
            "watch" => &mut p.watch,
            "history" => &mut p.history,
            "catalog" => &mut p.catalog,
            "shown" => &mut p.shown,
            "walks" => &mut p.walks,
            _ => return,
        };
        *flag = !*flag;
        self.keep();
        match key {
            "resume" => self.save_queue(),
            "idle" => self.rest(),
            "duck" => self.send_volume(),
            "history" => self.tell(Cmd::Config {
                sources: None,
                jamendo_client_id: None,
                history: Some(self.prefs.history),
            }),
            "catalog" => self.catalog_changed(),
            _ => {}
        }
        self.look_changed();
        if matches!(key, "cards" | "floats" | "watch") {
            social(Social::Page);
        }
    }

    /// Cambió algo de Lily o de los ajustes: se vuelve a pintar todo.
    fn look_changed(&mut self) {
        self.fill_prefs();
        self.dress();
        self.listen();
        self.wake_lily();
    }

    pub(super) fn set_pref(&mut self, name: &str, n: i32, text: &str) {
        self.prefs_ui(|g| {
            g.set_note(SharedString::new());
            if name != "clear-history" {
                g.set_sure(false);
            }
        });
        match name {
            "tab" => {
                if n == 1 && self.engine.is_some() {
                    self.load_folders();
                }
                self.listen();
            }
            "source" => {
                let Some(on) = usize::try_from(n)
                    .ok()
                    .and_then(|i| self.prefs.sources.get_mut(i))
                else {
                    return;
                };
                *on = !*on;
                if self.prefs.has(Source::Jamendo) && !self.pages.has_key {
                    self.prefs_note(t!("Falta la clave de Jamendo: sin ella no responde."));
                }
                self.tell(Cmd::Config {
                    sources: Some(self.prefs.sources()),
                    jamendo_client_id: None,
                    history: None,
                });
                if !self.prefs.has(Source::Radio) {
                    self.put(STATIONS, Vec::new(), 0);
                }
            }
            "service" => {
                let on = usize::try_from(n).ok();
                let Some(on) = on.and_then(|i| self.prefs.services.get_mut(i)) else {
                    return;
                };
                *on = !*on;
                self.catalog_changed();
            }
            "jamendo" => {
                if !prefs::set_jamendo(text) {
                    return self
                        .prefs_note(t!("Esa clave no vale: son letras y números, sin espacios."));
                }
                self.pages.has_key = !text.trim().is_empty();
                // Con clave nueva, la fuente se enciende sola.
                self.prefs.sources[1] = self.pages.has_key;
                self.tell(Cmd::Config {
                    sources: Some(self.prefs.sources()),
                    jamendo_client_id: Some(text.trim().into()),
                    history: None,
                });
            }
            "size" => self.prefs.size = n.clamp(60, 130) as u8,
            "style" => self.prefs.style = n.clamp(0, 4) as u8,
            "clear-history" => return self.clear_history(),
            _ => return,
        }
        if name != "tab" {
            self.keep();
        }
        self.look_changed();
    }

    fn prefs_note(&self, text: &str) {
        self.prefs_ui(|g| g.set_note(text.into()));
    }

    /// El primer clic pregunta; el segundo borra.
    fn clear_history(&mut self) {
        let mut sure = false;
        self.prefs_ui(|g| {
            sure = g.get_sure();
            g.set_sure(!sure);
        });
        if !sure {
            return;
        }
        self.ask(Cmd::ClearHistory, |m, answer| {
            let note = match answer {
                Ok(_) => {
                    m.put(RECENT, Vec::new(), 0);
                    m.put(TOP, Vec::new(), 0);
                    m.propose();
                    m.pages.taste = None;
                    m.main(|g| g.set_my_code(SharedString::new()));
                    t!("Historial y resumen borrados.").to_owned()
                }
                Err(fault) if fault.message.is_empty() => {
                    t!("El motor de música no está disponible.").to_owned()
                }
                Err(fault) => explain(&fault),
            };
            m.prefs_note(&note);
        });
    }

    /// Con quién habla el motor, para «Conexiones» y para Ajustes.
    pub(super) fn contact(&mut self, host: &str) {
        let host = plain(host, 100);
        let valid = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'));
        if !valid || self.pages.hosts.contains(&host) || self.pages.hosts.len() >= 40 {
            return;
        }
        crate::guard::contact(&format!("https://{host}"), "LilyMusic");
        self.pages.hosts.push(host);
        let text = self.pages.hosts.join("\n");
        self.prefs_ui(|g| g.set_hosts(text.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exported_file_gets_a_safe_name() {
        assert_eq!(file_name("Verano: lo mejor?"), "Verano- lo mejor-");
        assert_eq!(file_name("  ..  "), "LilyMusic");
        assert_eq!(file_name("a\nb"), "a b");
    }

    #[test]
    fn long_times_and_months() {
        assert_eq!(long(41 * 60_000), "41 min");
        assert_eq!(long(125 * 60_000), "2 h 05 min");
        assert_eq!(before(2027, 1), (2026, 12));
        assert_eq!(before(2026, 12), (2026, 11));
    }

    #[test]
    fn the_main_color_ignores_gray_borders() {
        let mut p = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(30, 30);
        for (i, px) in p.make_mut_slice().iter_mut().enumerate() {
            *px = if i % 5 < 2 {
                slint::Rgb8Pixel::new(20, 20, 20)
            } else {
                slint::Rgb8Pixel::new(200, 40, 60)
            };
        }
        let c = dominant(&Pixels::Rgb(p));
        assert!(c.red() > c.green() && c.red() > c.blue());
    }

    #[test]
    fn a_radio_has_no_length() {
        let mut t = Track {
            source: Source::Radio,
            id: "x".into(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            dur_ms: 0,
            art: String::new(),
            genre: String::new(),
            link: String::new(),
        };
        assert_eq!(row(&t).length, "");
        t.source = Source::Audius;
        assert_ne!(row(&t).length, "");
        assert!(!row(&t).title.is_empty());
    }
}
