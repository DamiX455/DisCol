//! El catálogo: qué canciones existen y dónde puede sonar cada una.
//!
//! Entera, en LilyMusic, solo suena un [`Site::Here`]. Un [`Site::Preview`] es
//! un fragmento oficial, y un [`Site::Outside`], un enlace a un servicio
//! comercial: se abre fuera, y el motor nunca recibe su audio.

use serde::{Deserialize, Serialize};

use crate::{Fault, Source, Track, plain, yes};

/// Picos de una onda.
pub const PEAKS: usize = 160;
/// Lo que se puede adelantar o atrasar la letra de una canción, en ms.
pub const MAX_OFFSET: i32 = 60_000;
/// Bytes de cada texto de una letra.
pub const MAX_LYRIC: usize = 64 << 10;

/// Servicios comerciales: aquí solo se sabe abrirlos.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Spotify,
    YoutubeMusic,
    AppleMusic,
    Deezer,
}

impl Service {
    pub const ALL: [Self; 4] = [
        Self::Spotify,
        Self::YoutubeMusic,
        Self::AppleMusic,
        Self::Deezer,
    ];

    /// Su nombre, como se enseña. No se traduce.
    pub fn label(self) -> &'static str {
        match self {
            Self::Spotify => "Spotify",
            Self::YoutubeMusic => "YouTube Music",
            Self::AppleMusic => "Apple Music",
            Self::Deezer => "Deezer",
        }
    }

    /// Donde empieza cualquier enlace suyo: ninguno puede llevar a otro sitio.
    pub fn home(self) -> &'static str {
        match self {
            Self::Spotify => "https://open.spotify.com/",
            Self::YoutubeMusic => "https://music.youtube.com/",
            Self::AppleMusic => "https://music.apple.com/",
            Self::Deezer => "https://www.deezer.com/",
        }
    }
}

/// Qué grabación es. Una remasterizada sigue siendo la original.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Version {
    #[default]
    Original,
    Live,
    Remix,
    /// De otro artista.
    Cover,
    SpedUp,
    Slowed,
    Instrumental,
    /// Acústica, demo, editada, regrabada…
    #[serde(other)]
    Other,
}

/// Cómo suena una canción en LilyMusic. Se enseña antes de pulsar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plays {
    /// Entera: hay un [`Site::Here`].
    Full,
    /// Un fragmento oficial, de unos 30 segundos: [`Site::Preview`].
    Preview,
    /// Aquí no suena: solo hay enlaces a otros servicios.
    #[default]
    #[serde(other)]
    Link,
}

/// De quién es una canción libre y con qué permiso se oye. Lo piden las
/// licencias: se enseña con la canción que suena, junto a `track.link`. En las
/// del disco va vacío.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rights {
    /// «CC BY-NC 4.0», «CC0 1.0», «Public domain»… No se traduce.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub license: String,
    /// Dónde se lee la licencia.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// A quién hay que nombrar.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
}

impl Rights {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn clean(mut self) -> Self {
        self.license = plain(&self.license, 60);
        self.by = plain(&self.by, 200);
        if self.url.len() > 300
            || !self.url.starts_with("https://")
            || !self.url.bytes().all(|b| b.is_ascii_graphic())
        {
            self.url.clear();
        }
        self
    }
}

/// Un sitio donde está una canción, un álbum o un artista.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum Site {
    /// Suena en LilyMusic: `track` vale tal cual para `play` y para la cola.
    Here {
        track: Track,
        #[serde(default, skip_serializing_if = "Rights::is_empty")]
        rights: Rights,
    },
    /// Un fragmento de Apple Music. `track` vale para `play`, y solo para eso:
    /// no entra en la cola, los favoritos, las listas ni el historial, y no se
    /// guarda. Las condiciones de Apple obligan a enseñar junto a la canción
    /// su insignia oficial, que abre `track.link`, y «Cortesía de iTunes».
    Preview { track: Track },
    /// Se abre fuera. Sin `exact` no se sabe si está allí: el enlace lleva a
    /// su buscador con el título y el artista puestos.
    Outside {
        service: Service,
        url: String,
        #[serde(default)]
        exact: bool,
    },
}

impl Site {
    /// `None` si no se puede uno fiar: una canción rara o un enlace que no es
    /// de ese servicio.
    pub fn clean(self) -> Option<Self> {
        match self {
            Self::Here { track, rights } => track
                .clean()
                .filter(|t| t.source != Source::Preview)
                .map(|track| Self::Here {
                    track,
                    rights: rights.clean(),
                }),
            Self::Preview { track } => track
                .clean()
                .filter(|t| t.source == Source::Preview)
                .filter(|t| t.link.starts_with(Service::AppleMusic.home()))
                .map(|track| Self::Preview { track }),
            Self::Outside {
                service,
                url,
                exact,
            } => (url.len() <= 600
                && url.starts_with(service.home())
                && url.bytes().all(|b| b.is_ascii_graphic())
                && !url.contains(['"', '<', '>', '\\', '^', '`', '{', '|', '}']))
            .then_some(Self::Outside {
                service,
                url,
                exact,
            }),
        }
    }
}

/// Una canción, esté en los sitios que esté. Lo que no se sabe va vacío o a 0.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Song {
    /// Su grabación en MusicBrainz; vacío si solo está en una fuente libre.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    /// Para [`Cmd::CatalogArtist`](crate::Cmd::CatalogArtist).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub artist_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub album: String,
    /// Para [`Cmd::CatalogAlbum`](crate::Cmd::CatalogAlbum).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub album_id: String,
    #[serde(default, skip_serializing_if = "none")]
    pub year: u16,
    #[serde(default)]
    pub dur_ms: u64,
    /// Clave para [`Cmd::CatalogArt`](crate::Cmd::CatalogArt), no una
    /// dirección. Vacía: si suena aquí, [`Cmd::Art`](crate::Cmd::Art).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub art: String,
    #[serde(default)]
    pub version: Version,
    /// Cómo suena aquí esta versión, no otra: si de una canción solo hay un
    /// remix que suene, la original dice `link` y el remix va aparte.
    #[serde(default)]
    pub plays: Plays,
    /// La subió alguien sin verificar y se llama como una de otro artista:
    /// puede no ser lo que dice, o no tener permiso. Va al final.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub doubt: bool,
    /// Lo que distingue a esta versión, como lo escribió MusicBrainz.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isrc: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub genre: String,
    /// Dos letras: «es».
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// Golpes por minuto.
    #[serde(default, skip_serializing_if = "none")]
    pub bpm: u16,
    /// Primero donde suena aquí; luego lo que se abre fuera.
    #[serde(default)]
    pub sites: Vec<Site>,
}

/// Una canción de una fuente, para pedir su licencia, su onda o su letra.
impl From<Track> for Song {
    fn from(track: Track) -> Self {
        let (title, artist, album) = (
            track.title.clone(),
            track.artist.clone(),
            track.album.clone(),
        );
        let (dur_ms, genre) = (track.dur_ms, track.genre.clone());
        let (site, plays) = if track.source == Source::Preview {
            // Su duración es la del fragmento, no la de la canción.
            (Site::Preview { track }, Plays::Preview)
        } else {
            let rights = Rights::default();
            (Site::Here { track, rights }, Plays::Full)
        };
        Self {
            title,
            artist,
            album,
            dur_ms: if plays == Plays::Full { dur_ms } else { 0 },
            genre,
            plays,
            sites: vec![site],
            ..Self::default()
        }
    }
}

impl Song {
    /// Lo que suena entero en LilyMusic.
    pub fn track(&self) -> Option<&Track> {
        self.sites.iter().find_map(|site| match site {
            Site::Here { track, .. } => Some(track),
            _ => None,
        })
    }

    /// Su fragmento.
    pub fn preview(&self) -> Option<&Track> {
        self.sites.iter().find_map(|site| match site {
            Site::Preview { track } => Some(track),
            _ => None,
        })
    }

    /// La licencia de lo que suena entero.
    pub fn rights(&self) -> Option<&Rights> {
        self.sites.iter().find_map(|site| match site {
            Site::Here { rights, .. } if !rights.is_empty() => Some(rights),
            _ => None,
        })
    }

    /// Cómo suena, según sus sitios.
    pub fn plays(&self) -> Plays {
        if self.track().is_some() {
            Plays::Full
        } else if self.preview().is_some() {
            Plays::Preview
        } else {
            Plays::Link
        }
    }

    /// El enlace a un servicio, y si lleva a esta canción o a buscarla.
    pub fn link(&self, wanted: Service) -> Option<(&str, bool)> {
        self.sites.iter().find_map(|site| match site {
            Site::Outside {
                service,
                url,
                exact,
            } if *service == wanted => Some((url.as_str(), *exact)),
            _ => None,
        })
    }

    /// Recorta y limpia todo, venga de donde venga, y pone `plays` al día.
    pub fn clean(mut self) -> Self {
        for text in [
            &mut self.title,
            &mut self.artist,
            &mut self.album,
            &mut self.note,
        ] {
            *text = plain(text, 300);
        }
        self.genre = plain(&self.genre, 80);
        for id in [&mut self.id, &mut self.artist_id, &mut self.album_id] {
            if !valid_mbid(id) {
                id.clear();
            }
        }
        if !valid_isrc(&self.isrc) {
            self.isrc.clear();
        }
        if self.language.len() != 2 || !self.language.bytes().all(|b| b.is_ascii_lowercase()) {
            self.language.clear();
        }
        if self.art.len() > 300 || self.art.chars().any(char::is_control) {
            self.art.clear();
        }
        self.dur_ms = self.dur_ms.min(7 * 24 * 3_600_000);
        let sites = std::mem::take(&mut self.sites);
        self.sites = sites.into_iter().filter_map(Site::clean).take(12).collect();
        self.plays = self.plays();
        self
    }
}

fn none(number: &u16) -> bool {
    *number == 0
}

/// Si es un identificador de MusicBrainz, que va dentro de direcciones.
pub fn valid_mbid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

pub fn valid_isrc(code: &str) -> bool {
    code.len() == 12
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Qué se busca.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    /// Canciones, y además los artistas y álbumes que salen de ellas.
    #[default]
    Any,
    Song,
    Artist,
    Album,
    /// Las del usuario y las públicas de Audius.
    List,
}

/// Filtros de canciones. Vacío o 0: sin ese filtro.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    pub year_from: u16,
    pub year_to: u16,
    pub genre: String,
    /// Dos letras: «es».
    pub language: String,
    pub dur_from_ms: u64,
    pub dur_to_ms: u64,
    pub bpm_from: u16,
    pub bpm_to: u16,
    /// Solo lo que suena entero aquí.
    pub full: bool,
}

/// Una búsqueda. Se puede enviar una por tecla: cada una cancela la anterior,
/// y el motor espera un momento antes de preguntar fuera.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Query {
    /// Lo escrito, o un enlace pegado.
    #[serde(rename = "query")]
    pub text: String,
    #[serde(default)]
    pub kind: What,
    #[serde(default)]
    pub filters: Filters,
    /// Las originales antes que los directos, remixes y versiones.
    #[serde(default = "yes")]
    pub original_first: bool,
    /// De 1 a 50.
    #[serde(default = "few")]
    pub limit: u32,
    #[serde(default)]
    pub page: u32,
}

fn few() -> u32 {
    30
}

impl Default for Query {
    fn default() -> Self {
        Self {
            text: String::new(),
            kind: What::Any,
            filters: Filters::default(),
            original_first: true,
            limit: few(),
            page: 0,
        }
    }
}

/// Lo encontrado hasta ahora.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub songs: Vec<Song>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artists: Vec<ArtistCard>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub albums: Vec<AlbumCard>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lists: Vec<ListCard>,
    /// Lo que hay entre todas las páginas.
    #[serde(default)]
    pub total: u32,
    /// De esas, las canciones que suenan enteras aquí y no son dudosas.
    #[serde(default)]
    pub full: u32,
    /// Canciones que se quedaron fuera porque no traen el dato de un filtro.
    #[serde(default)]
    pub unknown: u32,
    /// Se buscó un enlace, y esto es lo que hay en él.
    #[serde(default)]
    pub from_link: bool,
    /// Quién no contestó; lo de los demás está.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<Down>,
}

/// Un servicio que no contestó.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Down {
    /// «MusicBrainz», «Audius»… No se traduce.
    pub who: String,
    #[serde(flatten)]
    pub fault: Fault,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistCard {
    pub id: String,
    pub name: String,
    /// Para distinguirlo de otro que se llame igual.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// Dos letras: «CO».
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub country: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub art: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlbumKind {
    #[default]
    Album,
    Ep,
    Single,
    Live,
    Compilation,
    Remix,
    Soundtrack,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumCard {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub artist_id: String,
    #[serde(default)]
    pub kind: AlbumKind,
    /// «2026», «2026-12» o «2026-12-18», según lo que se sepa.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub art: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<Site>,
}

/// Una lista. Con `source` `local` es del usuario, y `id` es su número para
/// `playlist.get`; si no, se abre con [`Cmd::CatalogList`](crate::Cmd::CatalogList).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListCard {
    pub source: Source,
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default)]
    pub count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artist {
    #[serde(flatten)]
    pub card: ArtistCard,
    /// De quién es la foto y con qué licencia. Si no está vacío, hay que
    /// enseñarlo junto a ella; vacío, `card.art` es la carátula de un álbum.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub photo_by: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    /// Lo más escuchado primero.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top: Vec<Song>,
    /// Lo más nuevo primero.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub albums: Vec<AlbumCard>,
    /// Su página en cada servicio.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<Site>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<Down>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Letra o música.
    Writer,
    Producer,
    Mix,
    Master,
    Recording,
    Arranger,
    Performer,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credit {
    pub role: Role,
    /// Quien más canciones del álbum hizo, primero.
    pub names: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Album {
    #[serde(flatten)]
    pub card: AlbumCard,
    /// La discográfica.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub songs: Vec<Song>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credits: Vec<Credit>,
    /// Si está MusicBrainz, los créditos no han llegado: no es que no haya.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<Down>,
}

/// Lo que ha salido.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fresh {
    /// En los últimos días, de los artistas más escuchados del mundo.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub week: Vec<AlbumCard>,
    /// En los últimos dos meses, de los artistas que oye el usuario.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub yours: Vec<AlbumCard>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<Down>,
}

/// La letra de una canción, con lo que haya cambiado el usuario.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sheet {
    /// Formato LRC, con tiempos.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub synced: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plain: String,
    /// LRC con los mismos tiempos que `synced`, o sin tiempos y con tantas
    /// líneas como `plain`. Solo la que trae la letra o la que escribió el
    /// usuario: el motor no traduce.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub translation: String,
    #[serde(default)]
    pub instrumental: bool,
    /// Se suma a la posición de la canción para saber por qué verso va:
    /// positivo, la letra sale antes. De -[`MAX_OFFSET`] a [`MAX_OFFSET`].
    #[serde(default)]
    pub offset_ms: i32,
    /// La letra es la que corrigió el usuario.
    #[serde(default)]
    pub edited: bool,
}

#[cfg(test)]
mod tests {
    use crate::{Answer, Cmd, Code, Event, Message, Order, Reply};

    use super::*;

    const MBID: &str = "9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3";

    fn track() -> Track {
        Track {
            source: Source::Audius,
            id: "D7KyD".into(),
            title: "Luz".into(),
            artist: "Marea".into(),
            album: String::new(),
            dur_ms: 214_000,
            art: String::new(),
            genre: "Rock".into(),
            link: String::new(),
        }
    }

    fn song() -> Song {
        Song {
            id: MBID.into(),
            title: "Luz".into(),
            artist: "Marea".into(),
            year: 1997,
            dur_ms: 214_000,
            version: Version::Live,
            isrc: "GBAYE9701368".into(),
            plays: Plays::Full,
            sites: vec![
                Site::Here {
                    track: track(),
                    rights: Rights {
                        license: "CC BY 4.0".into(),
                        url: "https://creativecommons.org/licenses/by/4.0/".into(),
                        by: "Marea".into(),
                    },
                },
                Site::Outside {
                    service: Service::Spotify,
                    url: "https://open.spotify.com/track/63OQupATfueTdZMWTxW03A".into(),
                    exact: true,
                },
            ],
            ..Song::default()
        }
    }

    #[test]
    fn a_search_reads_like_the_contract() {
        let order: Order =
            serde_json::from_str(r#"{"id":7,"cmd":"catalog.search","query":"luz"}"#).unwrap();
        let query = Query {
            text: "luz".into(),
            ..Query::default()
        };
        assert_eq!(order.cmd, Cmd::CatalogSearch(query));
        let order: Order = serde_json::from_str(
            r#"{"id":7,"cmd":"catalog.search","query":"luz","kind":"song","original_first":false,
                "filters":{"year_from":1990,"language":"es"},"limit":10,"page":2}"#,
        )
        .unwrap();
        let Cmd::CatalogSearch(query) = order.cmd else {
            panic!()
        };
        assert_eq!((query.kind, query.original_first), (What::Song, false));
        assert_eq!((query.limit, query.page), (10, 2));
        assert_eq!(
            query.filters,
            Filters {
                year_from: 1990,
                language: "es".into(),
                ..Filters::default()
            }
        );
    }

    #[test]
    fn new_orders_survive_the_trip() {
        for (cmd, name) in [
            (
                Cmd::CatalogConfig {
                    on: Some(false),
                    services: Some(vec![Service::YoutubeMusic]),
                    country: None,
                    previews: Some(true),
                },
                "catalog.config",
            ),
            (Cmd::CatalogSearch(Query::default()), "catalog.search"),
            (Cmd::CatalogCancel, "catalog.cancel"),
            (Cmd::CatalogSong { song: song() }, "catalog.song"),
            (
                Cmd::CatalogArtist {
                    artist: MBID.into(),
                    name: String::new(),
                },
                "catalog.artist",
            ),
            (
                Cmd::CatalogAlbum {
                    album: String::new(),
                    title: "Marea".into(),
                    artist: "Luz".into(),
                },
                "catalog.album",
            ),
            (Cmd::CatalogFresh { days: 7 }, "catalog.fresh"),
            (
                Cmd::CatalogOpenLink {
                    song: song(),
                    service: Service::Deezer,
                },
                "catalog.open_link",
            ),
            (
                Cmd::CatalogArt {
                    art: "caa:x".into(),
                    large: true,
                },
                "catalog.art",
            ),
            (
                Cmd::CatalogList {
                    source: Source::Audius,
                    list: "X1".into(),
                },
                "catalog.list",
            ),
            (Cmd::Wave { song: song() }, "wave"),
            (Cmd::LyricsGet { song: song() }, "lyrics.get"),
            (
                Cmd::LyricsSet {
                    song: song(),
                    offset_ms: Some(-500),
                    synced: None,
                    plain: Some("a\nb".into()),
                    translation: None,
                },
                "lyrics.set",
            ),
        ] {
            let order = Order { id: 3, cmd };
            let line = serde_json::to_string(&order).unwrap();
            assert!(line.contains(&format!(r#""cmd":"{name}""#)), "{line}");
            assert!(!line.contains('\n'));
            assert_eq!(
                serde_json::from_str::<Order>(&line).unwrap(),
                order,
                "{line}"
            );
        }
    }

    #[test]
    fn new_answers_survive_the_trip() {
        let found = Found {
            songs: vec![song()],
            total: 1,
            errors: vec![Down {
                who: "MusicBrainz".into(),
                fault: Fault::new(Code::Timeout, "Tarda."),
            }],
            ..Found::default()
        };
        let card = AlbumCard {
            id: MBID.into(),
            title: "Disco".into(),
            kind: AlbumKind::Ep,
            date: "2026-12".into(),
            ..AlbumCard::default()
        };
        for answer in [
            Answer::Catalog(found.clone()),
            Answer::Cancelled,
            Answer::Song(song()),
            Answer::Artist(Artist {
                card: ArtistCard {
                    id: MBID.into(),
                    name: "Marea".into(),
                    ..ArtistCard::default()
                },
                albums: vec![card.clone()],
                ..Artist::default()
            }),
            Answer::Album(Album {
                card: card.clone(),
                credits: vec![Credit {
                    role: Role::Writer,
                    names: vec!["Ana".into()],
                }],
                ..Album::default()
            }),
            Answer::Fresh(Fresh {
                week: vec![card],
                ..Fresh::default()
            }),
            Answer::OpenLink {
                service: Service::AppleMusic,
                url: "https://music.apple.com/us/song/1".into(),
                exact: true,
            },
            Answer::Wave {
                peaks: vec![0., 0.5, 1.],
            },
            Answer::Sheet(Sheet {
                offset_ms: -500,
                ..Sheet::default()
            }),
        ] {
            let message = Message::Reply(Reply::new(4, Ok(answer)));
            let line = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<Message>(&line).unwrap(),
                message,
                "{line}"
            );
        }
        // Los avisos a medias viajan con los de siempre.
        let event = Message::Event(Event::Results {
            search: 4,
            source: None,
            tracks: vec![],
            found: Some(Box::new(found)),
        });
        let line = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<Message>(&line).unwrap(), event);
        let old = r#"{"event":"results","search":3,"source":"audius","tracks":[]}"#;
        assert_eq!(
            serde_json::from_str::<Message>(old).unwrap(),
            Message::Event(Event::Results {
                search: 3,
                source: Some(Source::Audius),
                tracks: vec![],
                found: None,
            })
        );
    }

    #[test]
    fn songs_from_strangers_are_cleaned() {
        let bad = |service, url: &str| Site::Outside {
            service,
            url: url.into(),
            exact: true,
        };
        let song = Song {
            id: "../x".into(),
            title: " Luz\u{202e}\n ".into(),
            isrc: "gb".into(),
            language: "español".into(),
            art: "a\nb".into(),
            sites: vec![
                bad(Service::Spotify, "https://evil.example/track/1"),
                bad(
                    Service::Spotify,
                    "https://open.spotify.com.evil.example/track/1",
                ),
                bad(Service::Deezer, "http://www.deezer.com/track/1"),
                bad(
                    Service::AppleMusic,
                    "https://music.apple.com/us/song/1 --calc",
                ),
                bad(
                    Service::YoutubeMusic,
                    "https://music.youtube.com/watch?v=\"x\"",
                ),
                Site::Here {
                    track: Track {
                        id: "../../x".into(),
                        ..track()
                    },
                    rights: Rights::default(),
                },
                bad(Service::Deezer, "https://www.deezer.com/track/138539981"),
            ],
            ..song()
        };
        assert_eq!(song.plays, Plays::Full);
        let song = song.clean();
        // Lo que decía que sonaba no era de fiar: ya no lo dice.
        assert_eq!(song.plays, Plays::Link);
        assert_eq!(song.title, "Luz");
        assert_eq!(
            (song.id.as_str(), song.isrc.as_str(), song.art.as_str()),
            ("", "", "")
        );
        assert_eq!(song.language, "");
        assert_eq!(song.sites.len(), 1);
        assert_eq!(
            song.link(Service::Deezer),
            Some(("https://www.deezer.com/track/138539981", true))
        );
        assert_eq!((song.track(), song.link(Service::Spotify)), (None, None));
        assert!(valid_mbid(MBID) && !valid_mbid(&MBID.replace('-', "0")));

        let song = Song::from(track()).clean();
        assert_eq!(song.track(), Some(&track()));
        assert_eq!((song.genre.as_str(), song.dur_ms), ("Rock", 214_000));
        assert_eq!((song.plays, song.rights()), (Plays::Full, None));
    }

    #[test]
    fn a_fragment_is_never_taken_for_the_song() {
        let piece = |link: &str| Track {
            source: Source::Preview,
            id: "1109731797".into(),
            dur_ms: 30_000,
            link: link.into(),
            ..track()
        };
        let good = piece("https://music.apple.com/us/album/luz/1109731660?i=1109731797");
        let song = Song::from(good.clone()).clean();
        assert_eq!((song.plays, song.dur_ms), (Plays::Preview, 0));
        assert_eq!((song.track(), song.preview()), (None, Some(&good)));

        // Sin su página de Apple Music no se puede enseñar.
        let site = Site::Preview {
            track: piece("https://example.com/"),
        };
        assert_eq!(site.clean(), None);
        // Ni uno se hace pasar por lo otro.
        let site = Site::Here {
            track: good,
            rights: Rights::default(),
        };
        assert_eq!(site.clean(), None);
        assert_eq!(Site::Preview { track: track() }.clean(), None);
    }

    #[test]
    fn what_plays_here_travels_with_its_license() {
        let line = serde_json::to_string(&song()).unwrap();
        assert!(line.contains(r#""plays":"full""#), "{line}");
        assert!(line.contains(r#""license":"CC BY 4.0""#), "{line}");
        assert!(!line.contains("doubt"), "{line}");
        let song = song().clean();
        assert_eq!(song.rights().unwrap().by, "Marea");
        let odd = Rights {
            license: "CC\nBY".into(),
            url: "javascript:alert(1)".into(),
            by: "a".repeat(900),
        }
        .clean();
        assert_eq!((odd.license.as_str(), odd.url.as_str()), ("CC BY", ""));
        assert_eq!(odd.by.len(), 200);
        // Un motor más nuevo puede inventarse otra forma de sonar.
        let other: Song = serde_json::from_str(r#"{"plays":"karaoke"}"#).unwrap();
        assert_eq!(other.plays, Plays::Link);
    }

    #[test]
    fn a_newer_engine_adds_words_without_breaking() {
        assert_eq!(
            serde_json::from_str::<Version>(r#""backwards""#).unwrap(),
            Version::Other
        );
        assert_eq!(
            serde_json::from_str::<Role>(r#""cook""#).unwrap(),
            Role::Other
        );
        assert_eq!(
            serde_json::from_str::<AlbumKind>(r#""mixtape""#).unwrap(),
            AlbumKind::Other
        );
        for service in Service::ALL {
            assert!(service.home().starts_with("https://") && service.home().ends_with('/'));
        }
    }
}
