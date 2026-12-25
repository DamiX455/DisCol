//! Los fondos de la galería: un paquete aparte del .exe, en la carpeta `fondos`
//! de los datos del usuario y en la que deja el instalador junto al .exe; si un
//! fondo está en las dos, vale el del usuario. `lista.json` dice de cada uno el nombre, el
//! acento, si es claro u oscuro y la luz que pasa por cada franja; a su lado
//! van el vídeo y la miniatura. Lo prepara `tools/fondos/fondos.py`. Sin
//! paquete no hay galería y todo lo demás funciona igual.

use super::veil::{COLUMNS, Light};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Fondos que se leen de una lista.
const MAX: usize = 99;

pub struct Art {
    pub id: String,
    pub name: String,
    pub accent: [u8; 3],
    /// Pensado para el tema claro.
    pub pale: bool,
    pub light: Light,
    pub video: PathBuf,
    pub thumb: PathBuf,
}

#[derive(serde::Deserialize)]
struct Line {
    id: String,
    nombre: String,
    acento: String,
    tema: String,
    luz: [u8; COLUMNS],
    sombra: [u8; COLUMNS],
}

/// Solo un nombre: nunca una ruta.
fn safe(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Una línea rota, repetida o sin su vídeo se salta; las demás valen.
fn read(list: &str, dir: &Path) -> Vec<Art> {
    let lines: Vec<serde_json::Value> = serde_json::from_str(list).unwrap_or_default();
    let mut all: Vec<Art> = Vec::new();
    for l in lines {
        let Ok(l) = serde_json::from_value::<Line>(l) else {
            continue;
        };
        let accent = l
            .acento
            .strip_prefix('#')
            .and_then(|a| u32::from_str_radix(a, 16).ok());
        let (Some(accent), true) = (accent, safe(&l.id)) else {
            continue;
        };
        let video = dir.join(format!("{}.mp4", l.id));
        if all.len() == MAX || all.iter().any(|a| a.id == l.id) || !video.is_file() {
            continue;
        }
        let [_, r, g, b] = accent.to_be_bytes();
        all.push(Art {
            thumb: video.with_extension("jpg"),
            id: l.id,
            name: l.nombre,
            accent: [r, g, b],
            pale: l.tema == "claro",
            light: Light {
                high: l.luz,
                low: l.sombra,
            },
            video,
        });
    }
    all
}

#[cfg(not(test))]
fn load() -> Vec<Art> {
    // `DL_MOCK_FONDOS`: el paquete de app_mock, que no toca los datos de nadie.
    let mock = || std::env::var_os("DL_MOCK_FONDOS").map(PathBuf::from);
    let own = super::data_dir().map(|d| d.join("fondos")).or_else(mock);
    let installed = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("fondos")));
    merge(own.into_iter().chain(installed))
}

/// Los de cada carpeta, sin repetir; manda la primera.
fn merge(dirs: impl Iterator<Item = PathBuf>) -> Vec<Art> {
    let mut all: Vec<Art> = Vec::new();
    for dir in dirs {
        let list = std::fs::read_to_string(dir.join("lista.json")).unwrap_or_default();
        for art in read(&list, &dir) {
            if all.len() < MAX && all.iter().all(|a| a.id != art.id) {
                all.push(art);
            }
        }
    }
    all
}

/// En las pruebas, un paquete de mentira con los nombres del de verdad.
#[cfg(test)]
fn load() -> Vec<Art> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("res/fondo-prueba");
    let mut ids: Vec<&str> = super::choice::RETIRED.iter().map(|r| r.1).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter()
        .map(|id| Art {
            id: id.into(),
            name: id.into(),
            accent: [200, 40, 40],
            pale: false,
            light: Light {
                high: [90; COLUMNS],
                low: [0; COLUMNS],
            },
            video: dir.join("prueba.mp4"),
            thumb: dir.join("prueba.jpg"),
        })
        .collect()
}

pub fn all() -> &'static [Art] {
    static ALL: OnceLock<Vec<Art>> = OnceLock::new();
    ALL.get_or_init(load)
}

pub fn find(id: &str) -> Option<usize> {
    all().iter().position(|a| a.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_good_lines_of_the_pack_are_listed() {
        let dir = super::super::tests::temp("paquete");
        for id in ["mar", "nube-2"] {
            std::fs::write(dir.join(format!("{id}.mp4")), "x").unwrap();
        }
        let line = |id: &str, accent: &str| {
            format!(
                r#"{{"id":"{id}","nombre":"X","acento":"{accent}","tema":"claro","luz":{:?},"sombra":{:?}}}"#,
                [9; 16], [1; 16]
            )
        };
        let good = line("mar", "#010203");
        let list = [
            line("no-existe", "#010203"),
            line("../mar", "#010203"),
            line("nube-2", "rojo"),
            "{}".into(),
            good.clone(),
            good,
        ];
        let got = read(&format!("[{}]", list.join(",")), &dir);
        assert_eq!(got.len(), 1);
        let a = &got[0];
        assert_eq!(
            (a.id.as_str(), a.accent, a.pale, a.light.high[3]),
            ("mar", [1, 2, 3], true, 9)
        );
        assert!(a.video.ends_with("mar.mp4") && a.thumb.ends_with("mar.jpg"));
        assert!(read("no es json", &dir).is_empty());

        // La carpeta del usuario manda sobre la del instalador, que suma los suyos.
        let app = super::super::tests::temp("paquete-app");
        for id in ["mar", "sol"] {
            std::fs::write(app.join(format!("{id}.mp4")), "x").unwrap();
        }
        let two = format!("[{},{}]", line("mar", "#040506"), line("sol", "#070809"));
        std::fs::write(app.join("lista.json"), two).unwrap();
        std::fs::write(
            dir.join("lista.json"),
            format!("[{}]", line("mar", "#010203")),
        )
        .unwrap();
        let ids = |v: Vec<Art>| -> Vec<_> { v.into_iter().map(|a| (a.id, a.accent[0])).collect() };
        assert_eq!(
            ids(merge([dir.clone(), app.clone()].into_iter())),
            [("mar".to_string(), 1), ("sol".to_string(), 7)]
        );
        assert_eq!(merge([dir.join("no"), app.clone()].into_iter()).len(), 2);
        std::fs::remove_dir_all(app).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
