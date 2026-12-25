//! Del catálogo del motor a lo que se ve: qué se dice de cada canción, artista
//! y álbum, qué pide cada filtro y cómo se juntan dos avisos de una misma
//! búsqueda. Aquí no hay ventana ni motor: son cuentas, y se prueban solas.

use std::collections::HashSet;

use dl_music::proto::{
    AlbumCard, AlbumKind, Artist, ArtistCard, Code, Credit, Down, Filters, Found, ListCard, Plays,
    Rights, Role, Service, Site, Song, Source, Track, Version, What,
};
use slint::SharedString;

use super::{GENRES, hue, long, songs as so_many, source_name};
use crate::{FindCredit, FindItem, compose::fold};

/// Búsquedas que se recuerdan mientras DisCol está abierto.
const ASKED: usize = 8;
/// El dibujo de «original» en la interfaz: `version` de `FindItem`.
const ORIGINAL: i32 = 1;

// -------------------------------------------------------------- comparar

/// Solo las palabras, en minúsculas y sin tildes ni signos: para comparar.
pub(super) fn words(text: &str) -> String {
    let mut out = String::new();
    for c in fold(text).chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !matches!(c, '\'' | '’' | '´' | '`') && !out.is_empty() && !out.ends_with(' ')
        {
            out.push(' ');
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// Si dicen lo mismo. Lo que solo tiene signos se compara tal cual.
fn alike(a: &str, b: &str) -> bool {
    let (x, y) = (words(a), words(b));
    x == y && (!x.is_empty() || a.trim() == b.trim())
}

/// El título sin lo que lo acompaña: «Luz (Live)», «Luz - Remastered» y «Luz
/// feat. Ana» son «Luz».
fn heart(title: &str) -> &str {
    // Las letras ASCII ocupan lo mismo en minúscula: las posiciones valen.
    let low = title.to_ascii_lowercase();
    let cut = [" (", " [", " - ", " – ", " feat.", " feat ", " ft.", " ft "]
        .iter()
        .filter_map(|mark| low.find(mark))
        .min()
        .unwrap_or(title.len());
    let start = title[..cut].trim();
    if start.is_empty() { title } else { start }
}

/// Lo que de una canción suena aquí, en todos sus sitios.
fn heres(song: &Song) -> impl Iterator<Item = &Track> {
    song.sites.iter().filter_map(|site| match site {
        Site::Here { track, .. } => Some(track),
        _ => None,
    })
}

/// Si `track` es lo que suena al poner `song`.
pub(super) fn holds(song: &Song, track: &Track) -> bool {
    heres(song).any(|mine| mine.same(track))
}

/// Si son la misma grabación, aunque de una se sepa más que de la otra.
pub(super) fn same(a: &Song, b: &Song) -> bool {
    if !a.id.is_empty() && !b.id.is_empty() {
        return a.id == b.id;
    }
    if a.track().is_some() && b.track().is_some() {
        return heres(a).any(|x| holds(b, x));
    }
    (a.version, a.doubt) == (b.version, b.doubt)
        && alike(&a.title, &b.title)
        && alike(&a.artist, &b.artist)
}

/// Si está en algún catálogo. De lo demás solo se sabe cómo lo llamó quien lo
/// subió.
pub(super) fn known(song: &Song) -> bool {
    let exact = |site: &Site| matches!(site, Site::Outside { exact: true, .. });
    !song.id.is_empty() || song.sites.iter().any(exact)
}

/// Lo que se ve con lo último que llegó. Las primeras `keep` filas siguen donde
/// estaban, para que nada salte bajo el ratón; las demás, como las da el motor.
pub(super) fn merge<T>(
    shown: &[T],
    all: Vec<T>,
    keep: usize,
    same: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    let mut left: Vec<Option<T>> = all.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(left.len());
    for old in shown.iter().take(keep) {
        let new = left
            .iter_mut()
            .find(|new| new.as_ref().is_some_and(|new| same(old, new)));
        out.extend(new.and_then(Option::take));
    }
    out.extend(left.into_iter().flatten());
    out
}

/// Si algo de lo mejor que trae el motor quedaría fuera de la vista. Sus cuatro
/// primeras son lo que se buscaba y, si la hay, una que suena aquí.
pub(super) fn buried<T>(shown: &[T], all: &[T], same: impl Fn(&T, &T) -> bool) -> bool {
    let sight = &shown[..shown.len().min(6)];
    let hidden = |new: &T| !sight.iter().any(|old| same(old, new));
    all.iter().take(4).any(hidden)
}

/// Otra versión de `want` que sí suena aquí: del mismo artista o, si no y con
/// `last`, la de otro que el motor da por versión suya. Mientras siga llegando
/// música puede salir una mejor. Las dudosas no se proponen.
pub(super) fn twin<'a>(
    want: &Song,
    among: impl IntoIterator<Item = &'a Song>,
    last: bool,
) -> Option<&'a Song> {
    let (title, artist) = (words(heart(&want.title)), words(&want.artist));
    if title.is_empty() {
        return None;
    }
    let mine = |s: &Song| words(&s.artist) == artist;
    among
        .into_iter()
        .filter(|s| s.track().is_some() && !s.doubt && !same(s, want))
        .filter(|s| words(heart(&s.title)) == title)
        .filter(|s| mine(s) || last && s.version == Version::Cover)
        .min_by_key(|s| (!mine(s), s.version != Version::Original))
}

/// Con qué se busca otra versión de `song`: sin lo que acompaña al título.
pub(super) fn plainly(song: &Song) -> String {
    format!("{} {}", heart(&song.title), song.artist)
}

// -------------------------------------------------------------- lo que se ve

fn dots<'a>(parts: impl IntoIterator<Item = &'a str>) -> SharedString {
    let parts: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    parts.join(" · ").into()
}

fn named(title: &str) -> SharedString {
    if title.is_empty() {
        t!("Canción sin título").into()
    } else {
        title.into()
    }
}

/// De dónde sale lo que suena aquí.
fn here(source: Source) -> SharedString {
    match source {
        Source::Local => t!("Tu disco").into(),
        _ => source_name(source).into(),
    }
}

/// 0 no se sabe si está, 1 hay que buscarla allí, 2 el enlace es el suyo.
fn way(sites: &[Site], wanted: Service) -> i32 {
    sites
        .iter()
        .find_map(|site| match site {
            Site::Outside { service, exact, .. } if *service == wanted => {
                Some(1 + i32::from(*exact))
            }
            _ => None,
        })
        .unwrap_or(0)
}

fn outside(item: &mut FindItem, sites: &[Site]) {
    item.spotify = way(sites, Service::Spotify);
    item.youtube = way(sites, Service::YoutubeMusic);
    item.apple = way(sites, Service::AppleMusic);
    item.deezer = way(sites, Service::Deezer);
}

pub(super) fn song(song: &Song) -> FindItem {
    let version = match song.version {
        // Solo se dice «original» de una que está en el catálogo.
        Version::Original => i32::from(known(song) && !song.doubt) * ORIGINAL,
        Version::Live => 2,
        Version::Remix => 3,
        Version::Cover => 4,
        Version::SpedUp => 5,
        Version::Slowed => 6,
        Version::Instrumental => 7,
        Version::Other => 8,
    };
    let year = match song.year {
        0 => String::new(),
        year => year.to_string(),
    };
    let apart = song.version != Version::Original && !song.note.is_empty();
    let mut item = FindItem {
        title: named(&song.title),
        who: song.artist.as_str().into(),
        note: dots([year.as_str(), if apart { &song.note } else { &song.album }]),
        length: match song.dur_ms {
            0 => SharedString::new(),
            ms => dl_music::clock(ms).into(),
        },
        version,
        here: song.track().map(|t| here(t.source)).unwrap_or_default(),
        doubt: song.doubt,
        tint: hue(&song.artist, &song.title),
        ..FindItem::default()
    };
    outside(&mut item, &song.sites);
    item
}

/// «Original» se dice de la primera de cada título. De las demás el motor solo
/// sabe que son de estudio, y pueden ser de otro artista. Con `quiet`, de
/// ninguna: en la página de un disco o de un artista no dice nada.
pub(super) fn say_once(items: &mut [FindItem], quiet: bool) {
    let mut said = HashSet::new();
    for item in items.iter_mut().filter(|x| x.version == ORIGINAL) {
        if quiet || !said.insert(words(heart(&item.title))) {
            item.version = 0;
        }
    }
}

pub(super) fn artist(card: &ArtistCard) -> FindItem {
    FindItem {
        title: card.name.as_str().into(),
        note: dots([country(&card.country), &card.note]),
        tint: hue(&card.name, ""),
        ..FindItem::default()
    }
}

/// La cabecera de su página: «Colombia · electrónica, synth-pop» y, en `here`,
/// si algo suyo suena entero aquí.
pub(super) fn artist_page(page: &Artist) -> FindItem {
    let styles: Vec<String> = page.genres.iter().take(3).map(|g| style(g)).collect();
    let sounds = page.top.iter().find_map(Song::track);
    let mut item = FindItem {
        note: dots([country(&page.card.country), &styles.join(", ")]),
        here: sounds.map(|t| here(t.source)).unwrap_or_default(),
        ..artist(&page.card)
    };
    outside(&mut item, &page.sites);
    item
}

/// Un estilo, en el idioma de la app si es de los suyos.
fn style(genre: &str) -> String {
    let mine = |(_, query): &&(&'static str, &str)| words(query) == words(genre);
    match GENRES.iter().find(mine) {
        Some((name, _)) => t!(name).to_lowercase(),
        None => genre.to_owned(),
    }
}

/// Con `day`, de las novedades: importa el día y no el año.
pub(super) fn album(card: &AlbumCard, day: bool) -> FindItem {
    let (year, exact) = when(&card.date);
    let kind = kind(card.kind);
    let mut item = FindItem {
        title: named(&card.title),
        who: card.artist.as_str().into(),
        note: match exact.filter(|_| day) {
            Some(exact) => dots([kind, &exact]),
            None => dots([year, kind]),
        },
        tint: hue(&card.artist, &card.title),
        ..FindItem::default()
    };
    outside(&mut item, &card.sites);
    item
}

pub(super) fn list(card: &ListCard) -> FindItem {
    FindItem {
        title: named(&card.name),
        who: match card.source {
            Source::Local => t!("Tuya").into(),
            source if card.owner.is_empty() => source_name(source).into(),
            _ => card.owner.as_str().into(),
        },
        note: match card.count {
            0 => SharedString::new(),
            n => so_many(n as usize).into(),
        },
        tint: hue(&card.owner, &card.name),
        ..FindItem::default()
    }
}

/// «Álbum · 2026», debajo del nombre de un disco.
pub(super) fn album_line(card: &AlbumCard) -> SharedString {
    dots([kind(card.kind), when(&card.date).0])
}

/// «12 canciones · 41 min». Sin el tiempo si de alguna no se sabe.
pub(super) fn album_size(songs: &[Song]) -> SharedString {
    if songs.is_empty() {
        return SharedString::new();
    }
    let count = so_many(songs.len());
    let whole = if songs.iter().all(|s| s.dur_ms > 0) {
        long(songs.iter().map(|s| s.dur_ms).sum())
    } else {
        String::new()
    };
    dots([count.as_str(), &whole])
}

/// El año, y el día y el mes si se saben: «2026-12-18» es `("2026", "18 dic")`.
fn when(date: &str) -> (&str, Option<String>) {
    let mut parts = date.split('-');
    let year = parts
        .next()
        .filter(|y| y.len() == 4 && y.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or_default();
    let mut number = || parts.next().and_then(|n| n.parse::<usize>().ok());
    let day = match (number(), number()) {
        (Some(month @ 1..=12), Some(day @ 1..=31)) if !year.is_empty() => {
            Some(format!("{day} {}", short_month(month)))
        }
        _ => None,
    };
    (year, day)
}

fn short_month(month: usize) -> &'static str {
    match month {
        1 => t!("ene"),
        2 => t!("feb"),
        3 => t!("mar"),
        4 => t!("abr"),
        5 => t!("may"),
        6 => t!("jun"),
        7 => t!("jul"),
        8 => t!("ago"),
        9 => t!("sep"),
        10 => t!("oct"),
        11 => t!("nov"),
        _ => t!("dic"),
    }
}

fn kind(kind: AlbumKind) -> &'static str {
    match kind {
        AlbumKind::Album => t!("Álbum"),
        AlbumKind::Ep => t!("EP"),
        AlbumKind::Single => t!("Sencillo"),
        AlbumKind::Live => t!("Directo"),
        AlbumKind::Compilation => t!("Recopilatorio"),
        AlbumKind::Remix => t!("Remezclas"),
        AlbumKind::Soundtrack => t!("Banda sonora"),
        AlbumKind::Other => t!("Disco"),
    }
}

/// Los países de los que más artistas salen aquí. De los demás no se dice nada.
pub(super) fn country(code: &str) -> &'static str {
    match code {
        "AR" => t!("Argentina"),
        "AU" => t!("Australia"),
        "BE" => t!("Bélgica"),
        "BR" => t!("Brasil"),
        "CA" => t!("Canadá"),
        "CL" => t!("Chile"),
        "CO" => t!("Colombia"),
        "CU" => t!("Cuba"),
        "DE" => t!("Alemania"),
        "DO" => t!("República Dominicana"),
        "EC" => t!("Ecuador"),
        "ES" => t!("España"),
        "FR" => t!("Francia"),
        "GB" => t!("Reino Unido"),
        "IE" => t!("Irlanda"),
        "IT" => t!("Italia"),
        "JM" => t!("Jamaica"),
        "JP" => t!("Japón"),
        "KR" => t!("Corea del Sur"),
        "MX" => t!("México"),
        "NL" => t!("Países Bajos"),
        "NO" => t!("Noruega"),
        "PA" => t!("Panamá"),
        "PE" => t!("Perú"),
        "PR" => t!("Puerto Rico"),
        "PT" => t!("Portugal"),
        "SE" => t!("Suecia"),
        "US" => t!("Estados Unidos"),
        "UY" => t!("Uruguay"),
        "VE" => t!("Venezuela"),
        _ => "",
    }
}

// -------------------------------------------------------------- quién lo hizo

/// Nombres seguidos, sin pasar de `most`: «Ana, Leo y 3 más».
fn names(names: &[String], most: usize) -> String {
    let shown = names[..names.len().min(most)].join(", ");
    match names.len() - names.len().min(most) {
        0 => shown,
        more => tf!("{} y {} más", shown, more),
    }
}

pub(super) fn made_by(credits: &[Credit]) -> Vec<FindCredit> {
    let role = |role: Role| match role {
        Role::Writer => t!("Escrito por"),
        Role::Producer => t!("Producido por"),
        Role::Mix => t!("Mezcla"),
        Role::Master => t!("Masterización"),
        Role::Recording => t!("Grabación"),
        Role::Arranger => t!("Arreglos"),
        Role::Performer => t!("Interpretación"),
        Role::Other => t!("Otros"),
    };
    credits
        .iter()
        .filter(|c| !c.names.is_empty())
        .map(|c| FindCredit {
            role: role(c.role).into(),
            names: names(&c.names, 8).into(),
        })
        .collect()
}

/// Lo principal en una línea: «Escrito por Kaia · Mezcla de Aurora Vélez».
pub(super) fn credit_line(credits: &[Credit]) -> SharedString {
    let told: Vec<String> = [Role::Writer, Role::Producer, Role::Mix]
        .into_iter()
        .filter_map(|role| credits.iter().find(|c| c.role == role))
        .filter(|c| !c.names.is_empty())
        .map(|c| {
            let names = names(&c.names, 2);
            match c.role {
                Role::Writer => tf!("Escrito por {}", names),
                Role::Producer => tf!("Producido por {}", names),
                _ => tf!("Mezcla de {}", names),
            }
        })
        .collect();
    dots(told.iter().map(String::as_str))
}

/// Con qué permiso se oye una canción libre: entero y solo la licencia. Nada
/// en las del disco ni en las radios.
pub(super) fn rights(track: &Track, rights: &Rights) -> (SharedString, SharedString) {
    if matches!(
        track.source,
        Source::Local | Source::Radio | Source::Preview
    ) {
        return Default::default();
    }
    (
        dots([rights.license.as_str(), &rights.by]),
        rights.license.as_str().into(),
    )
}

// -------------------------------------------------------------- la búsqueda

/// Qué se pide con cada ficha: todo, canciones, artistas, álbumes o listas.
pub(super) fn what(kind: i32) -> What {
    match kind {
        1 => What::Song,
        2 => What::Artist,
        3 => What::Album,
        4 => What::List,
        _ => What::Any,
    }
}

/// Lo elegido en cada filtro, por su posición. 0, cualquiera.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Picks {
    pub year: i32,
    pub genre: i32,
    pub language: i32,
    pub span: i32,
    pub pace: i32,
    pub full: bool,
}

/// El reloj puede ir mal: antes de este año no se ofrece nada raro.
fn this_year(year: i32) -> u16 {
    year.clamp(2022, 2100) as u16
}

pub(super) fn years(now: i32) -> Vec<String> {
    let now = this_year(now);
    vec![
        t!("Cualquiera").to_owned(),
        now.to_string(),
        (now - 1).to_string(),
        tf!("2020 a {}", now - 2),
        t!("Años 2010").to_owned(),
        t!("Años 2000").to_owned(),
        t!("Años 90").to_owned(),
        t!("Años 80").to_owned(),
        t!("Antes de 1980").to_owned(),
    ]
}

const LANGUAGES: [&str; 7] = ["es", "en", "pt", "fr", "it", "de", "ja"];

pub(super) fn languages() -> Vec<&'static str> {
    vec![
        t!("Cualquiera"),
        t!("Español"),
        t!("Inglés"),
        t!("Portugués"),
        t!("Francés"),
        t!("Italiano"),
        t!("Alemán"),
        t!("Japonés"),
    ]
}

pub(super) fn spans() -> Vec<&'static str> {
    vec![
        t!("Cualquiera"),
        t!("Menos de 2 min"),
        t!("De 2 a 4 min"),
        t!("De 4 a 8 min"),
        t!("Más de 8 min"),
    ]
}

pub(super) fn paces() -> Vec<&'static str> {
    vec![
        t!("Cualquiera"),
        t!("Lento, menos de 90"),
        t!("Medio, de 90 a 120"),
        t!("Rápido, más de 120"),
    ]
}

/// Lo que se pide al motor con los filtros elegidos.
pub(super) fn filters(picks: Picks, now: i32) -> Filters {
    const MINUTE: u64 = 60_000;
    let now = this_year(now);
    let (year_from, year_to) = match picks.year {
        1 => (now, now),
        2 => (now - 1, now - 1),
        3 => (2020, now - 2),
        4 => (2010, 2019),
        5 => (2000, 2009),
        6 => (1990, 1999),
        7 => (1980, 1989),
        8 => (0, 1979),
        _ => (0, 0),
    };
    let (dur_from_ms, dur_to_ms) = match picks.span {
        1 => (0, 2 * MINUTE),
        2 => (2 * MINUTE, 4 * MINUTE),
        3 => (4 * MINUTE, 8 * MINUTE),
        4 => (8 * MINUTE, 0),
        _ => (0, 0),
    };
    let (bpm_from, bpm_to) = match picks.pace {
        1 => (0, 89),
        2 => (90, 120),
        3 => (121, 0),
        _ => (0, 0),
    };
    let nth = |n: i32| usize::try_from(n - 1).ok();
    Filters {
        year_from,
        year_to,
        genre: match nth(picks.genre).and_then(|n| GENRES.get(n)) {
            // El motor lo compara palabra por palabra.
            Some((_, "lofi")) => "lo-fi".into(),
            Some((_, genre)) => (*genre).into(),
            None => String::new(),
        },
        language: nth(picks.language)
            .and_then(|n| LANGUAGES.get(n))
            .map(|l| (*l).to_owned())
            .unwrap_or_default(),
        dur_from_ms,
        dur_to_ms,
        bpm_from,
        bpm_to,
        full: picks.full,
    }
}

/// Quién no contestó, en una línea. Lo que está apagado o no sabe de eso no
/// es un fallo.
pub(super) fn downs(errors: &[Down]) -> String {
    let mut who: Vec<&str> = Vec::new();
    for down in errors.iter().filter(|d| lost(d)) {
        if !who.contains(&down.who.as_str()) {
            who.push(&down.who);
        }
    }
    match who[..] {
        [] => String::new(),
        [one] => tf!("{} no contesta.", one),
        [one, two] => tf!("{} y {} no contestan.", one, two),
        [one, .., _] => tf!("{} y {} más no contestan.", one, who.len() - 1),
    }
}

fn lost(down: &Down) -> bool {
    !matches!(
        down.fault.code,
        Code::Disabled | Code::NotFound | Code::Unsupported | Code::Invalid
    )
}

/// Si no hay conexión: no llegó nada de fuera y casi nadie pudo contestar.
/// `asked` es a cuántos se preguntó.
pub(super) fn offline(found: &Found, asked: usize) -> bool {
    let home = |s: &Song| s.track().is_some_and(|t| t.source == Source::Local);
    let away = found.songs.iter().any(|s| !home(s))
        || !found.artists.is_empty()
        || !found.albums.is_empty()
        || found.lists.iter().any(|l| l.source != Source::Local);
    let cut = |d: &&Down| matches!(d.fault.code, Code::Network | Code::Timeout);
    let failed = found.errors.iter().filter(cut).count();
    !away && failed > 0 && failed * 2 > asked
}

/// Guarda lo buscado, lo último primero. Los enlaces no, ni lo que se escribe
/// de camino: «mar» no se queda si lo siguiente fue «marea».
pub(super) fn remember(asked: &mut Vec<String>, text: &str) {
    let new = words(text);
    if new.chars().count() < 2 || text.contains("://") {
        return;
    }
    if let Some(last) = asked.first().map(|last| words(last)) {
        if last.starts_with(&new) {
            return;
        }
        if new.starts_with(&last) {
            asked.remove(0);
        }
    }
    asked.retain(|old| words(old) != new);
    asked.insert(0, text.trim().chars().take(80).collect());
    asked.truncate(ASKED);
}

/// La línea de debajo del saludo. Sin novedades suyas, nada.
pub(super) fn news(yours: usize) -> String {
    match yours {
        0 => String::new(),
        1 => t!("1 novedad de un artista que escuchas").to_owned(),
        n => tf!("{} novedades de artistas que escuchas", n),
    }
}

/// Las que suenan enteras aquí, en su orden, y por dónde va la fila `i`. Las
/// dudosas se saltan, menos si es la que se pulsó.
pub(super) fn playable<'a>(
    songs: impl IntoIterator<Item = &'a Song>,
    i: usize,
) -> (Vec<Track>, usize) {
    let mut out = Vec::new();
    let mut index = 0;
    for (n, song) in songs.into_iter().enumerate() {
        if n == i {
            index = out.len();
        }
        if song.plays == Plays::Full && (n == i || !song.doubt) {
            out.extend(song.track().cloned());
        }
    }
    (out, index)
}

#[cfg(test)]
mod tests {
    use dl_music::proto::Fault;

    use super::*;

    const LUZ: &str = "9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3";
    const MAR: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

    fn track(id: &str) -> Track {
        Track {
            source: Source::Audius,
            id: id.into(),
            title: "Luz".into(),
            artist: "Marea".into(),
            album: String::new(),
            dur_ms: 187_000,
            art: String::new(),
            genre: String::new(),
            link: String::new(),
        }
    }

    fn named(title: &str, artist: &str) -> Song {
        Song {
            title: title.into(),
            artist: artist.into(),
            ..Song::default()
        }
    }

    /// Una que suena aquí.
    fn free(title: &str, artist: &str, id: &str) -> Song {
        let mut track = track(id);
        (track.title, track.artist) = (title.into(), artist.into());
        Song::from(track)
    }

    fn out(service: Service, exact: bool) -> Site {
        Site::Outside {
            service,
            url: format!("{}x", service.home()),
            exact,
        }
    }

    fn down(who: &str, code: Code) -> Down {
        Down {
            who: who.into(),
            fault: Fault::new(code, "x"),
        }
    }

    fn titles(songs: &[Song]) -> Vec<&str> {
        songs.iter().map(|s| s.title.as_str()).collect()
    }

    #[test]
    fn words_ignore_marks_accents_and_apostrophes() {
        assert_eq!(words("  ¡Corazón,  Partío! "), "corazon partio");
        assert_eq!(words("Don’t Stop"), "dont stop");
        assert_eq!(words("AC/DC"), "ac dc");
        assert_eq!(words("…"), "");
        // Dos que solo tienen signos no son la misma por eso.
        assert!(alike("???", "???") && !alike("???", "!!!"));
    }

    #[test]
    fn the_heart_of_a_title_loses_its_labels() {
        for title in [
            "Luz",
            "Luz (En vivo)",
            "Luz [2019]",
            "Luz - Remastered 2011",
            "Luz FEAT. Ana",
            "Luz ft. Ana (Live)",
        ] {
            assert_eq!(heart(title), "Luz", "{title}");
        }
        assert_eq!(heart("(I Can’t Get No) Luz"), "(I Can’t Get No) Luz");
        assert_eq!(heart("Çà et là (İstanbul)"), "Çà et là");
        assert_eq!(heart(" (x)"), " (x)");
    }

    #[test]
    fn a_song_is_the_same_when_more_is_known_of_it() {
        let bare = free("Luz", "Marea", "A1");
        let known = Song {
            id: LUZ.into(),
            ..bare.clone()
        };
        assert!(same(&bare, &known) && same(&known, &bare));
        // Dos subidas distintas con el mismo nombre no lo son.
        assert!(!same(&bare, &free("Luz", "Marea", "B2")));
        // Ni la original y su directo.
        let live = Song {
            version: Version::Live,
            ..named("Luz", "Marea")
        };
        assert!(!same(&named("Luz", "Marea"), &live));
        assert!(same(&named("LUZ", "Márea"), &named("Luz", "Marea")));
        let other = Song {
            id: MAR.into(),
            ..known.clone()
        };
        assert!(!same(&known, &other));
    }

    #[test]
    fn what_is_in_sight_does_not_move() {
        let shown = vec![
            free("A", "x", "A1"),
            free("B", "x", "B1"),
            free("C", "x", "C1"),
        ];
        let all = vec![
            free("C", "x", "C1"),
            named("Nueva", "y"),
            free("B", "x", "B1"),
            free("A", "x", "A1"),
        ];
        let kept = |keep| merge(&shown, all.clone(), keep, same);
        assert_eq!(titles(&kept(3)), ["A", "B", "C", "Nueva"]);
        // De las que aún no se han visto manda el orden del motor.
        assert_eq!(titles(&kept(1)), ["A", "C", "Nueva", "B"]);
        assert_eq!(titles(&kept(0)), titles(&all));
        // La que se unió a otra se va; ninguna sale dos veces.
        let kept = merge(&shown, vec![free("B", "x", "B1")], 3, same);
        assert_eq!(titles(&kept), ["B"]);
        let twice = vec![free("A", "x", "A1"), free("A", "x", "A1")];
        assert_eq!(merge(&twice, all, 2, same).len(), 4);
    }

    #[test]
    fn the_best_is_hidden_when_it_is_far_down() {
        let row = |n: u32| free(&format!("T{n}"), "x", &n.to_string());
        let rows = |all: &[u32]| all.iter().map(|n| row(*n)).collect::<Vec<Song>>();
        let shown = rows(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let hidden = |all: &[u32]| buried(&shown, &rows(all), same);
        // Otro orden de lo que ya se ve no obliga a mover nada.
        assert!(!hidden(&[6, 5, 4, 3]));
        assert!(!hidden(&[1, 2, 3, 4, 99]), "la quinta puede esperar");
        assert!(hidden(&[1, 2, 3, 99]), "una de las cuatro es nueva");
        assert!(hidden(&[7, 1, 2, 3]), "está, pero más abajo");
        assert!(!hidden(&[]) && buried(&[], &rows(&[1]), same));
    }

    #[test]
    fn original_is_said_once_for_each_title() {
        let studio = |title: &str, artist: &str| Song {
            sites: vec![out(Service::AppleMusic, true)],
            ..named(title, artist)
        };
        let live = Song {
            version: Version::Live,
            ..studio("Luz (En vivo)", "Marea")
        };
        let songs = [
            free("Luz", "Quien la subió", "A1"),
            studio("Luz", "Marea"),
            live,
            studio("LUZ (Remastered 2011)", "Marea"),
            studio("Luz", "Dos Chelos"),
            studio("Sol", "Marea"),
        ];
        let said = |quiet| {
            let mut items: Vec<FindItem> = songs.iter().map(song).collect();
            say_once(&mut items, quiet);
            items.iter().map(|x| x.version).collect::<Vec<i32>>()
        };
        // La que no está en ningún catálogo no gasta la etiqueta.
        assert_eq!(said(false), [0, 1, 2, 0, 0, 1]);
        assert_eq!(said(true), [0, 0, 2, 0, 0, 0]);
    }

    #[test]
    fn a_twin_plays_here_and_says_who_it_is() {
        let want = Song {
            id: LUZ.into(),
            ..named("Luz (Remastered)", "Marea")
        };
        let live = Song {
            version: Version::Live,
            ..free("Luz (En vivo)", "Marea", "L1")
        };
        let cover = Song {
            version: Version::Cover,
            ..free("Luz", "Ana", "C1")
        };
        let doubt = Song {
            doubt: true,
            ..free("Luz", "Marea", "D1")
        };
        // Se llama igual, pero nadie dice que sea la misma canción.
        let stranger = free("Luz", "Otra Banda", "S1");
        let among = [
            stranger.clone(),
            cover.clone(),
            doubt.clone(),
            live.clone(),
            want.clone(),
        ];
        assert_eq!(twin(&want, &among, true), Some(&live));
        assert_eq!(twin(&want, &among, false), Some(&live));
        // La de otro artista espera a que acabe la búsqueda.
        let others = [stranger, cover.clone()];
        assert_eq!(twin(&want, &others, true), Some(&cover));
        assert_eq!(twin(&want, &others, false), None);
        assert_eq!(twin(&want, &[doubt, want.clone()], true), None);
        // La que solo se abre fuera no sirve.
        assert_eq!(twin(&want, &[named("Luz", "Marea")], true), None);
        assert_eq!(plainly(&want), "Luz Marea");
    }

    #[test]
    fn a_row_says_how_it_plays_before_the_click() {
        let row = song(&Song {
            id: LUZ.into(),
            year: 1997,
            album: "Orillas".into(),
            dur_ms: 262_000,
            sites: vec![
                out(Service::Spotify, true),
                out(Service::YoutubeMusic, false),
            ],
            ..named("Luz", "Marea")
        });
        assert_eq!(row.note, "1997 · Orillas");
        assert_eq!((row.version, row.here.as_str()), (1, ""));
        assert_eq!(
            (row.spotify, row.youtube, row.apple, row.deezer),
            (2, 1, 0, 0)
        );
        assert_eq!(row.length, "4:22");

        // De una fuente libre: suena, y no se dice que sea la original.
        let row = song(&free("Luz", "Marea", "A1"));
        assert_eq!((row.version, row.here.as_str()), (0, "Audius"));
        let mut mine = track("A1");
        mine.source = Source::Local;
        assert_eq!(song(&Song::from(mine)).here, "Tu disco");

        // Lo que no se sabe no se inventa.
        let row = song(&Song {
            version: Version::Live,
            note: "live, 2001-06-04: Pinkpop".into(),
            album: "Orillas".into(),
            ..named("", "")
        });
        assert_eq!(row.title, "Canción sin título");
        assert_eq!(row.note, "live, 2001-06-04: Pinkpop");
        assert_eq!((row.length.as_str(), row.version), ("", 2));
        let doubt = Song {
            id: LUZ.into(),
            doubt: true,
            ..named("Luz", "Marea")
        };
        assert_eq!(song(&doubt).version, 0);
    }

    #[test]
    fn dates_are_told_as_far_as_they_are_known() {
        assert_eq!(when("2026-12-18"), ("2026", Some("18 dic".into())));
        assert_eq!(when("2026-12"), ("2026", None));
        assert_eq!(when("2026"), ("2026", None));
        for odd in ["", "mañana", "26-1-1", "2026-13-01", "2026-00-10", "-1"] {
            assert_eq!(when(odd).1, None, "{odd}");
        }
        let card = AlbumCard {
            title: "Orillas".into(),
            artist: "Marea".into(),
            kind: AlbumKind::Single,
            date: "2026-12-22".into(),
            ..AlbumCard::default()
        };
        assert_eq!(album(&card, true).note, "Sencillo · 22 dic");
        assert_eq!(album(&card, false).note, "2026 · Sencillo");
        assert_eq!(album_line(&card), "Sencillo · 2026");
        let bare = AlbumCard {
            title: "Orillas".into(),
            ..AlbumCard::default()
        };
        assert_eq!(album(&bare, true).note, "Álbum");
    }

    #[test]
    fn an_album_only_adds_up_what_it_knows() {
        let long = Song {
            dur_ms: 200_000,
            ..named("a", "b")
        };
        assert_eq!(album_size(&[]), "");
        assert_eq!(album_size(&vec![long.clone(); 5]), "5 canciones · 16 min");
        assert_eq!(album_size(&[long, named("c", "d")]), "2 canciones");
    }

    #[test]
    fn credits_fit_in_a_line() {
        let credit = |role, names: &[&str]| Credit {
            role,
            names: names.iter().map(|n| (*n).to_owned()).collect(),
        };
        let credits = [
            credit(Role::Mix, &["Aurora"]),
            credit(Role::Writer, &["Kaia", "Leo", "Ana", "Sol"]),
            credit(Role::Master, &["Nadie"]),
            credit(Role::Producer, &[]),
        ];
        assert_eq!(
            credit_line(&credits),
            "Escrito por Kaia, Leo y 2 más · Mezcla de Aurora"
        );
        let all = made_by(&credits);
        assert_eq!(all.len(), 3);
        assert_eq!(
            (all[1].role.as_str(), all[1].names.as_str()),
            ("Escrito por", "Kaia, Leo, Ana, Sol")
        );
        assert_eq!(credit_line(&[]), "");
    }

    #[test]
    fn the_license_goes_with_what_plays() {
        let by = Rights {
            license: "CC BY 4.0".into(),
            url: String::new(),
            by: "Marea Alta".into(),
        };
        let (whole, short) = rights(&track("A1"), &by);
        assert_eq!(
            (whole.as_str(), short.as_str()),
            ("CC BY 4.0 · Marea Alta", "CC BY 4.0")
        );
        let mut mine = track("A1");
        mine.source = Source::Local;
        assert_eq!(rights(&mine, &by), Default::default());
    }

    #[test]
    fn filters_ask_for_what_their_label_says() {
        let year = |year| {
            let f = filters(
                Picks {
                    year,
                    ..Picks::default()
                },
                2026,
            );
            (f.year_from, f.year_to)
        };
        assert_eq!(years(2026).len(), 9);
        assert_eq!(years(2026)[3], "2020 a 2024");
        assert_eq!(
            (year(0), year(1), year(2)),
            ((0, 0), (2026, 2026), (2025, 2025))
        );
        assert_eq!((year(3), year(8)), ((2020, 2024), (0, 1979)));
        // Con el reloj del equipo en 1980 tampoco se pide un disparate.
        assert_eq!(years(1980)[1], "2022");

        let all = filters(
            Picks {
                year: 0,
                genre: 1,
                language: 7,
                span: 2,
                pace: 1,
                full: true,
            },
            2026,
        );
        assert_eq!((all.genre.as_str(), all.language.as_str()), ("lo-fi", "ja"));
        assert_eq!((all.dur_from_ms, all.dur_to_ms), (120_000, 240_000));
        assert_eq!((all.bpm_from, all.bpm_to, all.full), (0, 89, true));
        assert_eq!(filters(Picks::default(), 2026), Filters::default());
        // Una opción que no existe es como no elegir ninguna.
        let odd = Picks {
            genre: 99,
            language: -3,
            ..Picks::default()
        };
        assert_eq!(filters(odd, 2026), Filters::default());
        assert_eq!(languages().len(), LANGUAGES.len() + 1);
        assert_eq!((spans().len(), paces().len()), (5, 4));
    }

    #[test]
    fn who_did_not_answer_is_told_small() {
        let net = |who| down(who, Code::Network);
        assert_eq!(downs(&[]), "");
        assert_eq!(downs(&[down("Apple Music", Code::Disabled)]), "");
        assert_eq!(
            downs(&[net("Audius"), net("Audius")]),
            "Audius no contesta."
        );
        assert_eq!(
            downs(&[net("Audius"), net("MusicBrainz")]),
            "Audius y MusicBrainz no contestan."
        );
        assert_eq!(
            downs(&[net("Audius"), net("MusicBrainz"), net("ccMixter")]),
            "Audius y 2 más no contestan."
        );
    }

    #[test]
    fn one_silent_source_is_not_being_offline() {
        let mut found = Found {
            errors: vec![down("Audius", Code::Network)],
            ..Found::default()
        };
        assert!(!offline(&found, 6));
        assert!(offline(&found, 1));
        found.errors = ["a", "b", "c", "d"]
            .map(|who| down(who, Code::Timeout))
            .to_vec();
        assert!(offline(&found, 6));
        // Lo del disco no cuenta como conexión; lo demás, sí.
        let mut mine = track("A1");
        mine.source = Source::Local;
        found.songs = vec![Song::from(mine)];
        assert!(offline(&found, 6));
        found.songs.push(free("Luz", "Marea", "A1"));
        assert!(!offline(&found, 6));
        // Que alguien vaya con prisas no es estar sin conexión.
        found.songs.clear();
        found.errors = vec![down("a", Code::RateLimited); 6];
        assert!(!offline(&found, 6));
    }

    #[test]
    fn the_last_searches_are_few_and_without_links() {
        let mut asked = Vec::new();
        for text in [
            "",
            "l",
            "…",
            "https://open.spotify.com/track/1",
            " luna ",
            "Luna",
        ] {
            remember(&mut asked, text);
        }
        assert_eq!(asked, ["luna"]);
        // Escribir una palabra despacio, o borrarla, no deja sus trozos.
        for text in ["mar", "mare", "marea", "mare", "ma"] {
            remember(&mut asked, text);
        }
        assert_eq!(asked, ["marea", "luna"]);
        remember(&mut asked, "LUNA");
        assert_eq!(asked, ["LUNA", "marea"]);
        for n in 0..20 {
            remember(&mut asked, &format!("canción {n}"));
        }
        assert_eq!(asked.len(), ASKED);
        assert_eq!(asked[0], "canción 19");
    }

    #[test]
    fn playing_a_row_brings_the_ones_that_play() {
        let doubt = Song {
            doubt: true,
            ..free("C", "x", "C1")
        };
        let songs = [
            named("Fuera", "x"),
            free("A", "x", "A1"),
            doubt,
            free("B", "x", "B1"),
        ];
        let ids = |i| {
            let (tracks, at) = playable(&songs, i);
            let ids: Vec<String> = tracks.into_iter().map(|t| t.id).collect();
            (ids, at)
        };
        assert_eq!(ids(3), (vec!["A1".into(), "B1".into()], 1));
        // La dudosa entra si es la que se pulsó.
        assert_eq!(ids(2), (vec!["A1".into(), "C1".into(), "B1".into()], 1));
        assert_eq!(ids(1).1, 0);
    }

    #[test]
    fn lists_and_artists_say_whose_they_are() {
        let card = ListCard {
            source: Source::Local,
            id: "3".into(),
            name: "Para correr".into(),
            owner: String::new(),
            count: 24,
        };
        let item = list(&card);
        assert_eq!(
            (item.who.as_str(), item.note.as_str()),
            ("Tuya", "24 canciones")
        );
        let public = ListCard {
            source: Source::Audius,
            count: 0,
            ..card
        };
        assert_eq!(list(&public).who, "Audius");
        assert_eq!(list(&public).note, "");

        let who = ArtistCard {
            name: "Marea".into(),
            note: "banda de Neiva".into(),
            country: "CO".into(),
            ..ArtistCard::default()
        };
        assert_eq!(artist(&who).note, "Colombia · banda de Neiva");
        // En su página, los estilos; y si algo suyo suena aquí.
        let mut page = Artist {
            card: who,
            genres: ["electronic", "synth-pop", "Hip-Hop", "de más"]
                .map(str::to_owned)
                .to_vec(),
            top: vec![named("Luz", "Marea")],
            sites: vec![out(Service::Spotify, true)],
            ..Artist::default()
        };
        let item = artist_page(&page);
        assert_eq!(item.note, "Colombia · electrónica, synth-pop, hip-hop");
        assert_eq!((item.here.as_str(), item.spotify), ("", 2));
        page.top.push(free("Luz", "Marea", "A1"));
        assert_eq!(artist_page(&page).here, "Audius");
        assert!(holds(&page.top[1], &track("A1")) && !holds(&page.top[1], &track("B2")));
        assert_eq!(country("ZZ"), "");
        assert_eq!(news(0), "");
        assert_eq!(news(3), "3 novedades de artistas que escuchas");
    }
}
