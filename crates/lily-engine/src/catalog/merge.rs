//! Junta la misma canción de varios sitios en una sola fila, y pone las filas
//! en orden: lo que se buscaba, lo más oído y la original primero.

use std::collections::{HashMap, HashSet};

use lily_proto::{
    AlbumCard, AlbumKind, ArtistCard, Filters, Plays, Query, Site, Song, Source, Version,
};
use serde::{Deserialize, Serialize};

use super::{links, version};
use crate::sources::Hit;
use crate::text::{self, fold};

/// Versiones de una misma canción que se enseñan sin pedirlas.
const VERSIONS: usize = 6;
/// Oídas de una canción que todo el mundo conoce.
const FAMOUS: u64 = 50_000;
/// De cada tantas filas, una al menos suena aquí, si la hay.
const EVERY: usize = 4;

/// Una canción encontrada, con lo que hace falta para compararla y ordenarla.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    // Si se lee de la caché, hay que llamar a [`Row::ready`].
    pub song: Song,
    /// Veces que se oyó, según ListenBrainz.
    #[serde(skip_serializing_if = "zero")]
    pub listens: u64,
    /// Veces que se oyó en la fuente libre donde está.
    #[serde(skip_serializing_if = "zero")]
    pub plays: u64,
    /// Puesto en el buscador de Apple, desde 1.
    pub rank: u32,
    /// El primer artista, solo.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lead: String,
    pub kind: AlbumKind,
    /// Más géneros, para el filtro.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// La puso su autor, o alguien lo revisa.
    pub sure: bool,
    /// Lo de aquí abajo sale de lo de arriba: ver [`Row::ready`].
    #[serde(skip)]
    pub name: String,
    #[serde(skip)]
    pub short: String,
    #[serde(skip)]
    pub by: String,
    #[serde(skip)]
    pub tag: String,
    #[serde(skip)]
    pub lengths: Vec<u64>,
}

fn zero(n: &u64) -> bool {
    *n == 0
}

/// En qué disco se dice que está una canción, si está en varios.
pub fn place(kind: AlbumKind) -> u8 {
    match kind {
        AlbumKind::Album => 0,
        AlbumKind::Ep => 1,
        AlbumKind::Single => 2,
        AlbumKind::Soundtrack => 3,
        AlbumKind::Compilation => 5,
        _ => 6,
    }
}

impl From<Hit> for Row {
    fn from(hit: Hit) -> Self {
        let version = hit.version.unwrap_or_default();
        let mut song = Song::from(hit.track);
        if let Some(Site::Here { rights, .. }) = song.sites.first_mut() {
            *rights = hit.rights;
        }
        song.isrc = hit.isrc;
        song.year = hit.year;
        song.bpm = hit.bpm;
        song.language = hit.language;
        song.version = version;
        Self {
            song,
            plays: hit.plays,
            sure: hit.sure,
            ..Self::default()
        }
        .ready()
    }
}

/// Una canción que manda la app, para completarla.
impl From<Song> for Row {
    fn from(song: Song) -> Self {
        Self {
            sure: !song.doubt,
            song,
            ..Self::default()
        }
        .ready()
    }
}

impl Row {
    /// Prepara lo que se usa para comparar. Una versión que ya diga la fuente
    /// manda sobre lo que parezca por el título.
    pub fn ready(mut self) -> Self {
        let song = &mut self.song;
        let read = version::read(&song.title, &song.artist, &song.note);
        let vague = matches!(song.version, Version::Original | Version::Other);
        if vague && read.version != Version::Original {
            song.version = read.version;
        }
        (self.name, self.short, self.tag) = (read.name, read.short, read.tag);
        self.by = text::artist(&song.artist);
        self.lengths = Vec::from_iter((song.dur_ms > 0).then_some(song.dur_ms));
        self
    }

    /// Las que se leen de la caché vienen sin preparar.
    fn prepared(self) -> Self {
        if self.name.is_empty() {
            self.ready()
        } else {
            self
        }
    }

    /// Está en un catálogo comercial.
    pub fn sold(&self) -> bool {
        self.rank > 0 || self.song.id.len() == 36
    }

    fn local(&self) -> bool {
        self.song.track().is_some_and(|t| t.source == Source::Local)
    }

    fn near(&self, other: &Self, ms: u64) -> bool {
        let mut pairs = self
            .lengths
            .iter()
            .flat_map(|a| other.lengths.iter().map(move |b| a.abs_diff(*b)));
        pairs.any(|far| far <= ms)
    }

    /// Cuánto se conoce, de 0 a 1. Cada servicio tiene su público, y cuentan
    /// los dos; lo que falta en uno se supone por el otro, a la baja.
    pub fn fame(&self) -> f32 {
        let part = |n: u64| super::heard(n, 2e6);
        let known = part(self.listens).max(part(self.plays) * 0.5);
        let apple = match self.rank {
            0 => 0.,
            rank => 1. / (0.92 + 0.08 * rank as f32),
        };
        0.45 * known.max(0.6 * apple) + 0.55 * apple.max(0.6 * known)
    }

    /// Si se llama así, con o sin lo que lleva entre paréntesis.
    pub fn named(&self, name: &str) -> bool {
        self.name == name || self.short == name
    }

    /// Si es la misma grabación que `other`.
    pub fn alike(&self, other: &Self) -> bool {
        let (a, b) = (&self.song, &other.song);
        if !a.id.is_empty() && a.id == b.id {
            return true;
        }
        let both = (self.sold(), other.sold());
        // De quien sube sin verificar no vale ni el título ni el código.
        if !(self.sure || both.0) || !(other.sure || both.1) {
            return false;
        }
        if a.version != b.version {
            return false;
        }
        if !a.isrc.is_empty() && a.isrc == b.isrc {
            return true;
        }
        if self.by != other.by || self.by.is_empty() {
            return false;
        }
        // «Sunflower» y «Sunflower (Spider-Man: Into the Spider-Verse)».
        let nearly = self.named(&other.name) || other.named(&self.name);
        let same = nearly && a.version == Version::Original && self.near(other, 3_000);
        if self.name != other.name && !same {
            return false;
        }
        if a.version != Version::Original && self.tag != other.tag {
            return false;
        }
        match both {
            // La misma en dos discos, o remasterizada: una sola fila.
            (true, true) => a.version == Version::Original || self.near(other, 5_000),
            _ if self.local() || other.local() => {
                self.near(other, 7_000) || self.lengths.is_empty() || other.lengths.is_empty()
            }
            _ => self.near(other, 3_000),
        }
    }

    /// Se queda con lo mejor de las dos.
    pub fn join(&mut self, mut other: Self) {
        let better = |r: &Self| (r.sold(), !r.song.id.is_empty(), r.listens);
        if better(&other) > better(self) {
            std::mem::swap(self, &mut other);
        }
        let (a, b) = (&mut self.song, other.song);
        // El disco va entero, con su carátula: el suyo antes que un
        // recopilatorio.
        let first = a.album_id.is_empty() || place(other.kind) < place(self.kind);
        if first && !b.album_id.is_empty() {
            (a.album, a.album_id, self.kind) = (b.album.clone(), b.album_id, other.kind);
            if !b.art.is_empty() {
                a.art.clone_from(&b.art);
            }
        }
        for (mine, new) in [
            (&mut a.album, b.album),
            (&mut a.isrc, b.isrc),
            (&mut a.genre, b.genre),
            (&mut a.language, b.language),
            (&mut a.note, b.note),
        ] {
            if mine.is_empty() {
                *mine = new;
            }
        }
        if a.id.is_empty() {
            a.id = b.id;
        }
        if a.artist_id.is_empty() {
            (a.artist_id, self.lead) = (b.artist_id, other.lead);
        }
        if a.art.is_empty() {
            a.art = b.art;
        }
        // El año en que salió, no el del recopilatorio.
        a.year = match (a.year, b.year) {
            (0, year) | (year, 0) => year,
            (x, y) => x.min(y),
        };
        a.bpm = if a.bpm == 0 { b.bpm } else { a.bpm };
        a.dur_ms = if a.dur_ms == 0 { b.dur_ms } else { a.dur_ms };
        for site in b.sites {
            links::add(&mut a.sites, site);
        }
        a.plays = a.plays();
        self.listens = self.listens.max(other.listens);
        self.plays = self.plays.max(other.plays);
        self.rank = match (self.rank, other.rank) {
            (0, rank) | (rank, 0) => rank,
            (x, y) => x.min(y),
        };
        self.sure |= other.sure;
        for tag in other.tags {
            if !self.tags.contains(&tag) {
                self.tags.push(tag);
            }
        }
        self.lengths.extend(other.lengths);
        self.lengths.sort_unstable();
        self.lengths.dedup();
    }
}

/// Una fila por canción.
pub fn merge(rows: Vec<Row>) -> Vec<Row> {
    let mut rows: Vec<Row> = rows.into_iter().map(Row::prepared).collect();
    // Primero lo que se sabe seguro qué es: lo demás se le une.
    rows.sort_by_key(|r| (r.song.id.is_empty(), !r.sold()));
    let mut all: Vec<Row> = Vec::with_capacity(rows.len());
    for row in rows {
        match all.iter_mut().find(|r| r.alike(&row)) {
            Some(same) => same.join(row),
            None => all.push(row),
        }
    }
    // «Tema live» solo es un directo si también existe «Tema».
    let names: HashSet<(String, String)> = all
        .iter()
        .filter(|r| r.song.version == Version::Original)
        .map(|r| (r.name.clone(), r.by.clone()))
        .collect();
    for row in &mut all {
        if let Some(head) = row.name.strip_suffix(" live")
            && row.song.version == Version::Original
            && names.contains(&(head.to_owned(), row.by.clone()))
        {
            (row.name, row.tag) = (head.to_owned(), "live".into());
            row.short.clone_from(&row.name);
            row.song.version = Version::Live;
        }
    }
    doubt(&mut all);
    all
}

/// Une a cada canción las que son la misma, sin añadir ni quitar ninguna.
pub fn attach(rows: &mut [Row], more: Vec<Row>) {
    for row in rows.iter_mut() {
        *row = std::mem::take(row).prepared();
    }
    for other in more {
        if let Some(row) = rows.iter_mut().find(|r| r.alike(&other)) {
            row.join(other);
        }
    }
}

/// Una canción de un catálogo comercial, para comparar las demás con ella.
struct Known {
    name: String,
    short: String,
    by: String,
    artist: String,
    artist_id: String,
    famous: bool,
    listens: u64,
    year: u16,
    lengths: Vec<u64>,
}

impl Known {
    /// Si la canta otro. Quien solo cambió de nombre sigue siendo el mismo.
    fn other(&self, row: &Row) -> bool {
        let same = !self.artist_id.is_empty() && self.artist_id == row.song.artist_id;
        !(same
            || self.by == row.by
            || text::contains(&fold(&row.song.artist), &self.by)
            || text::contains(&self.artist, &row.by))
    }

    /// Si `row` es esta canción cantada por otro. Si hay duda, no lo es: dos
    /// canciones distintas se pueden llamar igual.
    fn covered(&self, row: &Row) -> bool {
        let (name, by) = (&self.name, &self.by);
        if row.by.is_empty() {
            return false;
        }
        // «Radiohead - Karma Police», «Karma Police (Radiohead)».
        if row.name == format!("{by} {name}") || row.name == format!("{name} {by}") {
            return self.other(row);
        }
        let named = row.named(name) || row.named(&self.short);
        // «Sunflower - Post Malone for Babies», «Yellow (Coldplay vs. Queen)».
        let quoted = self.short.len() >= 5 && text::contains(&row.name, &self.short) && {
            let rest = row.name.replacen(&self.short, "", 1);
            by.len() >= 5 && text::contains(&rest, by) || text::contains(&rest, "vs")
        };
        if !(named || quoted) || !self.famous || !self.other(row) {
            return false;
        }
        if quoted {
            return true;
        }
        // «VSQ Performs Radiohead», «Metal Covers».
        let album = fold(&row.song.album);
        let says = [
            "cover",
            "covers",
            "covered",
            "tribute",
            "tributo",
            "karaoke",
            "renditions",
        ];
        if by.len() >= 4 && text::contains(&album, by)
            || album.split(' ').any(|w| says.contains(&w))
        {
            return true;
        }
        if !row.sold() {
            return rare(&row.name) || row.name.split(' ').count() >= 3;
        }
        rare(&row.name)
            && self.year > 0
            && self.year <= row.song.year
            && self.listens >= FAMOUS.max(20 * row.listens)
    }
}

/// Un nombre que dos canciones distintas no suelen compartir.
fn rare(name: &str) -> bool {
    name.contains(' ') && name.chars().filter(|c| *c != ' ').count() >= 11
}

/// Señala las versiones que nadie dice que lo son, y lo que subió alguien sin
/// verificar con el nombre de una canción o de un artista conocido: puede no
/// ser lo que dice, o no tener permiso.
fn doubt(all: &mut [Row]) {
    let known: Vec<Known> = all
        .iter()
        .filter(|r| r.sold() && !r.name.is_empty() && !r.by.is_empty())
        .map(|r| Known {
            name: r.name.clone(),
            short: r.short.clone(),
            by: r.by.clone(),
            artist: fold(&r.song.artist),
            artist_id: r.song.artist_id.clone(),
            famous: r.listens >= FAMOUS || (1..=10).contains(&r.rank),
            listens: r.listens,
            year: r.song.year,
            lengths: r.lengths.clone(),
        })
        .collect();
    for row in all {
        if row.sold() || row.sure {
            let original = row.song.version == Version::Original;
            if original && known.iter().any(|k| k.covered(row)) {
                let mixed = text::contains(&row.name, "vs");
                row.song.version = if mixed {
                    Version::Remix
                } else {
                    Version::Cover
                };
            }
            continue;
        }
        // «Hello» se llaman muchas; «Despacito» o «Karma Police», no.
        let long = |name: &str| name.contains(' ') || name.chars().count() >= 8;
        let title = fold(&row.song.title);
        let head = row
            .song
            .title
            .split_once(" - ")
            .map(|(a, _)| text::artist(a));
        row.song.doubt = known.iter().any(|k| {
            let theirs = row.by == k.by;
            // Y si dura lo mismo, será la misma.
            let same = |a: &u64| row.lengths.iter().any(|b| a.abs_diff(*b) <= 3_000);
            let same = k.lengths.iter().any(same);
            // Con lo que lleve entre paréntesis, o sin ello.
            let named = [&row.name, &row.short].into_iter().any(|name| {
                (*name == k.name || *name == k.short)
                    && (theirs || k.famous && (same || long(name)))
            });
            named
                || theirs && k.famous
                || text::contains(&title, &k.short) && text::contains(&title, &k.by)
                || head.as_ref().is_some_and(|h| *h == k.by && *h != row.by)
        });
    }
}

/// Lo que se busca, listo para comparar.
pub struct Ask {
    pub query: Query,
    /// Lo escrito, con [`fold`].
    pub text: String,
    words: Vec<String>,
    version: Option<Version>,
}

impl Ask {
    pub fn new(mut query: Query) -> Self {
        query.text = lily_proto::plain(&query.text, 300);
        query.limit = query.limit.clamp(1, 50);
        query.page = query.page.min(50);
        let text = lily_proto::plain(&fold(&query.text), 200);
        Self {
            words: text
                .split(' ')
                .filter(|w| !w.is_empty())
                .map(Into::into)
                .collect(),
            version: version::asked(&text),
            text,
            query,
        }
    }

    /// Cuánto se parece un texto a lo escrito, de 0 a 1. `more` vale algo
    /// menos: es el álbum, o la etiqueta de una versión.
    fn like(&self, text: &str, more: &str) -> f32 {
        let (text, more): (Vec<&str>, Vec<&str>) =
            (text.split(' ').collect(), more.split(' ').collect());
        let (mut sum, mut all) = (0., 0.);
        for (i, word) in self.words.iter().enumerate() {
            // «de», «la» o «of» dicen poco.
            let weight = if word.chars().count() <= 2 && self.words.len() > 1 {
                0.3
            } else {
                1.
            };
            let last = i + 1 == self.words.len();
            let found = if text.contains(&word.as_str()) {
                1.
            } else if last && text.iter().any(|w| w.starts_with(word.as_str())) {
                0.95
            } else if text.iter().any(|w| typo(w, word)) {
                0.8
            } else if more.contains(&word.as_str()) {
                0.6
            } else {
                0.
            };
            sum += weight * found;
            all += weight;
        }
        if all > 0. { sum / all } else { 0. }
    }

    /// Si lo escrito está seguido: «karma pol» es «Karma Police», no
    /// «Polaris» de «Karma Karuna».
    fn phrase(&self, title: &str, artist: &str) -> bool {
        let after = format!(" {}", self.text);
        [format!("{title} {artist}"), format!("{artist} {title}")]
            .iter()
            .any(|t| t.starts_with(&self.text) || t.contains(&after))
    }

    /// Lo comercial es mucho y muy conocido: si no se intercala, lo que suena
    /// aquí queda al fondo. No se adelanta a su original.
    fn mix(&self, rows: &mut [Row]) {
        let here = |r: &Row| r.song.plays() == Plays::Full && !r.song.doubt;
        let near = |r: &Row| {
            let (title, artist) = (fold(&r.song.title), fold(&r.song.artist));
            // «Smashing Pumpkins» se llama «The Smashing Pumpkins».
            self.phrase(&title, &artist)
                || self.phrase(&title, &r.by)
                || self.like(&title, "") >= 0.9
        };
        let mut at = EVERY - 1;
        while at < rows.len() {
            if !rows[at + 1 - EVERY..=at].iter().any(here) {
                let later = |r: &Row| {
                    let mut rest = rows[at..].iter();
                    r.song.version != Version::Original
                        && rest.any(|o| {
                            let same = o.short == r.short && o.by == r.by;
                            same && o.song.version == Version::Original
                        })
                };
                let next = rows[at..]
                    .iter()
                    .position(|r| here(r) && near(r) && !later(r));
                let Some(next) = next else { return };
                rows[at..=at + next].rotate_right(1);
            }
            at += EVERY;
        }
    }

    fn score(&self, row: &Row) -> f32 {
        let song = &row.song;
        let (title, artist) = (fold(&song.title), fold(&song.artist));
        let whole = format!("{title} {artist}");
        let text = self.like(&whole, &format!("{} {}", fold(&song.album), row.tag));
        // Lo que Apple pone arriba vale aunque no lo diga el título.
        let trusted = (1..=10).contains(&row.rank);
        if text < 0.5 && !trusted {
            return f32::MIN;
        }
        let mut score = text;
        if row.named(&self.text) || title == self.text {
            score += 0.25;
        } else if title.starts_with(&self.text) {
            score += 0.1;
        }
        if self.phrase(&title, &artist) {
            score += 0.1;
        }
        let by = row.by.as_str();
        let whole = |name: &String| {
            self.text == format!("{name} {by}") || self.text == format!("{by} {name}")
        };
        if whole(&row.name) || whole(&row.short) {
            score += 0.25;
        }
        if by == self.text || artist == self.text {
            score += 0.1;
        }
        score += 0.6 * row.fame();
        // Entre parecidas, la que se puede oír aquí.
        if song.plays() == Plays::Full {
            score += 0.05;
        }
        if row.local() {
            score += 0.15;
        }
        if song.version != Version::Original
            && self.query.original_first
            && self.version != Some(song.version)
        {
            score -= 0.3;
        }
        if song.doubt {
            score -= 10.;
        }
        score
    }

    /// Las filas que valen, de mejor a peor, y cuántas no traían el dato de un
    /// filtro.
    pub fn sort(&self, rows: Vec<Row>) -> (Vec<Row>, u32) {
        let mut unknown = 0;
        let mut list: Vec<(f32, Row)> = Vec::with_capacity(rows.len());
        for row in rows {
            let score = self.score(&row);
            if score == f32::MIN {
                continue;
            }
            match passes(&self.query.filters, &row) {
                Some(true) => list.push((score, row)),
                Some(false) => {}
                None => unknown += 1,
            }
        }
        // La original nunca va detrás de una versión suya.
        if self.query.original_first && self.version.is_none() {
            let mut best: HashMap<(String, String), f32> = HashMap::new();
            for (score, row) in &list {
                if row.song.version != Version::Original {
                    let top = best
                        .entry((row.short.clone(), row.by.clone()))
                        .or_insert(f32::MIN);
                    *top = top.max(*score);
                }
            }
            for (score, row) in &mut list {
                let original = row.song.version == Version::Original && !row.song.doubt;
                if original && let Some(top) = best.get(&(row.short.clone(), row.by.clone())) {
                    *score = score.max(*top + 0.001);
                }
            }
        }
        list.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut versions: HashMap<(String, String), usize> = HashMap::new();
        list.retain(|(_, row)| {
            if row.song.version == Version::Original || self.version.is_some() {
                return true;
            }
            // Las que suenan aquí no se quitan: son pocas y es lo que hay.
            let count = versions
                .entry((row.short.clone(), row.by.clone()))
                .or_default();
            *count += 1;
            *count <= VERSIONS || row.song.plays() == Plays::Full
        });
        let mut rows: Vec<Row> = list.into_iter().map(|(_, row)| row).collect();
        self.mix(&mut rows);
        (rows, unknown)
    }

    /// Los artistas de las primeras filas; primero, el que se busca.
    pub fn artists(&self, rows: &[Row]) -> Vec<ArtistCard> {
        let mut cards: Vec<(f32, ArtistCard)> = Vec::new();
        for (i, row) in rows.iter().take(40).enumerate() {
            let id = &row.song.artist_id;
            if id.is_empty() || cards.iter().any(|(_, c)| c.id == *id) {
                continue;
            }
            let name = if row.lead.is_empty() {
                &row.song.artist
            } else {
                &row.lead
            };
            let folded = fold(name);
            let like = self.like(&folded, "");
            // El de las primeras canciones, o uno que se llame así.
            if i >= 8 && like < 0.9 {
                continue;
            }
            let exact = if folded == self.text { 1. } else { 0. };
            let card = ArtistCard {
                id: id.clone(),
                name: name.clone(),
                art: row.song.art.clone(),
                ..ArtistCard::default()
            };
            cards.push((exact + like - i as f32 * 0.05, card));
        }
        cards.sort_by(|a, b| b.0.total_cmp(&a.0));
        cards.into_iter().map(|(_, c)| c).take(6).collect()
    }

    /// Los álbumes de las primeras filas.
    pub fn albums(&self, rows: &[Row]) -> Vec<AlbumCard> {
        let mut cards: Vec<(f32, AlbumCard)> = Vec::new();
        for (i, row) in rows.iter().take(30).enumerate() {
            let song = &row.song;
            if song.album_id.is_empty() || cards.iter().any(|(_, c)| c.id == song.album_id) {
                continue;
            }
            let title = fold(&song.album);
            let exact = if title == self.text { 1. } else { 0. };
            // El de la primera canción vale tanto como uno que se llame así.
            let like = if i == 0 { 1. } else { self.like(&title, "") };
            let card = AlbumCard {
                id: song.album_id.clone(),
                title: song.album.clone(),
                artist: song.artist.clone(),
                artist_id: song.artist_id.clone(),
                kind: row.kind,
                art: song.art.clone(),
                ..AlbumCard::default()
            };
            cards.push((exact + like - i as f32 * 0.05, card));
        }
        cards.sort_by(|a, b| b.0.total_cmp(&a.0));
        cards.into_iter().map(|(_, c)| c).take(6).collect()
    }

    /// Cuánto se parece un nombre a lo escrito, para artistas y álbumes.
    pub fn named(&self, name: &str, by: &str) -> f32 {
        let (name, by) = (fold(name), fold(by));
        // Quien escribe «radiohead» quiere los suyos.
        let exact = if name == self.text || by == self.text {
            0.5
        } else {
            0.
        };
        self.like(&format!("{name} {by}"), "") + exact
    }
}

/// Una letra de más, de menos o cambiada, en palabras largas.
fn typo(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().min(b.len()) < 4 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[start..], &b[start..]);
    let end = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let left = (a.len() - end.min(a.len()), b.len() - end.min(b.len()));
    // Dos letras cambiadas de sitio también es una sola errata.
    left.0.max(left.1) <= 1 || left == (2, 2) && a[0] == b[1] && a[1] == b[0]
}

/// Si pasa los filtros; `None` si no trae el dato de alguno.
fn passes(f: &Filters, row: &Row) -> Option<bool> {
    let song = &row.song;
    let mut unknown = false;
    let mut fits = |on: bool, known: bool, good: bool| {
        unknown |= on && !known;
        !on || !known || good
    };
    let range = |from: u64, to: u64, n: u64| n >= from && (to == 0 || n <= to);
    let genre = fold(&f.genre);
    let near = |g: &String| {
        let g = fold(g);
        text::contains(&g, &genre) || text::contains(&genre, &g)
    };
    let good = fits(f.full, true, song.plays() == Plays::Full)
        & fits(
            f.year_from > 0 || f.year_to > 0,
            song.year > 0,
            range(f.year_from.into(), f.year_to.into(), song.year.into()),
        )
        & fits(
            f.dur_from_ms > 0 || f.dur_to_ms > 0,
            song.dur_ms > 0,
            range(f.dur_from_ms, f.dur_to_ms, song.dur_ms),
        )
        & fits(
            f.bpm_from > 0 || f.bpm_to > 0,
            song.bpm > 0,
            range(f.bpm_from.into(), f.bpm_to.into(), song.bpm.into()),
        )
        & fits(
            !f.language.is_empty(),
            !song.language.is_empty(),
            song.language == f.language.to_ascii_lowercase(),
        )
        & fits(
            !genre.is_empty(),
            !song.genre.is_empty() || !row.tags.is_empty(),
            row.tags.iter().chain([&song.genre]).any(near),
        );
    if !good {
        return Some(false);
    }
    (!unknown).then_some(true)
}

#[cfg(test)]
mod tests {
    use lily_proto::{Rights, Service, Track};

    use super::*;

    fn id(n: u32) -> String {
        format!("{n:08x}-0000-4000-8000-000000000000")
    }

    /// Una canción de un catálogo comercial.
    fn sold(n: u32, title: &str, artist: &str, seconds: u64, listens: u64) -> Row {
        Row {
            song: Song {
                id: id(n),
                title: title.into(),
                artist: artist.into(),
                artist_id: id(9_000 + artist.len() as u32),
                dur_ms: seconds * 1000,
                ..Song::default()
            },
            listens,
            ..Row::default()
        }
        .ready()
    }

    /// Una de una fuente libre.
    fn free(source: Source, title: &str, artist: &str, seconds: u64, sure: bool) -> Row {
        let track = Track {
            source,
            id: format!("{}{}", title.len(), artist.len()),
            title: title.into(),
            artist: artist.into(),
            dur_ms: seconds * 1000,
            ..crate::db::tests::song("x", "", "")
        };
        Row::from(Hit {
            sure,
            rights: Rights {
                by: artist.into(),
                ..Rights::default()
            },
            ..Hit::from(track)
        })
    }

    fn sorted(query: &str, rows: Vec<Row>) -> Vec<Row> {
        let query = Query {
            text: query.into(),
            ..Query::default()
        };
        Ask::new(query).sort(merge(rows)).0
    }

    fn titles(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.song.title.as_str()).collect()
    }

    #[test]
    fn one_row_for_each_song() {
        let mut apple = sold(0, "Karma Police (Remastered)", "Radiohead", 264, 0);
        apple.song.id.clear();
        apple.rank = 1;
        links::add(
            &mut apple.song.sites,
            links::site("https://music.apple.com/us/song/1109731797").unwrap(),
        );
        let rows = merge(vec![
            free(Source::Audius, "Karma Police", "Radiohead", 262, true),
            sold(1, "Karma Police", "Radiohead", 262, 900_000),
            sold(2, "Karma Police", "Radiohead", 257, 10),
            sold(3, "Karma Police (Live at X)", "Radiohead", 262, 500),
            sold(4, "Karma Police", "Easy Star All-Stars", 262, 700),
            free(Source::Local, "Karma police", "RADIOHEAD", 268, true),
            apple,
        ]);
        assert_eq!(rows.len(), 3, "{:?}", titles(&rows));
        let song = &rows[0].song;
        // Manda la más oída, y suena desde el disco o desde donde sea.
        assert_eq!(
            (song.id.clone(), song.title.as_str()),
            (id(1), "Karma Police")
        );
        assert_eq!(song.plays, Plays::Full);
        assert_eq!(song.link(Service::AppleMusic).map(|l| l.1), Some(true));
        assert_eq!((rows[0].listens, rows[0].rank), (900_000, 1));
        let here = song.sites.iter().filter(|s| matches!(s, Site::Here { .. }));
        assert_eq!(here.count(), 2);
    }

    #[test]
    fn a_title_that_goes_on_in_brackets_is_the_same_song() {
        let long = "Sunflower (Spider-Man: Into the Spider-Verse)";
        let mut apple = sold(0, long, "Post Malone & Swae Lee", 158, 0);
        apple.song.id.clear();
        apple.rank = 1;
        let rows = sorted(
            "sunflower post malone",
            vec![
                sold(1, "Sunflower", "Post Malone", 158, 900_000),
                sold(
                    2,
                    "Sunflower (Spider-Man) (Remix)",
                    "Post Malone",
                    158,
                    950_000,
                ),
                apple,
            ],
        );
        assert_eq!(rows.len(), 2, "{:?}", titles(&rows));
        assert_eq!((rows[0].listens, rows[0].rank), (900_000, 1));
        // Si no duran lo mismo, o las dos dicen algo, son dos.
        for (one, seconds, other) in [
            ("Hurt", 373, "Hurt (Quiet)"),
            ("Tema (Uno)", 305, "Tema (Dos)"),
        ] {
            let rows = merge(vec![
                sold(1, one, "Ana", seconds, 9),
                sold(2, other, "Ana", 305, 5),
            ]);
            assert_eq!(rows.len(), 2, "{one}");
        }
        // Con el nombre corto también se puede hacer pasar por ella.
        let rows = merge(vec![
            sold(1, "MALAMENTE (Cap.1: Augurio)", "ROSALÍA", 150, 900_000),
            free(Source::Audius, "Malamente", "Juan", 150, false),
        ]);
        assert!(rows[1].song.doubt);
    }

    #[test]
    fn what_the_title_says_beats_a_vague_disc() {
        // Solo está en un disco de mezclas, pero el título dice qué es.
        let mut row = sold(1, "X Equis (Fulano Remix)", "Ana", 96, 9);
        row.song.version = Version::Other;
        assert_eq!(row.ready().song.version, Version::Remix);
        let mut row = sold(1, "X Equis", "Ana", 96, 9);
        row.song.version = Version::Other;
        assert_eq!(row.ready().song.version, Version::Other);
    }

    #[test]
    fn a_remix_never_passes_for_the_original() {
        // Del original solo hay enlace; suena entero un remix con permiso.
        let rows = sorted(
            "karma police",
            vec![
                free(
                    Source::Audius,
                    "Karma Police (X Remix)",
                    "Radiohead",
                    262,
                    true,
                ),
                sold(1, "Karma Police", "Radiohead", 262, 5),
            ],
        );
        assert_eq!(titles(&rows), ["Karma Police", "Karma Police (X Remix)"]);
        assert_eq!(rows[0].song.plays(), Plays::Link);
        assert_eq!(
            (rows[1].song.version, rows[1].song.plays()),
            (Version::Remix, Plays::Full)
        );
    }

    #[test]
    fn what_a_stranger_uploads_is_doubted() {
        let rows = sorted(
            "despacito luis fonsi",
            vec![
                sold(
                    1,
                    "Despacito",
                    "Luis Fonsi feat. Daddy Yankee",
                    229,
                    800_000,
                ),
                free(Source::Audius, "Despacito", "Luis Fonsi", 229, false),
                free(
                    Source::Audius,
                    "01. Luis Fonsi, Daddy Yankee - Despacito ft. Justin Bieber",
                    "fghj",
                    229,
                    false,
                ),
                free(Source::Funkwhale, "Despacito al sol", "Nube", 100, false),
            ],
        );
        // De una palabra: si es común, solo cuando dura lo mismo.
        let hellos = merge(vec![
            sold(1, "Hello", "Adele", 295, 800_000),
            free(Source::Audius, "HELLO", "Uno", 185, false),
            free(Source::Audius, "hello", "Copión", 294, false),
            sold(2, "Despacito", "Luis Fonsi", 229, 800_000),
            free(Source::Audius, "despacito", "Chris", 210, false),
            free(Source::Audius, "Hello (la mía)", "Dos", 100, false),
            free(
                Source::Audius,
                "Despacito (Audio)(MP3_70K)",
                "Jorge",
                90,
                false,
            ),
        ]);
        let doubts: Vec<&str> = hellos
            .iter()
            .filter(|r| r.song.doubt)
            .map(|r| r.song.artist.as_str())
            .collect();
        assert_eq!(doubts, ["Copión", "Chris", "Jorge"]);
        assert_eq!(rows[0].song.plays(), Plays::Link);
        let doubts: Vec<bool> = rows.iter().map(|r| r.song.doubt).collect();
        // La que solo se parece va antes que las dudosas.
        assert_eq!(doubts.iter().filter(|d| **d).count(), 2);
        assert!(doubts[doubts.len() - 1] && !doubts[0]);
        // Quien sí es de fiar canta una de otro: es una versión, no la original.
        let rows = merge(vec![
            sold(1, "Shape of You", "Ed Sheeran", 233, 900_000),
            free(Source::Audius, "Shape of You", "Ana", 200, true),
        ]);
        assert_eq!(rows[1].song.version, Version::Cover);
        assert!(!rows[1].song.doubt);
    }

    #[test]
    fn covers_nobody_labels_are_told_apart() {
        let dated = |mut row: Row, year: u16, album: &str| {
            (row.song.year, row.song.album) = (year, album.into());
            row
        };
        let rows = merge(vec![
            dated(
                sold(1, "Karma Police", "Radiohead", 262, 3_900_000),
                1997,
                "OK Computer",
            ),
            // Más nueva y mucho menos oída.
            dated(
                sold(2, "Karma Police", "Pierce the Veil", 268, 90_000),
                2024,
                "Karma Police",
            ),
            dated(
                sold(3, "Radiohead - Karma Police", "Hoses", 200, 1_600),
                2005,
                "SA",
            ),
            dated(
                sold(4, "Karma Police (Radiohead)", "Aeseaes", 200, 12),
                0,
                "",
            ),
            // El mismo, con otro nombre.
            dated(
                sold(5, "Karma Police", "On a Friday & Radiohead", 262, 3),
                2001,
                "Demos",
            ),
            // Sin fecha no se sabe cuál fue antes.
            dated(sold(6, "Karma Police", "Los Raros", 262, 3), 0, "Raros"),
            dated(
                sold(7, "Karma Police", "Un Cuarteto", 262, 3),
                0,
                "Un Cuarteto Performs Radiohead",
            ),
        ]);
        let covers = |rows: &[Row]| -> Vec<String> {
            let covers = rows.iter().filter(|r| r.song.version == Version::Cover);
            covers.map(|r| r.song.artist.clone()).collect()
        };
        assert_eq!(
            covers(&rows),
            ["Pierce the Veil", "Hoses", "Aeseaes", "Un Cuarteto"]
        );
        // El título dice de quién es; con quién se canta es otra cosa.
        let rows = merge(vec![
            sold(1, "Sunflower", "Post Malone & Swae Lee", 158, 900_000),
            sold(2, "Sunflower - Post Malone for Babies", "Nanas", 158, 9),
            sold(3, "Sunflower (Post Malone vs. Rihanna)", "Mezclas", 136, 9),
            sold(4, "Sunflower (feat. Post Malone)", "Nadie", 200, 9),
            sold(5, "Fly vs Sunflower", "Dos", 200, 9),
        ]);
        let versions: Vec<Version> = rows.iter().map(|r| r.song.version).collect();
        use Version::*;
        assert_eq!(versions, [Original, Cover, Remix, Original, Remix]);
        // Un grupo que se llama como la canción no dice nada de las demás.
        let rows = merge(vec![
            sold(1, "Für Elise", "Für Elise", 143, 900_000),
            sold(2, "Für Elise", "Lola", 208, 9),
        ]);
        assert_eq!(rows[1].song.version, Original);
        // «Hello» o «Love Story» se llaman muchas: solo si el disco lo dice.
        let rows = merge(vec![
            dated(
                sold(1, "Love Story", "Taylor Swift", 235, 3_000_000),
                2008,
                "Fearless",
            ),
            dated(
                sold(2, "Love Story", "Indila", 317, 60_000),
                2014,
                "Mini World",
            ),
            dated(
                sold(3, "Love Story", "Leo", 200, 60),
                2018,
                "Metal Covers, Vol. 3",
            ),
        ]);
        assert_eq!(covers(&rows), ["Leo"]);
        // Una más oída que la de antes no es la copia, tampoco la de antes.
        let rows = merge(vec![
            dated(
                sold(
                    1,
                    "I Will Always Love You",
                    "Whitney Houston",
                    271,
                    2_000_000,
                ),
                1992,
                "The Bodyguard",
            ),
            dated(
                sold(2, "I Will Always Love You", "Dolly Parton", 180, 60_000),
                1974,
                "Jolene",
            ),
        ]);
        assert!(covers(&rows).is_empty());
        // Dos poco oídas con el mismo nombre: no se sabe.
        let rows = merge(vec![
            dated(
                sold(1, "La canción del pirata", "37 Hostias", 233, 900),
                1997,
                "De strepitus",
            ),
            dated(
                sold(2, "La canción del pirata", "Tierra Santa", 408, 0),
                2004,
                "Esencia",
            ),
        ]);
        assert!(covers(&rows).is_empty());
    }

    #[test]
    fn what_plays_here_is_not_left_at_the_bottom() {
        let mut rows: Vec<Row> = (0..12)
            .map(|i| {
                sold(
                    i,
                    "Lofi Beats",
                    &format!("Sello {i}"),
                    120,
                    90_000 - i as u64,
                )
            })
            .collect();
        rows.push(free(
            Source::Audius,
            "Lofi beats to study",
            "Ana",
            100,
            true,
        ));
        rows.push(free(Source::Ccmixter, "Late lofi beats", "Eva", 100, true));
        // Ni la dudosa ni la que solo coincide a trozos.
        rows.push(free(Source::Audius, "Lofi Beats", "Sello 1", 120, false));
        rows.push(free(Source::Audius, "Beats", "Lofi Leo", 100, true));
        let rows = sorted("lofi beats", rows);
        let here: Vec<usize> = (0..rows.len())
            .filter(|i| rows[*i].song.plays() == Plays::Full)
            .collect();
        assert_eq!(here, [3, 7, 14, 15], "{:?}", titles(&rows));
        assert!(rows[15].song.doubt);
        // Aunque no se escriba el «The».
        let mut rows: Vec<Row> = (0..9)
            .map(|i| sold(i, "Disarm", &format!("The Uno {i}"), 120, 900_000))
            .collect();
        rows.push(free(Source::Archive, "Disarm", "The Uno", 200, true));
        let rows = sorted("disarm uno", rows);
        assert_eq!(rows[3].song.plays(), Plays::Full, "{:?}", titles(&rows));
        // Un remix suyo no sube por delante de la original.
        let mut rows: Vec<Row> = (0..9)
            .map(|i| sold(i, "Luz", &format!("Sello {i}"), 120, 900_000))
            .collect();
        rows.push(sold(20, "Luz", "Ana", 200, 5));
        rows.push(free(Source::Audius, "Luz (Remix)", "Ana", 200, true));
        let rows = sorted("luz", rows);
        let at = |v| {
            rows.iter()
                .position(|r| r.song.artist == "Ana" && r.song.version == v)
        };
        assert!(
            at(Version::Original) < at(Version::Remix),
            "{:?}",
            titles(&rows)
        );
    }

    #[test]
    fn two_audiences_count_for_the_order() {
        let ranked = |mut row: Row, rank: u32| {
            row.rank = rank;
            row
        };
        let rows = sorted(
            "hello",
            vec![
                ranked(sold(1, "Hello", "Evanescence", 220, 2_000_000), 14),
                sold(2, "Hello", "Oasis", 202, 1_500_000),
                ranked(sold(3, "Hello", "Adele", 295, 700_000), 1),
            ],
        );
        let names: Vec<&str> = rows.iter().map(|r| r.song.artist.as_str()).collect();
        assert_eq!(names, ["Adele", "Evanescence", "Oasis"]);
        // A medio escribir, lo que empieza así va antes que las palabras sueltas.
        let mut loose = free(Source::Audius, "Polaris", "Karma Karuna", 135, true);
        loose.plays = 5_000;
        let mut cover = sold(2, "Karma Police", "Pierce the Veil", 268, 90_000);
        cover.song.version = Version::Cover;
        let rows = sorted("karma pol", vec![loose, cover]);
        assert_eq!(rows[0].song.artist, "Pierce the Veil");
    }

    #[test]
    fn the_original_and_the_famous_come_first() {
        let rows = sorted(
            "hello",
            vec![
                sold(1, "Hello", "Nadie", 200, 12),
                sold(2, "Hello (Live)", "Adele", 300, 900_000),
                sold(3, "Hello", "Adele", 295, 400_000),
                sold(4, "Hello Kitty", "Otra", 200, 500),
                sold(5, "Goodbye", "Otra", 200, 2_000_000),
            ],
        );
        assert_eq!(
            titles(&rows),
            ["Hello", "Hello (Live)", "Hello", "Hello Kitty"]
        );
        assert_eq!(
            (rows[0].song.artist.as_str(), rows[2].song.artist.as_str()),
            ("Adele", "Nadie")
        );
        // Si se pide el directo, va el directo.
        let rows = sorted(
            "hello live",
            vec![
                sold(2, "Hello (Live)", "Adele", 300, 1_000),
                sold(3, "Hello", "Adele", 295, 1_000),
            ],
        );
        assert_eq!(rows[0].song.version, Version::Live);
    }

    #[test]
    fn accents_typos_and_half_words_are_fine() {
        let list = || {
            vec![
                sold(1, "La canción del pirata", "Tierra Santa", 300, 100),
                sold(2, "Otra cosa", "Nadie", 300, 9_000_000),
            ]
        };
        for query in [
            "cancion pirata",
            "CANCIÓN DEL PIRATA",
            "la cancion del pir",
            "cancion del pirtaa",
            "cansion pirata tierra santa",
        ] {
            assert_eq!(
                titles(&sorted(query, list())),
                ["La canción del pirata"],
                "{query}"
            );
        }
        assert!(sorted("xyzzy", list()).is_empty());
        assert!(typo("police", "polise") && typo("police", "polce") && !typo("love", "live2"));
        assert!(!typo("two", "too"));
    }

    #[test]
    fn versions_do_not_flood_the_list() {
        let mut rows: Vec<Row> = (0..30)
            .map(|i| {
                sold(
                    i,
                    &format!("Creep (Live at {i})"),
                    "Radiohead",
                    230 + i as u64 * 9,
                    50,
                )
            })
            .collect();
        rows.push(sold(99, "Creep", "Radiohead", 238, 40));
        assert_eq!(sorted("creep", rows.clone()).len(), 1 + VERSIONS);
        assert_eq!(sorted("creep", rows.clone())[0].song.id, id(99));
        assert_eq!(sorted("creep live", rows).len(), 31);
    }

    #[test]
    fn filters_count_what_they_do_not_know() {
        let mut old = sold(1, "Luz", "Ana", 200, 5);
        (old.song.year, old.tags) = (1995, vec!["alternative rock".into()]);
        let mut new = sold(2, "Luz", "Eva", 100, 5);
        (new.song.year, new.song.genre) = (2020, "Pop".into());
        let blank = sold(3, "Luz", "Iris", 200, 5);
        let ask = |filters: Filters| {
            let query = Query {
                text: "luz".into(),
                filters,
                ..Query::default()
            };
            let rows = vec![old.clone(), new.clone(), blank.clone()];
            let (rows, unknown) = Ask::new(query).sort(rows);
            let names: Vec<String> = rows.into_iter().map(|r| r.song.artist).collect();
            (names.join(","), unknown)
        };
        let years = Filters {
            year_from: 1990,
            year_to: 1999,
            ..Filters::default()
        };
        assert_eq!(ask(years.clone()), ("Ana".into(), 1));
        let genre = Filters {
            genre: "Rock".into(),
            ..years
        };
        assert_eq!(ask(genre), ("Ana".into(), 1));
        let short = Filters {
            dur_to_ms: 150_000,
            ..Filters::default()
        };
        assert_eq!(ask(short), ("Eva".into(), 0));
        let full = Filters {
            full: true,
            ..Filters::default()
        };
        assert_eq!(ask(full), (String::new(), 0));
    }

    #[test]
    fn cards_come_from_the_songs() {
        let mut rows = vec![
            sold(1, "Creep", "Radiohead", 238, 900_000),
            sold(2, "Creep", "TLC", 260, 90_000),
        ];
        (rows[0].song.album, rows[0].song.album_id) = ("Pablo Honey".into(), id(50));
        let ask = Ask::new(Query {
            text: "radiohead".into(),
            ..Query::default()
        });
        let artists = ask.artists(&rows);
        assert_eq!(artists[0].name, "Radiohead");
        assert_eq!(ask.albums(&rows)[0].title, "Pablo Honey");
        assert_eq!(ask.albums(&rows).len(), 1);
        assert!(ask.named("Radiohead", "") > ask.named("Radio", ""));
        assert!(ask.named("OK Computer", "Radiohead") == ask.named("Radiohead", "Nadie"));
    }
}
