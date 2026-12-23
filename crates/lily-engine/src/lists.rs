//! Listas que entran y salen en archivos JSON, M3U8 y CSV, y repetidas.

use std::collections::HashMap;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use lily_proto::{Answer, Code, Fault, Format, Source, Track};
use serde::Deserialize;

use crate::db::Db;
use crate::net::Result;
use crate::text;

/// Archivo más grande que se importa.
const MAX_FILE: u64 = 8 << 20;
/// Canciones que se leen de un archivo o de un enlace.
pub const MAX_IMPORT: usize = 2_000;

/// Lo que dice una lista de fuera sobre una canción.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted {
    pub title: String,
    pub artist: String,
    pub dur_ms: u64,
    /// Si el archivo lo hizo DisCol: la canción exacta.
    pub track: Option<Track>,
    /// Ruta de un archivo; solo sirve para reconocer música ya añadida.
    pub path: Option<String>,
}

pub struct Read {
    pub name: String,
    pub total: u32,
    pub songs: Vec<Wanted>,
}

#[derive(Deserialize)]
struct Json {
    name: String,
    tracks: Vec<Track>,
}

// ---- Exportar

/// La lista por trozos: entera no hace falta tenerla nunca.
pub fn pages(
    db: &Db,
    playlist: i64,
    mut each: impl FnMut(Vec<Track>) -> Result<()>,
) -> Result<u32> {
    let mut count = 0;
    loop {
        let (page, total) = db.playlist_tracks(playlist, count, 200)?;
        if page.is_empty() {
            return Ok(count);
        }
        count += page.len() as u32;
        each(page)?;
        if count >= total {
            return Ok(count);
        }
    }
}

pub fn export(db: &Db, playlist: i64, format: Format, path: &str) -> Result<Answer> {
    let ending = match format {
        Format::Json => "json",
        Format::M3u8 => "m3u8",
        Format::Csv => "csv",
    };
    let mut path = PathBuf::from(path);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(Fault::new(Code::Invalid, "Elige dónde guardar la lista."));
    }
    // Solo se escriben listas: nunca otro tipo de archivo.
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ending))
    {
        path.as_mut_os_string().push(format!(".{ending}"));
    }
    let name = db.playlist_name(playlist)?;
    let disk = |_| Fault::new(Code::Disk, "No se pudo guardar la lista.");
    let draft = path.with_extension(format!("{ending}.tmp"));
    let write = || -> Result<u32> {
        let file = BufWriter::new(std::fs::File::create(&draft).map_err(disk)?);
        let mut sheet = Sheet::new(file, format, &name).map_err(disk)?;
        let count = pages(db, playlist, |page| {
            for track in &page {
                let file = match (format, track.source) {
                    (Format::M3u8, Source::Local) => db.local(&track.id).ok().map(|l| l.1),
                    _ => None,
                };
                sheet.row(track, file).map_err(disk)?;
            }
            Ok(())
        })?;
        sheet.end().map_err(disk)?;
        std::fs::rename(&draft, &path).map_err(disk)?;
        Ok(count)
    };
    let count = write().inspect_err(|_| {
        // A medias no sirve.
        let _ = std::fs::remove_file(&draft);
    })?;
    Ok(Answer::Exported {
        path: path.to_string_lossy().into_owned(),
        count,
    })
}

/// Una lista que se escribe canción a canción.
struct Sheet<W: Write> {
    out: W,
    format: Format,
    first: bool,
}

impl<W: Write> Sheet<W> {
    fn new(mut out: W, format: Format, name: &str) -> io::Result<Self> {
        match format {
            Format::Json => {
                let name = serde_json::to_string(name)?;
                write!(
                    out,
                    "{{\n\"app\": \"DisCol\",\n\"version\": 1,\n\"name\": {name},\n\"tracks\": ["
                )?;
            }
            Format::M3u8 => write!(out, "#EXTM3U\n#PLAYLIST:{name}\n")?,
            // La marca hace que Excel lea bien las tildes.
            Format::Csv => write!(
                out,
                "\u{feff}title,artist,album,duration_ms,source,id,link\r\n"
            )?,
        }
        Ok(Self {
            out,
            format,
            first: true,
        })
    }

    /// `file` es la ruta, si la canción es un archivo del usuario.
    fn row(&mut self, t: &Track, file: Option<PathBuf>) -> io::Result<()> {
        let out = &mut self.out;
        match self.format {
            Format::Json => {
                out.write_all(if self.first { b"\n" } else { b",\n" })?;
                serde_json::to_writer(out, t)?;
            }
            Format::M3u8 => {
                // Los campos ya vienen en una sola línea: nadie puede añadir otras.
                let (seconds, source) = (t.dur_ms / 1000, t.source.name());
                writeln!(out, "#EXTINF:{seconds},{} - {}", t.artist, t.title)?;
                writeln!(out, "#DISCOL:{source}:{}", t.id)?;
                match file {
                    Some(file) => writeln!(out, "{}", file.to_string_lossy())?,
                    None if !t.link.is_empty() => writeln!(out, "{}", t.link)?,
                    None => writeln!(out, "discol:{source}:{}", t.id)?,
                }
            }
            Format::Csv => {
                let cells = [
                    &t.title,
                    &t.artist,
                    &t.album,
                    &t.dur_ms.to_string(),
                    &t.source.name().to_owned(),
                    &t.id,
                    &t.link,
                ];
                write!(out, "{}\r\n", cells.map(|c| cell(c)).join(","))?;
            }
        }
        self.first = false;
        Ok(())
    }

    fn end(mut self) -> io::Result<()> {
        if self.format == Format::Json {
            self.out.write_all(b"\n]\n}\n")?;
        }
        self.out.flush()
    }
}

/// Una celda segura: una hoja de cálculo ejecuta como fórmula lo que empieza
/// por estos signos, así que se le pone un apóstrofo delante.
fn cell(text: &str) -> String {
    let risky = text
        .trim_start()
        .starts_with(['=', '+', '-', '@', '\t', '\r', '|', '%']);
    let text = if risky {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if text.contains([',', '"', '\n', '\r', ';']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

// ---- Importar

pub fn read_file(path: &str) -> Result<Read> {
    let path = Path::new(path);
    let kind = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let size = std::fs::metadata(path)
        .map_err(|_| Fault::new(Code::NotFound, "Ese archivo no existe."))?
        .len();
    if size > MAX_FILE {
        return Err(Fault::new(
            Code::Invalid,
            "Ese archivo es demasiado grande para ser una lista.",
        ));
    }
    let data =
        std::fs::read(path).map_err(|_| Fault::new(Code::Disk, "No se pudo leer el archivo."))?;
    let text = String::from_utf8(data).unwrap_or_else(|e| {
        // Los M3U y CSV viejos vienen en Latin-1.
        e.into_bytes().iter().map(|b| char::from(*b)).collect()
    });
    let text = text.trim_start_matches('\u{feff}');
    let name = path
        .file_stem()
        .map(|s| lily_proto::plain(&s.to_string_lossy(), 120))
        .unwrap_or_default();
    let mut read = match kind.as_str() {
        "json" => from_json(text, name)?,
        "m3u8" | "m3u" => from_m3u8(text, name),
        "csv" => from_csv(text, name)?,
        _ => {
            return Err(Fault::new(
                Code::Unsupported,
                "Solo se importan listas JSON, M3U8 y CSV.",
            ));
        }
    };
    read.total = read.songs.len() as u32;
    read.songs.truncate(MAX_IMPORT);
    if read.songs.is_empty() {
        return Err(Fault::new(Code::NotFound, "Esa lista no tiene canciones."));
    }
    Ok(read)
}

fn wanted(track: Track) -> Option<Wanted> {
    let track = track.clean()?;
    Some(Wanted {
        title: track.title.clone(),
        artist: track.artist.clone(),
        dur_ms: track.dur_ms,
        track: Some(track),
        path: None,
    })
}

fn from_json(text: &str, name: String) -> Result<Read> {
    let bad = |_| Fault::new(Code::Unsupported, "Ese JSON no es una lista de DisCol.");
    let list: Json = serde_json::from_str(text).map_err(bad)?;
    let title = lily_proto::plain(&list.name, 120);
    Ok(Read {
        name: if title.is_empty() { name } else { title },
        total: 0,
        songs: list.tracks.into_iter().filter_map(wanted).collect(),
    })
}

/// «audius:YmJWK» → la canción, aún sin nombre.
fn key(text: &str) -> Option<Track> {
    let (source, id) = text.trim().split_once(':')?;
    let source = Source::from_name(source)?;
    lily_proto::valid_id(source, id).then(|| Track {
        source,
        id: id.into(),
        title: String::new(),
        artist: String::new(),
        album: String::new(),
        dur_ms: 0,
        art: String::new(),
        genre: String::new(),
        link: String::new(),
    })
}

fn from_m3u8(text: &str, name: String) -> Read {
    let mut read = Read {
        name,
        total: 0,
        songs: Vec::new(),
    };
    let mut next = Wanted::default();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            let (seconds, label) = info.split_once(',').unwrap_or((info, ""));
            // «123 tvg-id=…»: solo interesa el número.
            let seconds = seconds
                .split(' ')
                .next()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.);
            next.dur_ms = (seconds.clamp(0., 86_400.) * 1000.) as u64;
            let label = lily_proto::plain(label, 600);
            (next.artist, next.title) = match label.split_once(" - ") {
                Some((a, t)) => (a.into(), t.into()),
                None => (String::new(), label),
            };
        } else if let Some(name) = line.strip_prefix("#PLAYLIST:") {
            read.name = lily_proto::plain(name, 120);
        } else if let Some(id) = line.strip_prefix("#DISCOL:") {
            next.track = key(id);
        } else if !line.starts_with('#') {
            let mut song = std::mem::take(&mut next);
            if let Some(track) = &mut song.track {
                track.title.clone_from(&song.title);
                track.artist.clone_from(&song.artist);
                track.dur_ms = song.dur_ms;
            }
            if song.title.is_empty() {
                // Sin datos: el nombre del archivo es lo único que hay.
                let file = line.rsplit(['/', '\\']).next().unwrap_or(line);
                let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
                let stem = lily_proto::plain(&stem.replace('_', " "), 300);
                (song.artist, song.title) = match stem.split_once(" - ") {
                    Some((a, t)) => (a.into(), t.into()),
                    None => (String::new(), stem),
                };
            }
            if !line.contains("://") {
                song.path = Some(line.to_owned());
            }
            read.songs.push(song);
        }
    }
    read
}

fn from_csv(text: &str, name: String) -> Result<Read> {
    let first = text.lines().next().unwrap_or_default();
    let mark = [';', '\t', ',']
        .into_iter()
        .max_by_key(|m| first.matches(*m).count())
        .unwrap_or(',');
    let mut rows = rows(text, mark);
    let head: Vec<String> = rows
        .next()
        .unwrap_or_default()
        .iter()
        .map(|h| text::fold(h))
        .collect();
    // Sirven los de DisCol y los que sacan otras herramientas.
    let column = |names: &[&str]| names.iter().find_map(|n| head.iter().position(|h| h == n));
    let title = column(&[
        "title",
        "track name",
        "track",
        "name",
        "song",
        "titulo",
        "cancion",
        "nombre",
    ])
    .ok_or_else(|| Fault::new(Code::Unsupported, "El CSV necesita una columna de título."))?;
    let artist = column(&[
        "artist",
        "artist name s",
        "artist name",
        "artists",
        "artista",
        "artistas",
    ]);
    // Las dos primeras dicen su unidad; «duration» a secas puede ser cualquiera.
    let exact = column(&["duration ms", "track duration ms"]);
    let loose = column(&["duration", "duracion"]);
    let (source, id) = (column(&["source"]), column(&["id"]));
    let songs = rows
        .filter_map(|row| {
            let get = |i: Option<usize>| {
                let cell = i
                    .and_then(|i| row.get(i))
                    .map(String::as_str)
                    .unwrap_or_default();
                // El apóstrofo que se puso al exportar.
                let bare = cell
                    .strip_prefix('\'')
                    .filter(|r| r.trim_start().starts_with(['=', '+', '-', '@', '|', '%']));
                lily_proto::plain(bare.unwrap_or(cell), 300)
            };
            let (title, artist) = (get(Some(title)), get(artist));
            let dur_ms = match exact {
                Some(_) => get(exact).parse().unwrap_or(0),
                None => length(&get(loose)),
            };
            let id = id
                .and_then(|i| row.get(i))
                .map(String::as_str)
                .unwrap_or_default();
            let track = key(&format!("{}:{id}", get(source))).map(|t| Track {
                title: title.clone(),
                artist: artist.clone(),
                dur_ms,
                ..t
            });
            (!title.is_empty()).then_some(Wanted {
                title,
                artist,
                dur_ms,
                track,
                path: None,
            })
        })
        .collect();
    Ok(Read {
        name,
        total: 0,
        songs,
    })
}

/// Una duración sin unidad: «3:25», segundos o milésimas.
fn length(text: &str) -> u64 {
    if text.contains(':') {
        let parts = text.split(':').map(|p| p.trim().parse::<u64>().ok());
        return parts
            .into_iter()
            .try_fold(0u64, |sum, part| sum.checked_mul(60)?.checked_add(part?))
            .map_or(0, |s| s.saturating_mul(1000));
    }
    match text.parse().unwrap_or(0) {
        // Diez mil segundos son casi tres horas; diez mil milésimas, nada.
        n @ ..10_000 => n * 1000,
        n => n,
    }
}

/// Filas de un CSV, con comillas y saltos de línea dentro de las celdas.
fn rows(text: &str, mark: char) -> impl Iterator<Item = Vec<String>> {
    let mut chars = text.chars().peekable();
    std::iter::from_fn(move || {
        loop {
            chars.peek()?;
            let (mut row, mut cell, mut quoted) = (Vec::new(), String::new(), false);
            loop {
                match chars.next() {
                    Some('"') if quoted && chars.peek() == Some(&'"') => {
                        chars.next();
                        cell.push('"');
                    }
                    Some('"') if quoted || cell.is_empty() => quoted = !quoted,
                    Some(c) if c == mark && !quoted => row.push(std::mem::take(&mut cell)),
                    Some('\r') if !quoted => {}
                    None | Some('\n') if !quoted || chars.peek().is_none() => break,
                    None => break,
                    Some(c) => cell.push(c),
                }
            }
            row.push(cell);
            if row.iter().any(|c| !c.trim().is_empty()) {
                return Some(row);
            }
        }
    })
}

// ---- Repetidas

/// Grupos de posiciones que son la misma canción, aunque una sea de otra
/// fuente. Las versiones distintas (en directo, remix…) no cuentan.
#[derive(Default)]
pub struct Duplicates {
    count: u32,
    groups: Vec<Group>,
    /// Título y artista ya sin adornos → sus grupos.
    seen: HashMap<(String, String), Vec<usize>>,
}

/// De la primera de cada grupo, solo lo que hace falta para comparar.
struct Group {
    source: Source,
    id: String,
    dur_ms: u64,
    places: Vec<u32>,
}

impl Duplicates {
    /// La siguiente de la lista.
    pub fn push(&mut self, track: &Track) {
        let place = self.count;
        self.count += 1;
        let key = (text::title(&track.title), text::artist(&track.artist));
        let near = self.seen.entry(key).or_default();
        let same = near.iter().copied().find(|i| {
            let first = &self.groups[*i];
            (first.source, &first.id) == (track.source, &track.id)
                || first.dur_ms == 0
                || track.dur_ms == 0
                || first.dur_ms.abs_diff(track.dur_ms) <= 6_000
        });
        match same {
            Some(i) => self.groups[i].places.push(place),
            None => {
                near.push(self.groups.len());
                self.groups.push(Group {
                    source: track.source,
                    id: track.id.clone(),
                    dur_ms: track.dur_ms,
                    places: vec![place],
                });
            }
        }
    }

    pub fn groups(self) -> Vec<Vec<u32>> {
        let groups = self.groups.into_iter().map(|g| g.places);
        groups.filter(|g| g.len() > 1).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::song;

    fn nasty() -> Vec<Track> {
        let mut a = song(
            "YmJWK",
            "=HYPERLINK(\"http://x\",\"y\")",
            "Ana, \"la\" única",
        );
        a.link = "https://audius.co/ana/x".into();
        vec![
            a,
            song("B2", "-Río", "@Eva"),
            song("C3", "Normal; sí", "Leo"),
        ]
    }

    fn back(read: Read, tracks: &[Track]) {
        assert_eq!(read.songs.len(), tracks.len());
        for (song, track) in read.songs.iter().zip(tracks) {
            assert_eq!((&song.title, &song.artist), (&track.title, &track.artist));
            assert!(song.track.as_ref().unwrap().same(track));
            assert_eq!(song.dur_ms, track.dur_ms);
        }
    }

    #[test]
    fn every_format_comes_back_the_same() {
        let tracks = nasty();
        let whole = |format| {
            let mut out = Vec::new();
            let mut sheet = Sheet::new(&mut out, format, "Mi lista").unwrap();
            tracks.iter().for_each(|t| sheet.row(t, None).unwrap());
            sheet.end().unwrap();
            String::from_utf8(out).unwrap()
        };
        let read = from_json(&whole(Format::Json), "x".into()).unwrap();
        assert_eq!(read.name, "Mi lista");
        back(read, &tracks);
        let read = from_m3u8(&whole(Format::M3u8), "x".into());
        assert_eq!(read.name, "Mi lista");
        back(read, &tracks);
        let csv = whole(Format::Csv);
        back(
            from_csv(csv.trim_start_matches('\u{feff}'), "x".into()).unwrap(),
            &tracks,
        );
    }

    #[test]
    fn a_spreadsheet_never_runs_a_title() {
        for bad in ["=1+1", "+1", "-1", "@SUM(A1)", " =1", "\t=1", "|calc", "%x"] {
            assert!(cell(bad).trim_start_matches('"').starts_with('\''), "{bad}");
        }
        assert_eq!(cell("Hola, \"tú\""), "\"Hola, \"\"tú\"\"\"");
        assert_eq!(cell("normal"), "normal");
    }

    #[test]
    fn lists_from_other_tools() {
        let text = "\"Track URI\",\"Track Name\",\"Artist Name(s)\",\"Track Duration (ms)\"\n\
                    \"spotify:track:1\",\"Uno, dos\",\"Ana;Eva\",\"183000\"\n\n\"x\",\"\",\"y\",\"1\"\n";
        let read = from_csv(text, "x".into()).unwrap();
        assert_eq!(read.songs.len(), 1);
        assert_eq!(
            (read.songs[0].title.as_str(), read.songs[0].dur_ms),
            ("Uno, dos", 183_000)
        );
        assert!(read.songs[0].track.is_none());
        let read = from_csv("Título;Artista\nRío;Ana", "x".into()).unwrap();
        assert_eq!(read.songs[0].artist, "Ana");
        assert!(from_csv("a,b\n1,2", "x".into()).is_err());
        let read = from_m3u8(
            "#EXTM3U\n#EXTINF:12,Ana - Río\nC:\\m\\rio.mp3\nmi_disco/Eva - Mar.ogg\n",
            "x".into(),
        );
        assert_eq!(read.songs[0].path.as_deref(), Some("C:\\m\\rio.mp3"));
        assert_eq!(
            (read.songs[1].artist.as_str(), read.songs[1].title.as_str()),
            ("Eva", "Mar")
        );
        assert!(from_json("{}", "x".into()).is_err());
    }

    #[test]
    fn a_long_list_goes_out_whole_and_comes_back() {
        let db = Db::memory();
        let tracks: Vec<Track> = (0..1_050)
            .map(|i| song(&format!("L{i}"), &format!("Tema {i}"), "Ana"))
            .collect();
        let list = db.create_playlist("Larga", &tracks).unwrap().id;
        let folder = std::env::temp_dir().join(format!("lily-listas-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for format in [Format::Json, Format::M3u8, Format::Csv] {
            let path = folder.join("lista").to_string_lossy().into_owned();
            let Answer::Exported { path, count } = export(&db, list, format, &path).unwrap() else {
                panic!()
            };
            assert_eq!(count, 1_050);
            back(read_file(&path).unwrap(), &tracks);
        }
        // Solo quedan las tres: ningún borrador.
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn short_songs_keep_their_length() {
        let mut short = song("S", "Sintonía", "Ana");
        short.dur_ms = 5_000;
        let mut out = Vec::new();
        let mut sheet = Sheet::new(&mut out, Format::Csv, "x").unwrap();
        sheet.row(&short, None).unwrap();
        sheet.end().unwrap();
        let text = String::from_utf8(out).unwrap();
        let read = from_csv(text.trim_start_matches('\u{feff}'), "x".into()).unwrap();
        assert_eq!(read.songs[0].dur_ms, 5_000);
        for (text, ms) in [
            ("5", 5_000),
            ("183000", 183_000),
            ("3:25", 205_000),
            ("1:00:01", 3_601_000),
            ("3:x", 0),
            ("9999999999999999999:59", 0),
            ("", 0),
        ] {
            assert_eq!(length(text), ms, "{text}");
        }
    }

    #[test]
    fn repeated_songs_across_sources() {
        let mut other = song("77", "Río (Official Video)", "Ana");
        other.source = Source::Jamendo;
        other.dur_ms = 203_000;
        let mut long = song("L", "Río", "Ana");
        long.dur_ms = 400_000;
        let list = [
            song("A", "Río", "Ana"),
            song("B", "Mar", "Ana"),
            other,
            song("D", "Río (Live)", "Ana"),
            long,
            song("A", "Río", "Ana"),
        ];
        let mut same = Duplicates::default();
        list.iter().for_each(|t| same.push(t));
        assert_eq!(same.groups(), [vec![0, 2, 5]]);
    }
}
