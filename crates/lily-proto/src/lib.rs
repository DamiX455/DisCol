//! Contrato entre DisCol y su motor de música, `lily-engine.exe`.
//!
//! El motor es un proceso hijo. Se habla con él por stdin y stdout, un JSON
//! por línea en UTF-8, y se cierra solo cuando se cierra su stdin.
//!
//! - La app envía [`Order`]: `{"id":7,"cmd":"search","query":"lofi"}`.
//! - El motor contesta una sola [`Reply`] por orden:
//!   `{"id":7,"ok":{"type":"tracks",...}}` o `{"id":7,"error":{"code":"network",...}}`.
//!   Pueden llegar en otro orden: hay que casarlas por `id`.
//! - Sin que se pidan, llegan [`Event`]: `{"event":"state",...}`.
//!
//! [`Message`] lee cualquiera de las dos cosas. Una línea que no se entienda
//! se ignora: así una app antigua aguanta un motor más nuevo y al revés.

mod catalog;

use serde::{Deserialize, Serialize};

pub use catalog::*;

/// Sube cuando un cambio rompe lo anterior. Llega en [`Event::Ready`].
pub const VERSION: u32 = 1;
/// Bytes de una línea, sin contar el salto. Las más largas se descartan.
pub const MAX_LINE: usize = 1 << 20;
/// Canciones en una cola o en una sola orden.
pub const MAX_TRACKS: usize = 1000;
/// Canciones por página al leer la biblioteca o una lista.
pub const MAX_PAGE: u32 = 200;
/// Frecuencia central de cada banda del ecualizador, en Hz.
pub const EQ_HZ: [f32; 10] = [
    31.25, 62.5, 125., 250., 500., 1_000., 2_000., 4_000., 8_000., 16_000.,
];
/// Subida o bajada máxima de una banda del ecualizador, en dB.
pub const EQ_MAX_DB: f32 = 12.;

/// De dónde sale una canción.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Audius,
    Jamendo,
    Archive,
    Radio,
    Local,
    /// No se usa: solo deja oír sus archivos desde su página.
    Ccmixter,
    /// Wikimedia Commons.
    Commons,
    /// El servidor público de Funkwhale, open.audio.
    Funkwhale,
    /// Un fragmento de Apple Music. No es una fuente que se encienda: ver
    /// [`Site::Preview`].
    Preview,
}

impl Source {
    /// Las que se encienden y se apagan. Las nuevas, al final: la app guarda
    /// cuáles están encendidas en este orden.
    pub const ALL: [Self; 7] = [
        Self::Audius,
        Self::Jamendo,
        Self::Archive,
        Self::Radio,
        Self::Local,
        Self::Commons,
        Self::Funkwhale,
    ];

    /// El mismo nombre que viaja en el JSON.
    pub fn name(self) -> &'static str {
        match self {
            Self::Audius => "audius",
            Self::Jamendo => "jamendo",
            Self::Archive => "archive",
            Self::Radio => "radio",
            Self::Local => "local",
            Self::Ccmixter => "ccmixter",
            Self::Commons => "commons",
            Self::Funkwhale => "funkwhale",
            Self::Preview => "preview",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .chain([Self::Preview])
            .find(|s| s.name() == name)
    }
}

/// Una canción o una emisora. `source` + `id` la identifican; el resto es
/// para enseñarla. El motor nunca se conecta a `art` ni a `link`: busca la
/// dirección por su cuenta, así que se puede recibir una canción de otra
/// persona sin fiarse de lo que traiga dentro.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Track {
    pub source: Source,
    /// En `local` es una huella, nunca la ruta del archivo.
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub album: String,
    /// 0 si no se sabe; las emisoras siempre 0.
    #[serde(default)]
    pub dur_ms: u64,
    /// Dirección https de la carátula o vacío. Para pintarla, [`Cmd::Art`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub art: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub genre: String,
    /// Página pública de la canción, para compartirla o abrirla. Vacío en `local`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub link: String,
}

impl Track {
    /// Recorta y limpia todos los campos, vengan de donde vengan. `None` si
    /// el identificador no puede ser de esa fuente.
    pub fn clean(mut self) -> Option<Self> {
        if !valid_id(self.source, &self.id) {
            return None;
        }
        for (field, max) in [
            (&mut self.title, 300),
            (&mut self.artist, 300),
            (&mut self.album, 300),
            (&mut self.genre, 80),
        ] {
            *field = plain(field, max);
        }
        for url in [&mut self.art, &mut self.link] {
            if url.len() > 1000
                || !url.starts_with("https://")
                || url.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                url.clear();
            }
        }
        self.dur_ms = self.dur_ms.min(7 * 24 * 3_600_000);
        Some(self)
    }

    pub fn same(&self, other: &Self) -> bool {
        self.source == other.source && self.id == other.id
    }
}

/// Texto de una sola línea, sin controles ni marcas que den la vuelta al
/// texto, con `max` letras como mucho.
pub fn plain(text: &str, max: usize) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let mut out = String::new();
    let mut space = false;
    let mut count = 0;
    for c in text.chars() {
        if c.is_whitespace() || hidden(c) {
            space |= c.is_whitespace() || c.is_control();
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
            count += 1;
        }
        space = false;
        if count >= max {
            break;
        }
        out.push(c);
        count += 1;
    }
    out.truncate(out.trim_end().len());
    out
}

/// Si `id` tiene la forma de los identificadores de `source`. Se mete en
/// direcciones y rutas, así que no se admite nada más.
pub fn valid_id(source: Source, id: &str) -> bool {
    let all = |ok: fn(u8) -> bool| !id.is_empty() && id.bytes().all(ok);
    match source {
        Source::Audius => id.len() <= 32 && all(|b| b.is_ascii_alphanumeric()),
        Source::Jamendo
        | Source::Ccmixter
        | Source::Commons
        | Source::Funkwhale
        | Source::Preview => id.len() <= 20 && all(|b| b.is_ascii_digit()),
        Source::Local => id.len() == 32 && all(|b| b.is_ascii_hexdigit()),
        Source::Radio => id.len() == 36 && all(|b| b.is_ascii_hexdigit() || b == b'-'),
        // «elemento» o «elemento/archivo.mp3».
        Source::Archive => {
            let (item, file) = id.split_once('/').unwrap_or((id, "x"));
            let safe = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
            !item.is_empty()
                && item.len() <= 120
                && item.bytes().all(safe)
                && !item.starts_with('.')
                && !file.is_empty()
                && file.len() <= 400
                && !file.contains(['\\', '\0', '\r', '\n'])
                && file.split('/').all(|p| !matches!(p, "" | "." | ".."))
        }
    }
}

/// Una orden de la app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Order {
    /// Lo elige la app; vuelve en la respuesta.
    pub id: u64,
    #[serde(flatten)]
    pub cmd: Cmd,
}

fn one() -> f32 {
    1.
}
fn page() -> u32 {
    50
}
fn yes() -> bool {
    true
}
fn week() -> u32 {
    7
}

/// Lo que se le puede pedir al motor. Al lado, qué [`Answer`] devuelve;
/// si no se dice, [`Answer::Done`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Cmd {
    /// Ajustes de las fuentes. Lo que venga vacío no cambia.
    Config {
        /// Fuentes activas. Al arrancar, todas menos Jamendo.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sources: Option<Vec<Source>>,
        /// El `client_id` que el usuario sacó en Jamendo; vacío lo quita. El
        /// motor no lo guarda: hay que enviarlo en cada arranque.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jamendo_client_id: Option<String>,
        /// Guardar o no lo que se escucha.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history: Option<bool>,
    },
    /// → [`Answer::Tracks`], con el fallo de cada fuente aparte. Mientras,
    /// llega un [`Event::Results`] por fuente en cuanto contesta.
    Search {
        query: String,
        /// Vacío: todas las activas.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<Source>,
        /// Por fuente.
        #[serde(default = "page")]
        limit: u32,
        #[serde(default)]
        page: u32,
    },
    /// Busca por un trozo de letra. → [`Answer::LyricHits`]
    SearchLyric {
        text: String,
    },
    /// → [`Answer::Lyrics`]. Las guarda para la próxima vez.
    Lyrics {
        track: Track,
    },
    /// Deja la carátula en el disco. → [`Answer::Art`]
    Art {
        track: Track,
    },
    /// Lista pública de Deezer, Spotify o Apple Music. → [`Answer::Import`],
    /// con [`Event::Progress`] mientras busca cada canción.
    Import {
        url: String,
        /// Crear además una lista con lo encontrado.
        #[serde(default)]
        save: bool,
    },
    /// Archivo JSON, M3U8 o CSV. → [`Answer::Import`]
    ImportFile {
        path: String,
        #[serde(default)]
        save: bool,
    },
    /// Datos al día de una canción; un elemento de Internet Archive devuelve
    /// todas las suyas. → [`Answer::Tracks`]
    Resolve {
        track: Track,
    },

    /// Suena ya. Si está en la cola, salta a ella; si no, entra detrás de la actual.
    Play {
        track: Track,
        #[serde(default)]
        at_ms: u64,
    },
    /// Cambia la cola entera. Si la canción que suena sigue en `index`, no se corta.
    Queue {
        tracks: Vec<Track>,
        #[serde(default)]
        index: u32,
        /// Empezar a sonar si no sonaba.
        #[serde(default = "yes")]
        play: bool,
    },
    QueueAdd {
        tracks: Vec<Track>,
        /// Justo después de la actual, en vez de al final.
        #[serde(default)]
        next: bool,
    },
    QueueMove {
        from: u32,
        to: u32,
    },
    QueueRemove {
        index: u32,
    },
    QueueClear,
    /// → [`Answer::Queue`]
    QueueGet,
    Pause,
    Resume,
    /// Avanzar o retroceder. En una emisora no hace nada.
    Seek {
        ms: u64,
    },
    Stop,
    Next,
    /// Vuelve al principio si han pasado más de 3 s; si no, a la anterior.
    Prev,
    Repeat {
        mode: Repeat,
    },
    Shuffle {
        on: bool,
    },
    /// De 0 a 1, ya con curva de oído: 0,5 suena a la mitad.
    Volume {
        value: f32,
    },
    /// Ganancias en dB, de -12 a 12, en el orden de [`EQ_HZ`].
    Eq {
        bands: [f32; 10],
    },
    Effect {
        /// De 0,5 a 2. Cambia también el tono, como un disco.
        #[serde(default = "one")]
        speed: f32,
        /// De 0 a 1.
        #[serde(default)]
        reverb: f32,
        /// De 0 a 1 (hasta +9 dB por debajo de 100 Hz).
        #[serde(default)]
        bass: f32,
    },
    /// Fundido entre canciones, de 0 a 12000 ms. Con 0, sin hueco.
    Crossfade {
        ms: u32,
    },
    /// Volumen igualado entre canciones.
    Normalize {
        on: bool,
    },
    /// Salida por su nombre; `None`, la predeterminada de Windows.
    Output {
        #[serde(default)]
        device: Option<String>,
    },
    /// → [`Answer::Devices`]
    Devices,
    /// Avisos que se quieren recibir. Los que no se piden no gastan nada:
    /// apágalos con la ventana oculta.
    Subscribe {
        #[serde(default)]
        beat: bool,
        #[serde(default)]
        bands: bool,
        #[serde(default)]
        ram: bool,
    },

    /// Lo último escuchado primero, sin repetir. → [`Answer::Tracks`]
    #[serde(rename = "library.history")]
    History {
        #[serde(default)]
        offset: u32,
        #[serde(default = "page")]
        limit: u32,
    },
    #[serde(rename = "library.clear_history")]
    ClearHistory,
    /// → [`Answer::Tracks`]
    #[serde(rename = "library.favorites")]
    Favorites {
        #[serde(default)]
        offset: u32,
        #[serde(default = "page")]
        limit: u32,
    },
    #[serde(rename = "library.favorite")]
    Favorite {
        track: Track,
        on: bool,
    },
    /// Cuáles de estas son favoritas. → [`Answer::Flags`], en el mismo orden.
    #[serde(rename = "library.is_favorite")]
    IsFavorite {
        tracks: Vec<Track>,
    },
    /// La música de las carpetas añadidas, por artista. → [`Answer::Tracks`]
    #[serde(rename = "library.local")]
    Local {
        #[serde(default)]
        offset: u32,
        #[serde(default = "page")]
        limit: u32,
    },

    /// → [`Answer::Playlists`]
    #[serde(rename = "playlist.list")]
    PlaylistList,
    /// → [`Answer::Playlist`]
    #[serde(rename = "playlist.create")]
    PlaylistCreate {
        name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tracks: Vec<Track>,
    },
    /// → [`Answer::Tracks`]
    #[serde(rename = "playlist.get")]
    PlaylistGet {
        playlist: i64,
        #[serde(default)]
        offset: u32,
        #[serde(default = "page")]
        limit: u32,
    },
    #[serde(rename = "playlist.rename")]
    PlaylistRename {
        playlist: i64,
        name: String,
    },
    #[serde(rename = "playlist.delete")]
    PlaylistDelete {
        playlist: i64,
    },
    /// → [`Answer::Playlist`]
    #[serde(rename = "playlist.add")]
    PlaylistAdd {
        playlist: i64,
        tracks: Vec<Track>,
    },
    /// Posiciones desde 0, de una vez. → [`Answer::Playlist`]
    #[serde(rename = "playlist.remove")]
    PlaylistRemove {
        playlist: i64,
        positions: Vec<u32>,
    },
    #[serde(rename = "playlist.move")]
    PlaylistMove {
        playlist: i64,
        from: u32,
        to: u32,
    },
    /// Pone la lista en la cola sin pasarla por la app. Si es más larga que
    /// [`MAX_TRACKS`], el trozo que contiene `index`.
    #[serde(rename = "playlist.play")]
    PlaylistPlay {
        playlist: i64,
        #[serde(default)]
        index: u32,
    },
    /// Repetidas de una lista, aunque vengan de fuentes distintas. →
    /// [`Answer::Duplicates`]; para quitarlas, [`Cmd::PlaylistRemove`].
    Duplicates {
        playlist: i64,
    },
    /// Escribe la lista en `path`. → [`Answer::Exported`]
    Export {
        playlist: i64,
        format: Format,
        path: String,
    },
    /// Resumen de un mes; `month` de 1 a 12. → [`Answer::Stats`]
    Stats {
        year: i32,
        month: u32,
    },
    /// Añade una carpeta a la música local, o la repasa. → [`Answer::Scan`]
    ScanFolder {
        path: String,
    },
    /// Olvida una carpeta; los archivos no se tocan.
    ForgetFolder {
        path: String,
    },
    /// → [`Answer::Folders`]
    Folders,

    /// Ajustes del catálogo. Lo que no venga no cambia.
    #[serde(rename = "catalog.config")]
    CatalogConfig {
        /// Preguntar fuera: MusicBrainz, ListenBrainz y, con Apple Music entre
        /// los servicios, Apple. Apagado, el catálogo es lo que ya hay en las
        /// fuentes libres y en el disco. Al arrancar, encendido.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
        /// Los servicios que usa la persona; vacío, ninguno. Al arrancar, todos.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        services: Option<Vec<Service>>,
        /// País de la tienda de Apple Music, con dos letras. Al arrancar, «US».
        #[serde(default, skip_serializing_if = "Option::is_none")]
        country: Option<String>,
        /// Fragmentos de Apple Music. Al arrancar, apagados: obligan a la app
        /// a lo que dice [`Site::Preview`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previews: Option<bool>,
    },
    /// → [`Answer::Catalog`], o [`Answer::Cancelled`] si llegó otra búsqueda.
    /// Mientras, cada [`Event::Results`] trae en `found` todo lo que va,
    /// ya unido y en orden: sustituye a lo anterior.
    #[serde(rename = "catalog.search")]
    CatalogSearch(Query),
    /// Para la búsqueda en marcha. No hace falta antes de otra.
    #[serde(rename = "catalog.cancel")]
    CatalogCancel,
    /// Todo lo que se sabe de una canción: su licencia, su autor y dónde está.
    /// Sirve para la que suena, que llega como [`Track`]: `Song::from(track)`.
    /// → [`Answer::Song`]
    #[serde(rename = "catalog.song")]
    CatalogSong {
        song: Song,
    },
    /// Por su identificador (`artist_id`) o, si no se sabe, por `name`. →
    /// [`Answer::Artist`]
    #[serde(rename = "catalog.artist")]
    CatalogArtist {
        #[serde(default)]
        artist: String,
        #[serde(default)]
        name: String,
    },
    /// Por su identificador (`album_id`) o, si no se sabe, por `title` y el
    /// nombre de su artista. → [`Answer::Album`]
    #[serde(rename = "catalog.album")]
    CatalogAlbum {
        #[serde(default)]
        album: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        artist: String,
    },
    /// Lo que salió en los últimos `days` días (de 1 a 14) y lo nuevo de los
    /// artistas que se oyen. → [`Answer::Fresh`]
    #[serde(rename = "catalog.fresh")]
    CatalogFresh {
        #[serde(default = "week")]
        days: u32,
    },
    /// El enlace para abrir esta canción en un servicio: el exacto si se
    /// encuentra, o el de su buscador. El motor no abre nada. →
    /// [`Answer::OpenLink`]
    #[serde(rename = "catalog.open_link")]
    CatalogOpenLink {
        song: Song,
        service: Service,
    },
    /// Deja en el disco la carátula de una clave `art`. → [`Answer::Art`]
    #[serde(rename = "catalog.art")]
    CatalogArt {
        art: String,
        /// 500 píxeles en vez de 250.
        #[serde(default)]
        large: bool,
    },
    /// Las canciones de una lista encontrada. → [`Answer::Tracks`]
    #[serde(rename = "catalog.list")]
    CatalogList {
        source: Source,
        /// Su `id` en la [`ListCard`].
        list: String,
    },
    /// Los [`PEAKS`] picos de una canción que suena aquí. → [`Answer::Wave`].
    /// Error `unsupported` si no hay audio que mirar (comercial o emisora) y
    /// `not_found` si aún no se conoce: la de red se guarda al sonar entera.
    Wave {
        song: Song,
    },
    /// La letra con lo que cambió el usuario; sirve también para una canción
    /// que suena fuera. → [`Answer::Sheet`]
    #[serde(rename = "lyrics.get")]
    LyricsGet {
        song: Song,
    },
    /// Guarda el desfase, la letra corregida o su traducción. Lo que no venga
    /// no cambia; un texto vacío vuelve al original. → [`Answer::Sheet`]
    #[serde(rename = "lyrics.set")]
    LyricsSet {
        song: Song,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset_ms: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        synced: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plain: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        translation: Option<String>,
    },
    Quit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Json,
    M3u8,
    Csv,
}

/// La respuesta a una orden: trae `ok` o `error`, nunca los dos.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<Answer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Fault>,
}

impl Reply {
    pub fn new(id: u64, result: Result<Answer, Fault>) -> Self {
        let (ok, error) = match result {
            Ok(answer) => (Some(answer), None),
            Err(fault) => (None, Some(fault)),
        };
        Self { id, ok, error }
    }

    pub fn into_result(self) -> Result<Answer, Fault> {
        match (self.ok, self.error) {
            (_, Some(fault)) => Err(fault),
            (Some(answer), None) => Ok(answer),
            (None, None) => Err(Fault::new(Code::Internal, "Respuesta vacía.")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// Sin conexión o el servicio falla.
    Network,
    Timeout,
    /// El servicio pide esperar.
    RateLimited,
    NotFound,
    /// Formato o enlace que el motor no admite.
    Unsupported,
    /// La orden está mal: vacía, fuera de rango o con datos imposibles.
    Invalid,
    /// La fuente está apagada o le falta su clave.
    Disabled,
    /// Leer o escribir en el disco.
    Disk,
    /// No hay salida de sonido.
    Audio,
    #[serde(other)]
    Internal,
}

/// Un fallo. La app traduce por `code`; `message` es la explicación en
/// español, nunca trae direcciones ni rutas.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    pub code: Code,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

impl Fault {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            source: None,
        }
    }

    pub fn of(mut self, source: Source) -> Self {
        self.source = Some(source);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    Done,
    Tracks {
        tracks: Vec<Track>,
        /// Las que hay en total, si se sabe; si no, las que van.
        #[serde(default)]
        total: u32,
        /// Fuentes que fallaron; las demás sí están en `tracks`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        errors: Vec<Fault>,
    },
    /// Sin letra llega un error `not_found`.
    Lyrics {
        /// Formato LRC, con tiempos.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        synced: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        plain: String,
        #[serde(default)]
        instrumental: bool,
    },
    LyricHits {
        hits: Vec<LyricHit>,
    },
    /// Ruta de una imagen JPEG, PNG o WebP. Puede desaparecer: es una caché.
    Art {
        path: String,
    },
    Import(Import),
    Playlists {
        playlists: Vec<Playlist>,
    },
    Playlist(Playlist),
    Queue(Queue),
    Flags {
        flags: Vec<bool>,
    },
    Duplicates {
        /// Cada grupo, posiciones de la misma canción; la primera es la que se queda.
        groups: Vec<Vec<u32>>,
    },
    Exported {
        path: String,
        count: u32,
    },
    Stats(Stats),
    Scan {
        added: u32,
        /// Archivos que no se pudieron leer.
        skipped: u32,
        total: u32,
    },
    Folders {
        folders: Vec<String>,
    },
    Devices {
        devices: Vec<String>,
        /// La que suena; `None`, la predeterminada.
        #[serde(default)]
        current: Option<String>,
    },
    Catalog(Found),
    /// Otra búsqueda ocupó el lugar de esta: no hay nada que enseñar.
    Cancelled,
    Song(Song),
    Artist(Artist),
    Album(Album),
    Fresh(Fresh),
    OpenLink {
        service: Service,
        url: String,
        /// `false`: es su buscador, y puede que no esté.
        exact: bool,
    },
    Wave {
        /// [`PEAKS`] valores de 0 a 1; el más alto vale 1.
        peaks: Vec<f32>,
    },
    Sheet(Sheet),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricHit {
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub dur_ms: u64,
    /// El verso donde aparece; vacío si solo coincide el título.
    #[serde(default)]
    pub line: String,
    /// La canción, si está en la biblioteca. Si no, se busca por título y artista.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<Track>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    pub name: String,
    /// Las que tiene la lista original.
    pub total: u32,
    /// Las que se pudieron leer: Spotify solo enseña las primeras en público.
    pub read: u32,
    pub found: Vec<Track>,
    pub missing: Vec<Missing>,
    /// La lista creada, si se pidió `save`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist: Option<i64>,
}

/// Una canción de la lista importada que no está en ninguna fuente.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Missing {
    pub title: String,
    pub artist: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub count: u32,
    pub dur_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    pub tracks: Vec<Track>,
    /// La que suena; `None` con la cola vacía.
    pub index: Option<u32>,
    #[serde(default)]
    pub repeat: Repeat,
    #[serde(default)]
    pub shuffle: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    pub year: i32,
    pub month: u32,
    pub plays: u32,
    pub listened_ms: u64,
    /// Canciones y artistas distintos.
    pub tracks: u32,
    pub artists: u32,
    /// Días del mes con música.
    pub days: u32,
    pub top_tracks: Vec<TopTrack>,
    pub top_artists: Vec<Top>,
    pub top_genres: Vec<Top>,
    /// Milisegundos escuchados en cada hora del día, en hora local.
    pub hours: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopTrack {
    pub track: Track,
    pub plays: u32,
    pub listened_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Top {
    pub name: String,
    pub plays: u32,
    pub listened_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Stopped,
    /// Abriendo la canción o esperando a la red.
    Loading,
    Playing,
    Paused,
}

/// Avisos del motor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Lo primero que escribe.
    Ready { version: u32 },
    /// En cada cambio y una vez por segundo mientras suena. Entre medias, y
    /// solo con `playing`, la app calcula la posición: `pos_ms` + lo que haya
    /// pasado × `speed`.
    State {
        #[serde(default)]
        track: Option<Track>,
        pos_ms: u64,
        /// 0 en una emisora.
        dur_ms: u64,
        /// Sale sonido ahora mismo. Con `loading` es falso: ni la red ni el
        /// altavoz están listos, y la posición espera.
        playing: bool,
        status: Status,
        #[serde(default = "one")]
        speed: f32,
        /// Lo que dice la emisora que suena ahora.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        now: String,
    },
    /// Hasta 10 por segundo, solo si se piden y suena algo.
    Beat {
        /// 0 mientras no se sepa.
        bpm: f32,
        /// De 0 a 1: 0 es el golpe.
        phase: f32,
        /// De 0 a 1.
        energy: f32,
    },
    /// 16 bandas de graves a agudos, de 0 a 1. Hasta 10 por segundo.
    Bands { bands: [f32; 16] },
    /// La cola cambió.
    Queue(Queue),
    /// Lo que ya contestó una fuente de la búsqueda `search`.
    Results {
        search: u64,
        /// `None` en una de catálogo.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<Source>,
        #[serde(default)]
        tracks: Vec<Track>,
        /// En una de catálogo, todo lo que va hasta ahora.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found: Option<Box<Found>>,
    },
    /// Avance de la orden `order`: `import`, `import_file` o `scan_folder`.
    Progress { order: u64, done: u32, total: u32 },
    /// Algo falló sin que lo provocara una orden: una canción que no se
    /// puede abrir (se pasa a la siguiente) o la salida de sonido.
    Error {
        #[serde(flatten)]
        fault: Fault,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track: Option<Track>,
    },
    /// Memoria privada del motor, cada 10 s si se pide.
    Ram { private_kb: u32 },
    /// Primera vez que se habla con un servidor, para «Conexiones» en Ajustes.
    Contact { host: String },
    /// Un aviso que esta versión no conoce.
    #[serde(other)]
    Unknown,
}

/// Cualquier línea del motor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Message {
    Reply(Reply),
    Event(Event),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Track {
        Track {
            source: Source::Audius,
            id: "D7KyD".into(),
            title: "Luz".into(),
            artist: "Marea".into(),
            album: String::new(),
            dur_ms: 214_000,
            art: "https://example.com/a.jpg".into(),
            genre: String::new(),
            link: String::new(),
        }
    }

    fn order(json: &str) -> Order {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn orders_read_like_the_contract() {
        assert_eq!(
            order(r#"{"id":7,"cmd":"search","query":"lofi"}"#),
            Order {
                id: 7,
                cmd: Cmd::Search {
                    query: "lofi".into(),
                    sources: vec![],
                    limit: 50,
                    page: 0
                }
            }
        );
        assert_eq!(order(r#"{"id":1,"cmd":"pause"}"#).cmd, Cmd::Pause);
        assert_eq!(
            order(r#"{"id":1,"cmd":"library.clear_history"}"#).cmd,
            Cmd::ClearHistory
        );
        assert_eq!(
            order(r#"{"id":1,"cmd":"playlist.play","playlist":3}"#).cmd,
            Cmd::PlaylistPlay {
                playlist: 3,
                index: 0
            }
        );
        assert_eq!(
            order(r#"{"id":1,"cmd":"effect"}"#).cmd,
            Cmd::Effect {
                speed: 1.,
                reverb: 0.,
                bass: 0.
            }
        );
        let short = r#"{"id":1,"cmd":"play","track":{"source":"local","id":"x"}}"#;
        assert!(matches!(order(short).cmd, Cmd::Play { at_ms: 0, .. }));
        // Un campo nuevo no rompe un motor antiguo; una orden nueva sí se nota.
        assert_eq!(order(r#"{"id":1,"cmd":"stop","fade":3}"#).cmd, Cmd::Stop);
        assert!(serde_json::from_str::<Order>(r#"{"id":1,"cmd":"fly"}"#).is_err());
    }

    #[test]
    fn orders_survive_the_trip() {
        for cmd in [
            Cmd::Config {
                sources: Some(vec![Source::Radio]),
                jamendo_client_id: None,
                history: Some(false),
            },
            Cmd::Queue {
                tracks: vec![song()],
                index: 0,
                play: false,
            },
            Cmd::Eq { bands: [1.5; 10] },
            Cmd::Output { device: None },
            Cmd::Repeat { mode: Repeat::One },
            Cmd::Export {
                playlist: -1,
                format: Format::M3u8,
                path: r"C:\a\b.m3u8".into(),
            },
            Cmd::Stats {
                year: 2026,
                month: 12,
            },
            Cmd::PlaylistRemove {
                playlist: 1,
                positions: vec![0, 4],
            },
            Cmd::Quit,
        ] {
            let order = Order { id: u64::MAX, cmd };
            let line = serde_json::to_string(&order).unwrap();
            assert!(!line.contains('\n'));
            assert_eq!(
                serde_json::from_str::<Order>(&line).unwrap(),
                order,
                "{line}"
            );
        }
    }

    #[test]
    fn a_line_from_the_engine_is_a_reply_or_an_event() {
        let fault = Fault::new(Code::Timeout, "Tarda.").of(Source::Archive);
        for message in [
            Message::Reply(Reply::new(3, Ok(Answer::Done))),
            Message::Reply(Reply::new(3, Err(fault.clone()))),
            Message::Reply(Reply::new(
                4,
                Ok(Answer::Tracks {
                    tracks: vec![song()],
                    total: 1,
                    errors: vec![fault.clone()],
                }),
            )),
            Message::Reply(Reply::new(5, Ok(Answer::Queue(Queue::default())))),
            Message::Reply(Reply::new(6, Ok(Answer::Import(Import::default())))),
            Message::Reply(Reply::new(7, Ok(Answer::Stats(Stats::default())))),
            Message::Event(Event::Ready { version: VERSION }),
            Message::Event(Event::State {
                track: Some(song()),
                pos_ms: 1,
                dur_ms: 2,
                playing: false,
                status: Status::Loading,
                speed: 1.25,
                now: String::new(),
            }),
            Message::Event(Event::Bands { bands: [0.5; 16] }),
            Message::Event(Event::Queue(Queue {
                index: Some(0),
                ..Default::default()
            })),
            Message::Event(Event::Error {
                fault: fault.clone(),
                track: Some(song()),
            }),
            Message::Event(Event::Error { fault, track: None }),
        ] {
            let line = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<Message>(&line).unwrap(),
                message,
                "{line}"
            );
        }
        let line = serde_json::to_string(&Reply::new(1, Ok(Answer::Done))).unwrap();
        assert_eq!(line, r#"{"id":1,"ok":{"type":"done"}}"#);
    }

    #[test]
    fn a_newer_engine_does_not_break_the_app() {
        let read = |line| serde_json::from_str::<Message>(line).unwrap();
        assert_eq!(
            read(r#"{"event":"dance","style":2}"#),
            Message::Event(Event::Unknown)
        );
        let Message::Reply(reply) = read(r#"{"id":1,"error":{"code":"cosmic","message":"x"}}"#)
        else {
            panic!("no es una respuesta")
        };
        assert_eq!(reply.into_result().unwrap_err().code, Code::Internal);
        assert!(
            Reply {
                id: 1,
                ok: None,
                error: None
            }
            .into_result()
            .is_err()
        );
    }

    #[test]
    fn tracks_from_strangers_are_cleaned() {
        let track = Track {
            title: "  Hola\u{202e}\n mundo ".into(),
            artist: "a".repeat(5_000),
            art: "javascript:alert(1)".into(),
            link: "https://audius.co/a b".into(),
            dur_ms: u64::MAX,
            ..song()
        };
        let track = track.clean().unwrap();
        assert_eq!(track.title, "Hola mundo");
        assert_eq!(track.artist.chars().count(), 300);
        assert_eq!((track.art.as_str(), track.link.as_str()), ("", ""));
        assert_eq!(track.dur_ms, 604_800_000);
        assert_eq!(song().clean(), Some(song()));
        assert!(
            Track {
                id: "../x".into(),
                ..song()
            }
            .clean()
            .is_none()
        );
        assert_eq!(plain("\u{0}a\tb", 10), "a b");
        assert_eq!(plain("ñandú", 3), "ñan");
    }

    #[test]
    fn ids_cannot_become_paths_or_urls() {
        for (source, good) in [
            (Source::Audius, "D7KyD"),
            (Source::Jamendo, "1890"),
            (Source::Archive, "gd77-05-08"),
            (Source::Archive, "gd77-05-08/disc 1/01 Intro.mp3"),
            (Source::Radio, "960e57c5-0601-11e8-ae97-52543be04c81"),
            (Source::Local, "0123456789abcdef0123456789abcdef"),
            (Source::Ccmixter, "22364"),
            (Source::Commons, "155091857"),
            (Source::Funkwhale, "522802"),
            (Source::Preview, "1109731797"),
        ] {
            assert!(valid_id(source, good), "{good}");
            for bad in [
                "", "..", "../x", "a/../b", "a//b", "a?b=c/d", "a#b/c", "a\\b/c", "a\n/b",
            ] {
                assert!(!valid_id(source, bad), "{source:?} {bad}");
            }
        }
        for source in Source::ALL.into_iter().chain([Source::Preview]) {
            assert_eq!(Source::from_name(source.name()), Some(source));
            assert_eq!(
                serde_json::to_string(&source).unwrap(),
                format!("{:?}", source.name())
            );
        }
    }
}
