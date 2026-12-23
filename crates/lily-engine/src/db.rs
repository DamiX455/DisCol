//! La biblioteca en SQLite: historial, favoritas, listas, letras y la música
//! de las carpetas del usuario. Se lee por páginas y con poca memoria.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use lily_proto::{
    Code, Fault, LyricHit, MAX_PAGE, MAX_TRACKS, Playlist, Source, Stats, Top, TopTrack, Track,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::net::Result;
use crate::text;

pub struct Db(Mutex<Connection>);

/// Canciones de una lista, como mucho.
const MAX_LIST: u32 = 10_000;
/// Listas, como mucho.
const MAX_LISTS: u32 = 1_000;

const SCHEMA: &str = "
CREATE TABLE tracks(
  id INTEGER PRIMARY KEY,
  source TEXT NOT NULL, sid TEXT NOT NULL,
  title TEXT NOT NULL, artist TEXT NOT NULL, album TEXT NOT NULL,
  dur_ms INTEGER NOT NULL, art TEXT NOT NULL, genre TEXT NOT NULL, link TEXT NOT NULL,
  find TEXT NOT NULL, lufs REAL,
  path TEXT, folder INTEGER, modified INTEGER,
  UNIQUE(source, sid)
);
CREATE INDEX local ON tracks(folder, artist, album, title) WHERE folder IS NOT NULL;
CREATE TABLE plays(id INTEGER PRIMARY KEY, track INTEGER NOT NULL, at INTEGER NOT NULL, ms INTEGER NOT NULL);
CREATE INDEX plays_at ON plays(at);
CREATE INDEX plays_track ON plays(track, at);
CREATE TABLE favorites(track INTEGER PRIMARY KEY, at INTEGER NOT NULL);
CREATE TABLE playlists(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, at INTEGER NOT NULL);
CREATE TABLE items(playlist INTEGER NOT NULL, pos INTEGER NOT NULL, track INTEGER NOT NULL,
  PRIMARY KEY(playlist, pos)) WITHOUT ROWID;
CREATE TABLE lyrics(track INTEGER PRIMARY KEY, synced TEXT NOT NULL, plain TEXT NOT NULL,
  instrumental INTEGER NOT NULL);
CREATE VIRTUAL TABLE words USING fts5(line, tokenize='unicode61 remove_diacritics 2');
CREATE TABLE folders(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE);
PRAGMA user_version=1;
";

const COLUMNS: &str = "t.source,t.sid,t.title,t.artist,t.album,t.dur_ms,t.art,t.genre,t.link";

fn disk(error: rusqlite::Error) -> Fault {
    match error {
        rusqlite::Error::QueryReturnedNoRows => {
            Fault::new(Code::NotFound, "No está en la biblioteca.")
        }
        _ => Fault::new(Code::Disk, "No se pudo leer o guardar la biblioteca."),
    }
}

fn track(row: &Row) -> rusqlite::Result<Option<Track>> {
    let source: String = row.get(0)?;
    Ok(Source::from_name(&source).and_then(|source| {
        Some(Track {
            source,
            id: row.get(1).ok()?,
            title: row.get(2).ok()?,
            artist: row.get(3).ok()?,
            album: row.get(4).ok()?,
            dur_ms: row.get::<_, i64>(5).ok()?.max(0) as u64,
            art: row.get(6).ok()?,
            genre: row.get(7).ok()?,
            link: row.get(8).ok()?,
        })
    }))
}

/// Una canción de una carpeta del usuario.
pub struct LocalFile {
    pub track: Track,
    pub path: PathBuf,
    pub modified: i64,
}

pub struct Lyrics {
    pub synced: String,
    pub plain: String,
    pub instrumental: bool,
}

pub fn unix() -> i64 {
    std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |d| d.as_secs() as i64)
}

impl Db {
    /// Abre o crea la biblioteca. Si el archivo está roto, lo aparta y
    /// empieza otra: devuelve `true`.
    pub fn open(path: &Path) -> Result<(Self, bool)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|_| Fault::new(Code::Disk, "No se pudo crear la carpeta de la música."))?;
        }
        match Self::try_open(Connection::open(path).map_err(disk)?) {
            Ok(db) => Ok((db, false)),
            Err(rusqlite::Error::SqliteFailure(e, _))
                if matches!(
                    e.code,
                    rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt
                ) =>
            {
                let aside = path.with_extension(format!("rota-{}.db", unix()));
                std::fs::rename(path, aside)
                    .map_err(|_| Fault::new(Code::Disk, "La biblioteca está dañada."))?;
                let db = Self::try_open(Connection::open(path).map_err(disk)?).map_err(disk)?;
                Ok((db, true))
            }
            Err(e) => Err(disk(e)),
        }
    }

    pub fn memory() -> Self {
        Self::try_open(Connection::open_in_memory().expect("SQLite")).expect("esquema")
    }

    fn try_open(conn: Connection) -> rusqlite::Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(3))?;
        // 256 KB de páginas: la biblioteca se lee poco y del disco.
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-256;
             PRAGMA mmap_size=0; PRAGMA journal_size_limit=1048576; PRAGMA trusted_schema=OFF;",
        )?;
        conn.set_prepared_statement_cache_capacity(4);
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version == 0 {
            conn.execute_batch(&format!("BEGIN;{SCHEMA}COMMIT;"))?;
        }
        Ok(Self(Mutex::new(conn)))
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Guarda la canción y da su número. Los datos nuevos mandan, salvo los
    /// vacíos y los de la música local, que salen del archivo.
    fn put(conn: &Connection, t: &Track) -> Result<i64> {
        let t = t
            .clone()
            .clean()
            .ok_or_else(|| Fault::new(Code::Invalid, "Esa canción no es válida."))?;
        let found: Option<i64> = conn
            .query_row(
                "SELECT id FROM tracks WHERE source=?1 AND sid=?2",
                params![t.source.name(), t.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(disk)?;
        if t.source == Source::Local {
            return found
                .ok_or_else(|| Fault::new(Code::NotFound, "Ese archivo no está en tu música."));
        }
        let find = text::fold(&format!("{} {} {}", t.title, t.artist, t.album));
        match found {
            Some(id) => {
                conn.execute(
                    "UPDATE tracks SET title=iif(?2='',title,?2), artist=iif(?3='',artist,?3),
                     album=iif(?4='',album,?4), dur_ms=iif(?5=0,dur_ms,?5), art=iif(?6='',art,?6),
                     genre=iif(?7='',genre,?7), link=iif(?8='',link,?8), find=iif(?2='',find,?9) WHERE id=?1",
                    params![id, t.title, t.artist, t.album, t.dur_ms as i64, t.art, t.genre, t.link, find],
                )
                .map_err(disk)?;
                Ok(id)
            }
            None => {
                conn.execute(
                    "INSERT INTO tracks(source,sid,title,artist,album,dur_ms,art,genre,link,find)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    params![
                        t.source.name(),
                        t.id,
                        t.title,
                        t.artist,
                        t.album,
                        t.dur_ms as i64,
                        t.art,
                        t.genre,
                        t.link,
                        find
                    ],
                )
                .map_err(disk)?;
                Ok(conn.last_insert_rowid())
            }
        }
    }

    fn id(conn: &Connection, t: &Track) -> Option<i64> {
        conn.query_row(
            "SELECT id FROM tracks WHERE source=?1 AND sid=?2",
            params![t.source.name(), t.id],
            |r| r.get(0),
        )
        .ok()
    }

    fn list(conn: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Track>> {
        let mut query = conn.prepare(sql).map_err(disk)?;
        let rows = query.query_map(args, track).map_err(disk)?;
        rows.filter_map(|r| r.transpose())
            .collect::<rusqlite::Result<_>>()
            .map_err(disk)
    }

    fn count(conn: &Connection, sql: &str) -> u32 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0)
    }

    // ---- Historial y resumen

    pub fn add_play(&self, t: &Track, at: i64, ms: u64) -> Result<()> {
        let conn = self.lock();
        let id = Self::put(&conn, t)?;
        conn.execute(
            "INSERT INTO plays(track,at,ms) VALUES(?1,?2,?3)",
            params![id, at, ms as i64],
        )
        .map_err(disk)?;
        Ok(())
    }

    pub fn history(&self, offset: u32, limit: u32) -> Result<(Vec<Track>, u32)> {
        let conn = self.lock();
        let tracks = Self::list(
            &conn,
            &format!(
                "SELECT {COLUMNS} FROM (SELECT track, max(at) AS last FROM plays GROUP BY track) p
                 JOIN tracks t ON t.id=p.track ORDER BY p.last DESC, t.id DESC LIMIT ?1 OFFSET ?2"
            ),
            params![limit.min(MAX_PAGE), offset],
        )?;
        Ok((
            tracks,
            Self::count(&conn, "SELECT count(DISTINCT track) FROM plays"),
        ))
    }

    pub fn clear_history(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute_batch("DELETE FROM plays;").map_err(disk)?;
        Self::sweep(&conn)
    }

    /// Olvida las canciones que ya no usa nadie, con sus letras.
    fn sweep(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "DELETE FROM tracks WHERE folder IS NULL
               AND id NOT IN (SELECT track FROM plays) AND id NOT IN (SELECT track FROM favorites)
               AND id NOT IN (SELECT track FROM items) AND id NOT IN (SELECT track FROM lyrics);",
        )
        .map_err(disk)
    }

    pub fn stats(&self, year: i32, month: u32) -> Result<Stats> {
        if !(1..=12).contains(&month) || !(1970..=9999).contains(&year) {
            return Err(Fault::new(Code::Invalid, "Ese mes no existe."));
        }
        let conn = self.lock();
        // Los límites del mes, en la hora de este equipo.
        let edge = |y: i32, m: u32| -> Result<i64> {
            conn.query_row(
                "SELECT unixepoch(?1,'utc')",
                [format!("{y:04}-{m:02}-01 00:00:00")],
                |r| r.get(0),
            )
            .map_err(disk)
        };
        let from = edge(year, month)?;
        let to = if month == 12 {
            edge(year + 1, 1)?
        } else {
            edge(year, month + 1)?
        };
        let mut stats = Stats {
            year,
            month,
            hours: vec![0; 24],
            ..Default::default()
        };
        conn.query_row(
            "SELECT count(*), coalesce(sum(p.ms),0), count(DISTINCT p.track),
                    count(DISTINCT iif(t.source='radio' OR t.artist='',NULL,lower(t.artist))),
                    count(DISTINCT date(p.at,'unixepoch','localtime'))
             FROM plays p JOIN tracks t ON t.id=p.track WHERE p.at>=?1 AND p.at<?2",
            [from, to],
            |r| {
                stats.plays = r.get(0)?;
                stats.listened_ms = r.get::<_, i64>(1)?.max(0) as u64;
                stats.tracks = r.get(2)?;
                stats.artists = r.get(3)?;
                stats.days = r.get(4)?;
                Ok(())
            },
        )
        .map_err(disk)?;
        let mut query = conn
            .prepare(&format!(
                "SELECT {COLUMNS}, count(*), sum(p.ms) FROM plays p JOIN tracks t ON t.id=p.track
                 WHERE p.at>=?1 AND p.at<?2 GROUP BY t.id ORDER BY 10 DESC, 11 DESC LIMIT 20"
            ))
            .map_err(disk)?;
        let rows = query
            .query_map([from, to], |r| {
                Ok(track(r)?.map(|track| TopTrack {
                    track,
                    plays: r.get(9).unwrap_or(0),
                    listened_ms: r.get::<_, i64>(10).unwrap_or(0).max(0) as u64,
                }))
            })
            .map_err(disk)?;
        stats.top_tracks = rows
            .filter_map(|r| r.transpose())
            .collect::<rusqlite::Result<_>>()
            .map_err(disk)?;
        drop(query);
        let top = |field: &str| -> Result<Vec<Top>> {
            let mut query = conn
                .prepare(&format!(
                    "SELECT t.{field}, count(*), sum(p.ms) FROM plays p JOIN tracks t ON t.id=p.track
                     WHERE p.at>=?1 AND p.at<?2 AND t.{field}<>'' AND (t.source<>'radio' OR '{field}'='genre')
                     GROUP BY lower(t.{field}) ORDER BY 3 DESC LIMIT 10"
                ))
                .map_err(disk)?;
            let rows = query
                .query_map([from, to], |r| {
                    Ok(Top {
                        name: r.get(0)?,
                        plays: r.get(1)?,
                        listened_ms: r.get::<_, i64>(2)?.max(0) as u64,
                    })
                })
                .map_err(disk)?;
            rows.collect::<rusqlite::Result<_>>().map_err(disk)
        };
        stats.top_artists = top("artist")?;
        stats.top_genres = top("genre")?;
        let mut query = conn
            .prepare(
                "SELECT cast(strftime('%H',at,'unixepoch','localtime') AS INTEGER), sum(ms) FROM plays
                 WHERE at>=?1 AND at<?2 GROUP BY 1",
            )
            .map_err(disk)?;
        let rows = query
            .query_map([from, to], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(disk)?;
        for (hour, ms) in rows.flatten() {
            if let Some(slot) = stats.hours.get_mut(hour.max(0) as usize) {
                *slot = ms.max(0) as u64;
            }
        }
        Ok(stats)
    }

    // ---- Favoritas

    pub fn favorite(&self, t: &Track, on: bool) -> Result<()> {
        let conn = self.lock();
        if on {
            let id = Self::put(&conn, t)?;
            conn.execute(
                "INSERT OR IGNORE INTO favorites VALUES(?1,?2)",
                params![id, unix()],
            )
            .map_err(disk)?;
        } else if let Some(id) = Self::id(&conn, t) {
            conn.execute("DELETE FROM favorites WHERE track=?1", [id])
                .map_err(disk)?;
        }
        Ok(())
    }

    pub fn favorites(&self, offset: u32, limit: u32) -> Result<(Vec<Track>, u32)> {
        let conn = self.lock();
        let tracks = Self::list(
            &conn,
            &format!(
                "SELECT {COLUMNS} FROM favorites f JOIN tracks t ON t.id=f.track
                 ORDER BY f.at DESC, t.id DESC LIMIT ?1 OFFSET ?2"
            ),
            params![limit.min(MAX_PAGE), offset],
        )?;
        Ok((tracks, Self::count(&conn, "SELECT count(*) FROM favorites")))
    }

    pub fn is_favorite(&self, tracks: &[Track]) -> Vec<bool> {
        let conn = self.lock();
        let one = |t: &Track| -> bool {
            conn.query_row(
                "SELECT 1 FROM favorites f JOIN tracks t ON t.id=f.track WHERE t.source=?1 AND t.sid=?2",
                params![t.source.name(), t.id],
                |_| Ok(()),
            )
            .is_ok()
        };
        tracks.iter().map(one).collect()
    }

    // ---- Listas

    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        let conn = self.lock();
        let mut query = conn
            .prepare(
                "SELECT l.id, l.name, count(t.id), coalesce(sum(t.dur_ms),0) FROM playlists l
                 LEFT JOIN items i ON i.playlist=l.id LEFT JOIN tracks t ON t.id=i.track
                 GROUP BY l.id ORDER BY l.name COLLATE NOCASE, l.id",
            )
            .map_err(disk)?;
        let rows = query.query_map([], playlist).map_err(disk)?;
        rows.collect::<rusqlite::Result<_>>().map_err(disk)
    }

    fn playlist(conn: &Connection, id: i64) -> Result<Playlist> {
        conn.query_row(
            "SELECT l.id, l.name, count(t.id), coalesce(sum(t.dur_ms),0) FROM playlists l
             LEFT JOIN items i ON i.playlist=l.id LEFT JOIN tracks t ON t.id=i.track
             WHERE l.id=?1 GROUP BY l.id",
            [id],
            playlist,
        )
        .optional()
        .map_err(disk)?
        .ok_or_else(|| Fault::new(Code::NotFound, "Esa lista ya no existe."))
    }

    pub fn playlist_name(&self, id: i64) -> Result<String> {
        Ok(Self::playlist(&self.lock(), id)?.name)
    }

    pub fn create_playlist(&self, name: &str, tracks: &[Track]) -> Result<Playlist> {
        let name = list_name(name)?;
        let mut conn = self.lock();
        if Self::count(&conn, "SELECT count(*) FROM playlists") >= MAX_LISTS {
            return Err(Fault::new(Code::Invalid, "Ya hay demasiadas listas."));
        }
        let tx = conn.transaction().map_err(disk)?;
        tx.execute(
            "INSERT INTO playlists(name,at) VALUES(?1,?2)",
            params![name, unix()],
        )
        .map_err(disk)?;
        let id = tx.last_insert_rowid();
        Self::append(&tx, id, tracks)?;
        let list = Self::playlist(&tx, id)?;
        tx.commit().map_err(disk)?;
        Ok(list)
    }

    fn append(conn: &Connection, id: i64, tracks: &[Track]) -> Result<()> {
        let mut pos: u32 = conn
            .query_row(
                "SELECT coalesce(max(pos)+1,0) FROM items WHERE playlist=?1",
                [id],
                |r| r.get(0),
            )
            .map_err(disk)?;
        for t in tracks {
            if pos >= MAX_LIST {
                return Err(Fault::new(Code::Invalid, "La lista está llena."));
            }
            // Una canción local que ya no está no impide añadir las demás.
            let track = match Self::put(conn, t) {
                Ok(track) => track,
                Err(fault) if fault.code == Code::Disk => return Err(fault),
                Err(_) => continue,
            };
            conn.execute(
                "INSERT INTO items VALUES(?1,?2,?3)",
                params![id, pos, track],
            )
            .map_err(disk)?;
            pos += 1;
        }
        Ok(())
    }

    pub fn add_to_playlist(&self, id: i64, tracks: &[Track]) -> Result<Playlist> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(disk)?;
        Self::playlist(&tx, id)?;
        Self::append(&tx, id, tracks)?;
        let list = Self::playlist(&tx, id)?;
        tx.commit().map_err(disk)?;
        Ok(list)
    }

    pub fn playlist_tracks(&self, id: i64, offset: u32, limit: u32) -> Result<(Vec<Track>, u32)> {
        let conn = self.lock();
        let list = Self::playlist(&conn, id)?;
        let tracks = Self::list(
            &conn,
            &format!(
                "SELECT {COLUMNS} FROM items i JOIN tracks t ON t.id=i.track
                 WHERE i.playlist=?1 ORDER BY i.pos LIMIT ?2 OFFSET ?3"
            ),
            params![id, limit.min(MAX_TRACKS as u32), offset],
        )?;
        Ok((tracks, list.count))
    }

    pub fn rename_playlist(&self, id: i64, name: &str) -> Result<()> {
        let name = list_name(name)?;
        let changed = self
            .lock()
            .execute(
                "UPDATE playlists SET name=?2 WHERE id=?1",
                params![id, name],
            )
            .map_err(disk)?;
        if changed == 0 {
            return Err(Fault::new(Code::NotFound, "Esa lista ya no existe."));
        }
        Ok(())
    }

    pub fn delete_playlist(&self, id: i64) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(disk)?;
        tx.execute("DELETE FROM items WHERE playlist=?1", [id])
            .map_err(disk)?;
        tx.execute("DELETE FROM playlists WHERE id=?1", [id])
            .map_err(disk)?;
        Self::sweep(&tx)?;
        tx.commit().map_err(disk)
    }

    /// Cambia el orden de la lista entera con `edit`, que recibe los números
    /// de sus canciones.
    fn reorder(&self, id: i64, edit: impl FnOnce(&mut Vec<i64>) -> Result<()>) -> Result<Playlist> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(disk)?;
        Self::playlist(&tx, id)?;
        let mut order: Vec<i64> = {
            let mut query = tx
                .prepare("SELECT track FROM items WHERE playlist=?1 ORDER BY pos")
                .map_err(disk)?;
            let rows = query.query_map([id], |r| r.get(0)).map_err(disk)?;
            rows.collect::<rusqlite::Result<_>>().map_err(disk)?
        };
        edit(&mut order)?;
        tx.execute("DELETE FROM items WHERE playlist=?1", [id])
            .map_err(disk)?;
        {
            let mut insert = tx
                .prepare("INSERT INTO items VALUES(?1,?2,?3)")
                .map_err(disk)?;
            for (pos, track) in order.iter().enumerate() {
                insert
                    .execute(params![id, pos as i64, track])
                    .map_err(disk)?;
            }
        }
        Self::sweep(&tx)?;
        let list = Self::playlist(&tx, id)?;
        tx.commit().map_err(disk)?;
        Ok(list)
    }

    pub fn remove_from_playlist(&self, id: i64, positions: &[u32]) -> Result<Playlist> {
        self.reorder(id, |order| {
            let mut at = 0;
            order.retain(|_| {
                at += 1;
                !positions.contains(&(at - 1))
            });
            Ok(())
        })
    }

    pub fn move_in_playlist(&self, id: i64, from: u32, to: u32) -> Result<Playlist> {
        self.reorder(id, |order| {
            let (from, to) = (from as usize, to as usize);
            if from >= order.len() || to >= order.len() {
                return Err(Fault::new(Code::Invalid, "Esa posición no existe."));
            }
            let track = order.remove(from);
            order.insert(to, track);
            Ok(())
        })
    }

    // ---- Letras

    pub fn lyrics(&self, t: &Track) -> Option<Lyrics> {
        let conn = self.lock();
        let id = Self::id(&conn, t)?;
        conn.query_row(
            "SELECT synced,plain,instrumental FROM lyrics WHERE track=?1",
            [id],
            |r| {
                Ok(Lyrics {
                    synced: r.get(0)?,
                    plain: r.get(1)?,
                    instrumental: r.get(2)?,
                })
            },
        )
        .ok()
    }

    pub fn save_lyrics(&self, t: &Track, l: &Lyrics) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(disk)?;
        let id = Self::put(&tx, t)?;
        tx.execute(
            "INSERT OR REPLACE INTO lyrics VALUES(?1,?2,?3,?4)",
            params![id, l.synced, l.plain, l.instrumental],
        )
        .map_err(disk)?;
        tx.execute("DELETE FROM words WHERE rowid=?1", [id])
            .map_err(disk)?;
        tx.execute(
            "INSERT INTO words(rowid,line) VALUES(?1,?2)",
            params![id, l.plain],
        )
        .map_err(disk)?;
        tx.commit().map_err(disk)
    }

    /// Canciones con letra guardada que contienen `fragment`: primero las que
    /// lo llevan seguido, luego las que tienen todas sus palabras.
    pub fn search_lyrics(&self, fragment: &str) -> Result<Vec<LyricHit>> {
        let folded = text::fold(fragment);
        let words: Vec<&str> = folded
            .split(' ')
            .filter(|w| !w.is_empty())
            .take(16)
            .collect();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock();
        let mut hits: Vec<LyricHit> = Vec::new();
        let phrase = format!("\"{}\"", words.join(" "));
        let all = words
            .iter()
            .map(|w| format!("\"{w}\""))
            .collect::<Vec<_>>()
            .join(" ");
        for question in [phrase, all] {
            let mut query = conn
                .prepare(&format!(
                    "SELECT {COLUMNS}, w.line FROM words w JOIN tracks t ON t.id=w.rowid
                     WHERE words MATCH ?1 ORDER BY rank LIMIT 20"
                ))
                .map_err(disk)?;
            let rows = query
                .query_map([question], |r| Ok((track(r)?, r.get::<_, String>(9)?)))
                .map_err(disk)?;
            for (track, plain) in rows.flatten() {
                let Some(track) = track else { continue };
                if hits.len() < 20
                    && !hits
                        .iter()
                        .any(|h| h.track.as_ref().is_some_and(|t| t.same(&track)))
                {
                    hits.push(LyricHit {
                        title: track.title.clone(),
                        artist: track.artist.clone(),
                        album: track.album.clone(),
                        dur_ms: track.dur_ms,
                        line: crate::lyrics::line_with(&plain, &folded),
                        track: Some(track),
                    });
                }
            }
        }
        Ok(hits)
    }

    // ---- Volumen medido

    pub fn lufs(&self, t: &Track) -> Option<f32> {
        let conn = self.lock();
        conn.query_row(
            "SELECT lufs FROM tracks WHERE source=?1 AND sid=?2",
            params![t.source.name(), t.id],
            |r| r.get::<_, Option<f64>>(0),
        )
        .ok()?
        .map(|v| v as f32)
    }

    pub fn save_lufs(&self, t: &Track, lufs: f32) {
        // Solo de lo que ya está en la biblioteca: no es motivo para guardarla.
        let _ = self.lock().execute(
            "UPDATE tracks SET lufs=?3 WHERE source=?1 AND sid=?2",
            params![t.source.name(), t.id, f64::from(lufs)],
        );
    }

    // ---- Música local

    pub fn folders(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut query = conn
            .prepare("SELECT path FROM folders ORDER BY path")
            .map_err(disk)?;
        let rows = query.query_map([], |r| r.get(0)).map_err(disk)?;
        rows.collect::<rusqlite::Result<_>>().map_err(disk)
    }

    pub fn add_folder(&self, path: &str) -> Result<i64> {
        let conn = self.lock();
        conn.execute("INSERT OR IGNORE INTO folders(path) VALUES(?1)", [path])
            .map_err(disk)?;
        conn.query_row("SELECT id FROM folders WHERE path=?1", [path], |r| r.get(0))
            .map_err(disk)
    }

    pub fn forget_folder(&self, path: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(disk)?;
        let id: i64 = tx
            .query_row("SELECT id FROM folders WHERE path=?1", [path], |r| r.get(0))
            .optional()
            .map_err(disk)?
            .ok_or_else(|| Fault::new(Code::NotFound, "Esa carpeta no está añadida."))?;
        // Sin carpeta ni ruta ya no se pueden abrir; en las listas se quedan
        // los nombres, por si vuelve.
        tx.execute(
            "UPDATE tracks SET folder=NULL, path=NULL, modified=NULL WHERE folder=?1",
            [id],
        )
        .map_err(disk)?;
        tx.execute("DELETE FROM folders WHERE id=?1", [id])
            .map_err(disk)?;
        Self::sweep(&tx)?;
        tx.commit().map_err(disk)
    }

    /// Fecha del archivo guardada la última vez, si no ha cambiado de carpeta.
    pub fn local_modified(&self, sid: &str) -> Option<i64> {
        let conn = self.lock();
        conn.query_row(
            "SELECT modified FROM tracks WHERE source='local' AND sid=?1 AND path IS NOT NULL",
            [sid],
            |r| r.get(0),
        )
        .ok()
    }

    pub fn save_local(&self, folder: i64, files: &[LocalFile]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(disk)?;
        for f in files {
            let Some(t) = f.track.clone().clean() else {
                continue;
            };
            let find = text::fold(&format!("{} {} {}", t.title, t.artist, t.album));
            tx.execute(
                "INSERT INTO tracks(source,sid,title,artist,album,dur_ms,art,genre,link,find,path,folder,modified)
                 VALUES('local',?1,?2,?3,?4,?5,'',?6,'',?7,?8,?9,?10)
                 ON CONFLICT(source,sid) DO UPDATE SET title=excluded.title, artist=excluded.artist,
                   album=excluded.album, dur_ms=excluded.dur_ms, genre=excluded.genre, find=excluded.find,
                   path=excluded.path, folder=excluded.folder, modified=excluded.modified, lufs=NULL",
                params![
                    t.id, t.title, t.artist, t.album, t.dur_ms as i64, t.genre, find,
                    f.path.to_string_lossy(), folder, f.modified
                ],
            )
            .map_err(disk)?;
        }
        tx.commit().map_err(disk)
    }

    /// Quita de la carpeta los archivos que ya no existen.
    pub fn prune_local(&self, folder: i64) -> Result<()> {
        let gone: Vec<i64> = {
            let conn = self.lock();
            let mut query = conn
                .prepare("SELECT id, path FROM tracks WHERE folder=?1")
                .map_err(disk)?;
            let rows = query
                .query_map([folder], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(disk)?;
            rows.flatten()
                .filter(|(_, path)| !Path::new(path).is_file())
                .map(|(id, _)| id)
                .collect()
        };
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(disk)?;
        for id in gone {
            tx.execute(
                "UPDATE tracks SET folder=NULL, path=NULL, modified=NULL WHERE id=?1",
                [id],
            )
            .map_err(disk)?;
        }
        Self::sweep(&tx)?;
        tx.commit().map_err(disk)
    }

    pub fn local(&self, sid: &str) -> Result<(Track, PathBuf)> {
        let conn = self.lock();
        let found = conn
            .query_row(
                &format!("SELECT {COLUMNS}, t.path FROM tracks t WHERE source='local' AND sid=?1 AND path IS NOT NULL"),
                [sid],
                |r| Ok((track(r)?, r.get::<_, String>(9)?)),
            )
            .optional()
            .map_err(disk)?;
        match found {
            Some((Some(track), path)) => Ok((track, path.into())),
            _ => Err(Fault::new(
                Code::NotFound,
                "Ese archivo ya no está en tu música.",
            )),
        }
    }

    /// La canción local guardada con esta ruta exacta.
    pub fn local_by_path(&self, path: &str) -> Option<Track> {
        let conn = self.lock();
        conn.query_row(
            &format!("SELECT {COLUMNS} FROM tracks t WHERE source='local' AND path=?1"),
            [path],
            track,
        )
        .ok()
        .flatten()
    }

    pub fn known(&self, source: Source, sid: &str) -> Option<Track> {
        let conn = self.lock();
        conn.query_row(
            &format!("SELECT {COLUMNS} FROM tracks t WHERE source=?1 AND sid=?2"),
            [source.name(), sid],
            track,
        )
        .ok()
        .flatten()
    }

    pub fn all_local(&self, offset: u32, limit: u32) -> Result<(Vec<Track>, u32)> {
        let conn = self.lock();
        let tracks = Self::list(
            &conn,
            &format!(
                "SELECT {COLUMNS} FROM tracks t WHERE folder IS NOT NULL
                 ORDER BY artist COLLATE NOCASE, album COLLATE NOCASE, title COLLATE NOCASE, id LIMIT ?1 OFFSET ?2"
            ),
            params![limit.min(MAX_PAGE), offset],
        )?;
        Ok((
            tracks,
            Self::count(
                &conn,
                "SELECT count(*) FROM tracks WHERE folder IS NOT NULL",
            ),
        ))
    }

    pub fn search_local(&self, query: &str, limit: u32, offset: u32) -> Result<Vec<Track>> {
        let folded = text::fold(query);
        let mut words = folded
            .split(' ')
            .filter(|w| !w.is_empty())
            .map(|w| format!("%{w}%"));
        // `fold` ya quitó `%` y `_`: no hay comodines de fuera.
        let mut next = || words.next().unwrap_or_else(|| "%".into());
        let args = params![next(), next(), next(), next(), limit, offset];
        if folded.is_empty() {
            return Ok(Vec::new());
        }
        Self::list(
            &self.lock(),
            &format!(
                "SELECT {COLUMNS} FROM tracks t WHERE folder IS NOT NULL AND find LIKE ?1 AND find LIKE ?2
                 AND find LIKE ?3 AND find LIKE ?4 ORDER BY title COLLATE NOCASE, id LIMIT ?5 OFFSET ?6"
            ),
            args,
        )
    }
}

fn playlist(r: &Row) -> rusqlite::Result<Playlist> {
    Ok(Playlist {
        id: r.get(0)?,
        name: r.get(1)?,
        count: r.get(2)?,
        dur_ms: r.get::<_, i64>(3)?.max(0) as u64,
    })
}

fn list_name(name: &str) -> Result<String> {
    let name = lily_proto::plain(name, 120);
    if name.is_empty() {
        return Err(Fault::new(Code::Invalid, "La lista necesita un nombre."));
    }
    Ok(name)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn song(id: &str, title: &str, artist: &str) -> Track {
        Track {
            source: Source::Audius,
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            dur_ms: 200_000,
            art: String::new(),
            genre: "Pop".into(),
            link: String::new(),
        }
    }
    fn titles(tracks: &[Track]) -> Vec<&str> {
        tracks.iter().map(|t| t.title.as_str()).collect()
    }

    #[test]
    fn playlists_keep_their_order() {
        let db = Db::memory();
        let all: Vec<Track> = ["A", "B", "C", "D"]
            .iter()
            .map(|t| song(t, t, "X"))
            .collect();
        let list = db.create_playlist("  Mi\nlista ", &all[..3]).unwrap();
        assert_eq!(
            (list.name.as_str(), list.count, list.dur_ms),
            ("Mi lista", 3, 600_000)
        );
        db.add_to_playlist(list.id, &all[3..]).unwrap();
        db.move_in_playlist(list.id, 3, 0).unwrap();
        assert_eq!(
            titles(&db.playlist_tracks(list.id, 0, 10).unwrap().0),
            ["D", "A", "B", "C"]
        );
        assert_eq!(db.remove_from_playlist(list.id, &[0, 2]).unwrap().count, 2);
        let (page, total) = db.playlist_tracks(list.id, 1, 1).unwrap();
        assert_eq!((titles(&page), total), (vec!["C"], 2));
        assert!(db.move_in_playlist(list.id, 0, 9).is_err());
        assert_eq!(db.playlists().unwrap().len(), 1);
        db.delete_playlist(list.id).unwrap();
        assert_eq!(
            db.playlist_tracks(list.id, 0, 1).unwrap_err().code,
            Code::NotFound
        );
        assert_eq!(
            db.create_playlist(" ", &[]).unwrap_err().code,
            Code::Invalid
        );
        // Sin usos, tampoco quedan canciones sueltas.
        assert_eq!(Db::count(&db.lock(), "SELECT count(*) FROM tracks"), 0);
    }

    #[test]
    fn history_favorites_and_month() {
        let db = Db::memory();
        let noon = |d: u32| -> i64 {
            db.lock()
                .query_row(
                    "SELECT unixepoch(?1,'utc')",
                    [format!("2026-12-{d:02} 12:30:00")],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let (a, b) = (song("A", "Uno", "Ana"), song("B", "Dos", "Eva"));
        for (t, day, ms) in [(&a, 1, 100_000), (&b, 1, 50_000), (&a, 31, 200_000)] {
            db.add_play(t, noon(day), ms).unwrap();
        }
        // Enero no entra en diciembre.
        db.add_play(&b, noon(31) + 86_400, 1).unwrap();
        let (history, total) = db.history(0, 10).unwrap();
        assert_eq!((titles(&history), total), (vec!["Dos", "Uno"], 2));
        let s = db.stats(2026, 12).unwrap();
        assert_eq!(
            (s.plays, s.listened_ms, s.tracks, s.artists, s.days),
            (3, 350_000, 2, 2, 2)
        );
        assert_eq!(
            (s.top_tracks[0].track.title.as_str(), s.top_tracks[0].plays),
            ("Uno", 2)
        );
        assert_eq!(
            (s.top_artists[0].name.as_str(), s.top_genres[0].plays),
            ("Ana", 3)
        );
        assert_eq!(s.hours[12], 350_000);
        assert_eq!(db.stats(2026, 11).unwrap().plays, 0);
        assert!(db.stats(2026, 13).is_err());

        db.favorite(&a, true).unwrap();
        db.favorite(&a, true).unwrap();
        assert_eq!(db.is_favorite(&[b.clone(), a.clone()]), [false, true]);
        assert_eq!(db.favorites(0, 10).unwrap().1, 1);
        db.clear_history().unwrap();
        assert_eq!(db.history(0, 10).unwrap().1, 0);
        // La favorita sigue aunque se borre el historial.
        assert_eq!(titles(&db.favorites(0, 10).unwrap().0), ["Uno"]);
        db.favorite(&a, false).unwrap();
        assert_eq!(db.favorites(0, 10).unwrap().1, 0);
    }

    #[test]
    fn lyrics_by_fragment() {
        let db = Db::memory();
        let l = |plain: &str| Lyrics {
            synced: String::new(),
            plain: plain.into(),
            instrumental: false,
        };
        db.save_lyrics(
            &song("A", "Uno", "Ana"),
            &l("Bajo el árbol grande\nte esperé dormido"),
        )
        .unwrap();
        db.save_lyrics(&song("B", "Dos", "Eva"), &l("Dormido y grande\nel mar"))
            .unwrap();
        let hits = db.search_lyrics("ARBOL grande").unwrap();
        assert_eq!(
            (hits.len(), hits[0].title.as_str(), hits[0].line.as_str()),
            (1, "Uno", "Bajo el árbol grande")
        );
        assert_eq!(db.search_lyrics("dormido grande").unwrap().len(), 2);
        // Nada de lo que se escriba es una orden para el buscador.
        for odd in ["\" OR 1", "NEAR(", "* ^", "", "line:x"] {
            assert!(db.search_lyrics(odd).is_ok(), "{odd}");
        }
        db.save_lyrics(&song("A", "Uno", "Ana"), &l("otra cosa"))
            .unwrap();
        assert!(db.search_lyrics("arbol").unwrap().is_empty());
        assert_eq!(db.lyrics(&song("A", "", "")).unwrap().plain, "otra cosa");
    }

    #[test]
    fn local_files_only_from_added_folders() {
        let db = Db::memory();
        let mut t = song(&"a".repeat(32), "Río", "Ana");
        t.source = Source::Local;
        // Nadie puede colar una canción local que el motor no haya encontrado.
        assert!(db.favorite(&t, true).is_err());
        let folder = db.add_folder("C:\\Música").unwrap();
        let file = LocalFile {
            track: t.clone(),
            path: "C:\\Música\\rio.mp3".into(),
            modified: 5,
        };
        db.save_local(folder, &[file]).unwrap();
        assert_eq!(titles(&db.search_local("rio ana", 10, 0).unwrap()), ["Río"]);
        assert!(db.search_local("%", 10, 0).unwrap().is_empty());
        assert_eq!(db.local_modified(&t.id), Some(5));
        assert!(db.local_by_path("C:\\Música\\rio.mp3").is_some());
        db.favorite(&t, true).unwrap();
        db.forget_folder("C:\\Música").unwrap();
        assert!(db.local(&t.id).is_err());
        assert_eq!(db.favorites(0, 5).unwrap().1, 1);
        assert_eq!(db.all_local(0, 5).unwrap().1, 0);
    }

    #[test]
    fn a_broken_file_is_set_aside() {
        let dir = std::env::temp_dir().join(format!("lily-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("biblioteca.db");
        std::fs::write(&path, vec![7u8; 8192]).unwrap();
        let (db, broken) = Db::open(&path).unwrap();
        assert!(broken);
        db.create_playlist("x", &[]).unwrap();
        drop(db);
        let (db, broken) = Db::open(&path).unwrap();
        assert!(!broken && db.playlists().unwrap().len() == 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
