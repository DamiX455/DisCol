//! Carátulas en el disco: la app pide una canción y recibe la ruta de su
//! imagen. En memoria no se guarda ninguna.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use lily_proto::{Code, Fault, Source, Track, valid_mbid};

use crate::net::{Kind, Net, Result, encode};
use crate::sources::Sources;

const MAX_IMAGE: u64 = 4 << 20;
/// Lo que puede ocupar la carpeta; al pasarse, se van las menos usadas.
const MAX_FOLDER: u64 = 48 << 20;

pub struct Art {
    dir: PathBuf,
}

/// JPEG, PNG o WebP de verdad, por sus primeros bytes. Nada más se guarda.
fn kind(data: &[u8]) -> Option<&'static str> {
    match data {
        [0xff, 0xd8, 0xff, ..] => Some("jpg"),
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => Some("png"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("webp"),
        _ => None,
    }
}

/// Dónde está la imagen de una clave del catálogo, con 250 o 500 píxeles.
fn address(art: &str, size: u32) -> Option<String> {
    let covers = "https://coverartarchive.org";
    let (place, id) = art.rsplit_once(':')?;
    match place {
        "caa:rg" if valid_mbid(id) => Some(format!("{covers}/release-group/{id}/front-{size}")),
        "caa:r" if valid_mbid(id) => Some(format!("{covers}/release/{id}/front-{size}")),
        _ => {
            let file = art.strip_prefix("wm:").filter(|f| !f.is_empty())?;
            let file = encode(file, false);
            Some(format!(
                "https://commons.wikimedia.org/wiki/Special:FilePath/{file}?width={size}"
            ))
        }
    }
}

fn none() -> Fault {
    Fault::new(Code::NotFound, "No tiene carátula.")
}

impl Art {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// La de una canción de una fuente.
    pub fn get(&self, sources: &Sources, track: &Track) -> Result<PathBuf> {
        let find = || {
            if track.source == Source::Local {
                return crate::local::art(&sources.db.local(&track.id)?.1).ok_or_else(none);
            }
            let get = |url: &str| sources.net.bytes(Kind::Secure, url, MAX_IMAGE);
            get(&sources.art(track)?).or_else(|fault| {
                let mut copies = sources.art_copies(track).into_iter();
                copies.find_map(|url| get(&url).ok()).ok_or(fault)
            })
        };
        self.keep(&format!("{}:{}", track.source.name(), track.id), find)
            .map_err(|f| f.of(track.source))
    }

    /// La de una clave del catálogo.
    pub fn of(&self, net: &Net, art: &str, large: bool) -> Result<PathBuf> {
        let size = if large { 500 } else { 250 };
        let url = address(art, size)
            .ok_or_else(|| Fault::new(Code::Invalid, "Esa carátula no es válida."))?;
        self.keep(&format!("{art}:{size}"), || {
            net.bytes(Kind::Secure, &url, MAX_IMAGE)
        })
    }

    /// La imagen guardada con esa clave o, si no está, la que dé `find`.
    fn keep(&self, key: &str, find: impl FnOnce() -> Result<Vec<u8>>) -> Result<PathBuf> {
        // FNV de 64 bits: solo hace falta un nombre de archivo estable.
        let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        let name = format!("{hash:016x}");
        for kind in ["jpg", "png", "webp"] {
            let path = self.dir.join(&name).with_extension(kind);
            if let Ok(file) = fs::File::options().write(true).open(&path) {
                // Usada hoy: será de las últimas en borrarse.
                let _ = file.set_modified(SystemTime::now());
                return Ok(path);
            }
        }
        let data = find()?;
        let kind = kind(&data).ok_or_else(none)?;
        let disk = |_| Fault::new(Code::Disk, "No se pudo guardar la carátula.");
        fs::create_dir_all(&self.dir).map_err(disk)?;
        let path = self.dir.join(&name).with_extension(kind);
        // Primero entera con otro nombre: nadie ve una imagen a medias.
        let draft = self
            .dir
            .join(format!("{name}-{:?}.tmp", std::thread::current().id()));
        fs::write(&draft, data).map_err(disk)?;
        fs::rename(&draft, &path).map_err(disk)?;
        self.trim(MAX_FOLDER, &path);
        Ok(path)
    }

    fn trim(&self, max: u64, keep: &Path) {
        let mut files: Vec<(SystemTime, u64, PathBuf)> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                Some((meta.modified().ok()?, meta.len(), e.path()))
            })
            .collect();
        let mut size: u64 = files.iter().map(|f| f.1).sum();
        if size <= max {
            return;
        }
        files.sort();
        for (_, len, path) in files {
            // Baja hasta tres cuartos, para no repetirlo en cada carátula.
            if size <= max / 4 * 3 {
                break;
            }
            if path != keep && fs::remove_file(&path).is_ok() {
                size -= len;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_leads_only_to_the_archives() {
        let id = "b1392450-e666-3926-a536-22c65f834433";
        assert_eq!(
            address(&format!("caa:rg:{id}"), 250).unwrap(),
            format!("https://coverartarchive.org/release-group/{id}/front-250")
        );
        assert_eq!(
            address(&format!("caa:r:{id}"), 500).unwrap(),
            format!("https://coverartarchive.org/release/{id}/front-500")
        );
        assert_eq!(
            address("wm:Una foto: 2016/x?.jpg", 250).unwrap(),
            "https://commons.wikimedia.org/wiki/Special:FilePath/Una%20foto%3A%202016%2Fx%3F.jpg?width=250"
        );
        for bad in ["", "caa:rg:../x", "wm:", "https://x.org/a.jpg", "caa:x"] {
            assert_eq!(address(bad, 250), None, "{bad}");
        }
    }

    #[test]
    fn only_real_images_and_a_bounded_folder() {
        assert_eq!(kind(b"<html>"), None);
        assert_eq!(kind(b"MZ\x90"), None);
        assert_eq!(kind(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpg"));
        let dir = std::env::temp_dir().join(format!("lily-art-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..10u64 {
            let path = dir.join(format!("{i}.jpg"));
            fs::write(&path, [0; 100]).unwrap();
            let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000 + i);
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        }
        let art = Art::new(dir.clone());
        art.trim(800, &dir.join("0.jpg"));
        let mut left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["0.jpg", "5.jpg", "6.jpg", "7.jpg", "8.jpg", "9.jpg"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
