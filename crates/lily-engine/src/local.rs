//! Las carpetas de música del usuario: buscar archivos, leer sus etiquetas
//! y sacar la carátula que llevan dentro.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use lily_proto::{Answer, Code, Fault, Source, Track};
use lofty::config::{GlobalOptions, ParseOptions, apply_global_options};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey};

use crate::db::{Db, LocalFile};
use crate::net::Result;
use crate::sources::{self, Hit};

const KINDS: [&str; 8] = ["mp3", "m4a", "aac", "flac", "ogg", "oga", "opus", "wav"];
const MAX_FILES: usize = 30_000;
const MAX_DEPTH: usize = 12;
/// Lo más grande que se admite dentro de una etiqueta.
const MAX_TAG: usize = 8 << 20;

/// Huella de la ruta: identifica el archivo sin enseñar dónde está.
fn id(path: &Path) -> String {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for b in path.to_string_lossy().to_lowercase().bytes() {
        hash = (hash ^ u128::from(b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    format!("{hash:032x}")
}

fn playable(path: &Path) -> bool {
    let kind = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    KINDS.iter().any(|k| kind.eq_ignore_ascii_case(k))
}

/// Archivos de música de `root` y sus carpetas, sin seguir accesos ni enlaces.
fn walk(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut dirs = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if files.len() >= MAX_FILES {
                return files;
            }
            // `file_type` no sigue enlaces: así no hay vueltas sin fin.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() && depth < MAX_DEPTH {
                dirs.push((path, depth + 1));
            } else if kind.is_file() && playable(&path) {
                files.push(path);
            }
        }
    }
    files
}

pub fn scan(db: &Db, path: &str, progress: impl Fn(u32, u32)) -> Result<Answer> {
    let root = std::path::absolute(path)
        .map_err(|_| Fault::new(Code::Invalid, "Esa ruta no es válida."))?;
    let meta =
        fs::metadata(&root).map_err(|_| Fault::new(Code::NotFound, "Esa carpeta no existe."))?;
    let files = if meta.is_dir() {
        walk(&root)
    } else if playable(&root) {
        vec![root.clone()]
    } else {
        return Err(Fault::new(
            Code::Unsupported,
            "Ese archivo no es de música.",
        ));
    };
    let folder = db.add_folder(&root.to_string_lossy())?;
    let total = files.len() as u32;
    let (mut added, mut skipped) = (0, 0);
    let mut batch = Vec::new();
    for (i, path) in files.into_iter().enumerate() {
        let id = id(&path);
        let modified = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        let known = db.local_modified(&id);
        if known != Some(modified) {
            match read(&path, id) {
                Some(hit) => {
                    added += u32::from(known.is_none());
                    batch.push(LocalFile {
                        hit,
                        path,
                        modified,
                    });
                }
                None => skipped += 1,
            }
        }
        if batch.len() == 100 {
            db.save_local(folder, &batch)?;
            batch.clear();
        }
        if i % 50 == 49 {
            progress(i as u32 + 1, total);
        }
    }
    db.save_local(folder, &batch)?;
    db.prune_local(folder)?;
    progress(total, total);
    Ok(Answer::Scan {
        added,
        skipped,
        total: total - skipped,
    })
}

fn open(path: &Path, art: bool) -> Option<lofty::file::TaggedFile> {
    // Una etiqueta rota no puede pedir gigas ni tumbar el motor.
    std::panic::catch_unwind(|| {
        apply_global_options(GlobalOptions::new().allocation_limit(MAX_TAG));
        let options = ParseOptions::new().read_cover_art(art);
        Probe::open(path)
            .ok()?
            .options(options)
            .guess_file_type()
            .ok()?
            .read()
            .ok()
    })
    .ok()?
}

/// Las dos letras de un idioma: las etiquetas traen tres, «spa».
fn language(text: &str) -> String {
    const NAMES: [(&str, &str); 24] = [
        ("spa", "es"),
        ("eng", "en"),
        ("por", "pt"),
        ("fra", "fr"),
        ("fre", "fr"),
        ("ita", "it"),
        ("deu", "de"),
        ("ger", "de"),
        ("cat", "ca"),
        ("glg", "gl"),
        ("eus", "eu"),
        ("baq", "eu"),
        ("nld", "nl"),
        ("dut", "nl"),
        ("jpn", "ja"),
        ("kor", "ko"),
        ("zho", "zh"),
        ("chi", "zh"),
        ("rus", "ru"),
        ("pol", "pl"),
        ("swe", "sv"),
        ("tur", "tr"),
        ("ara", "ar"),
        ("hin", "hi"),
    ];
    let text = text.trim().to_ascii_lowercase();
    if text.len() == 2 && text.bytes().all(|b| b.is_ascii_lowercase()) {
        return text;
    }
    let name = NAMES.iter().find(|(long, _)| *long == text);
    name.map(|(_, short)| (*short).to_owned())
        .unwrap_or_default()
}

fn read(path: &Path, id: String) -> Option<Hit> {
    let file = open(path, false)?;
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let text = |value: Option<std::borrow::Cow<'_, str>>| {
        value.map(|v| v.trim().to_owned()).unwrap_or_default()
    };
    let mut title = tag.map(|t| text(t.title())).unwrap_or_default();
    let mut artist = tag.map(|t| text(t.artist())).unwrap_or_default();
    if title.is_empty() {
        let name = path.file_stem()?.to_string_lossy().replace('_', " ");
        // «Artista - Título.mp3» es lo habitual sin etiquetas.
        match name.split_once(" - ") {
            Some((a, t)) if artist.is_empty() => {
                (artist, title) = (a.trim().into(), t.trim().into())
            }
            _ => title = name,
        }
    }
    let item = |key| tag.and_then(|t| t.get_string(key)).unwrap_or_default();
    let bpm = [ItemKey::IntegerBpm, ItemKey::Bpm]
        .into_iter()
        .find_map(|key| item(key).trim().parse().ok());
    let track = Track {
        source: Source::Local,
        id,
        title,
        artist,
        album: tag.map(|t| text(t.album())).unwrap_or_default(),
        dur_ms: file.properties().duration().as_millis() as u64,
        art: String::new(),
        genre: tag.map(|t| text(t.genre())).unwrap_or_default(),
        link: String::new(),
    };
    Some(Hit {
        year: tag.and_then(|t| t.date()).map_or(0, |d| d.year),
        bpm: bpm.map_or(0, sources::bpm),
        language: language(item(ItemKey::Language)),
        isrc: item(ItemKey::Isrc).to_owned(),
        ..Hit::from(track)
    })
}

/// La carátula de un archivo: la de dentro, o la que haya al lado.
pub fn art(path: &Path) -> Option<Vec<u8>> {
    if let Some(file) = open(path, true) {
        let picture = file.tags().iter().flat_map(|t| t.pictures()).next();
        if let Some(picture) = picture {
            return Some(picture.data().to_vec());
        }
    }
    let dir = path.parent()?;
    [
        "cover.jpg",
        "folder.jpg",
        "cover.png",
        "front.jpg",
        "folder.png",
    ]
    .iter()
    .find_map(|name| {
        let file = dir.join(name);
        let size = fs::metadata(&file).ok()?.len();
        (size <= MAX_TAG as u64).then(|| fs::read(file).ok())?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un WAV corto con etiqueta de título.
    pub fn wav(seconds: u32) -> Vec<u8> {
        let rate = 8_000u32;
        let data: Vec<u8> = (0..rate * seconds)
            .flat_map(|i| (((f64::from(i) * 0.3).sin() * 8_000.) as i16).to_le_bytes())
            .collect();
        let mut out = b"RIFF".to_vec();
        out.extend((36 + data.len() as u32).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend([1, 0, 1, 0]);
        out.extend(rate.to_le_bytes());
        out.extend((rate * 2).to_le_bytes());
        out.extend([2, 0, 16, 0]);
        out.extend(b"data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out
    }

    #[test]
    fn scans_changes_and_removals() {
        let dir = std::env::temp_dir().join(format!("lily-local-{}", std::process::id()));
        let inner = dir.join("disco");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("Ana - Río.wav"), wav(2)).unwrap();
        fs::write(dir.join("suelta.WAV"), wav(1)).unwrap();
        fs::write(dir.join("rota.mp3"), b"nada de musica").unwrap();
        fs::write(dir.join("foto.png"), b"x").unwrap();
        fs::write(inner.join("cover.png"), b"imagen").unwrap();
        let db = Db::memory();
        let path = dir.to_string_lossy().into_owned();
        let scan = |db: &Db| super::scan(db, &path, |_, _| {}).unwrap();
        assert_eq!(
            scan(&db),
            Answer::Scan {
                added: 2,
                skipped: 1,
                total: 2
            }
        );
        // Otra pasada no vuelve a leer lo que no cambió.
        assert_eq!(
            scan(&db),
            Answer::Scan {
                added: 0,
                skipped: 1,
                total: 2
            }
        );
        let found = &db.local_hits("rio", 5, 0).unwrap()[0].track;
        assert_eq!(
            (found.title.as_str(), found.artist.as_str(), found.dur_ms),
            ("Río", "Ana", 2000)
        );
        assert!(!found.id.contains("disco"));
        let (_, file) = db.local(&found.id).unwrap();
        assert_eq!(art(&file).unwrap(), b"imagen");
        fs::remove_file(&file).unwrap();
        scan(&db);
        assert!(db.local_hits("rio", 5, 0).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_year_the_beat_and_the_language_come_from_the_file() {
        use lofty::config::WriteOptions;
        use lofty::tag::{Tag, TagExt, TagType};

        let dir = std::env::temp_dir().join(format!("lily-etiquetas-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cancion.wav");
        fs::write(&path, wav(1)).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title("Luz".into());
        for (key, text) in [
            (ItemKey::RecordingDate, "1997-05-21"),
            (ItemKey::IntegerBpm, "128"),
            (ItemKey::Language, "spa"),
            (ItemKey::Isrc, "GB-AYE-97-01368"),
        ] {
            assert!(tag.insert_text(key, text.into()), "{key:?}");
        }
        tag.save_to_path(&path, WriteOptions::default()).unwrap();
        let hit = read(&path, id(&path)).unwrap().clean().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            (hit.track.title.as_str(), hit.year, hit.bpm),
            ("Luz", 1997, 128)
        );
        assert_eq!(
            (hit.language.as_str(), hit.isrc.as_str()),
            ("es", "GBAYE9701368")
        );
        assert_eq!(
            (language("ENG"), language("xxx")),
            ("en".into(), String::new())
        );
    }
}
