//! Los fondos incluidos: `res/fondos/lista.json` (nombre, acento, claro u
//! oscuro y la luz que pasa por cada franja) y, dentro del .exe, el vídeo y la
//! miniatura de cada uno. Añadir otro es dejar su MP4 y una línea: ver
//! `tools/fondos/fondos.py`.

use super::veil::{COLUMNS, Light};
use std::sync::OnceLock;

// (id, vídeo, miniatura) de cada MP4 de la carpeta (`build.rs`).
static FILES: &[(&str, &[u8], &[u8])] = include!(concat!(env!("OUT_DIR"), "/fondos.rs"));

pub struct Art {
    pub id: String,
    /// En español: se traduce al enseñarlo.
    pub name: String,
    pub accent: [u8; 3],
    /// Pensado para el tema claro.
    pub pale: bool,
    pub light: Light,
    pub video: &'static [u8],
    pub thumb: &'static [u8],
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

fn read(list: &str) -> Vec<Art> {
    let lines: Vec<Line> = serde_json::from_str(list).unwrap_or_default();
    lines
        .into_iter()
        .filter_map(|l| {
            let (_, video, thumb) = FILES.iter().find(|f| f.0 == l.id)?;
            let accent = u32::from_str_radix(l.acento.strip_prefix('#')?, 16).ok()?;
            let [_, r, g, b] = accent.to_be_bytes();
            Some(Art {
                id: l.id,
                name: l.nombre,
                accent: [r, g, b],
                pale: l.tema == "claro",
                light: Light {
                    high: l.luz,
                    low: l.sombra,
                },
                video,
                thumb,
            })
        })
        .collect()
}

pub fn all() -> &'static [Art] {
    static ALL: OnceLock<Vec<Art>> = OnceLock::new();
    ALL.get_or_init(|| read(include_str!("../../res/fondos/lista.json")))
}

pub fn find(id: &str) -> Option<usize> {
    all().iter().position(|a| a.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dl_pixels::film::Film;

    /// Lo que se publica: cada línea tiene su vídeo y su miniatura, y no sobra
    /// ninguno; todos se abren, se mueven y dejan leer el texto.
    #[test]
    fn every_line_has_a_video_that_plays() {
        assert_eq!(all().len(), FILES.len());
        assert!(all().len() >= 14);
        for a in all() {
            let mut film = Film::open(a.video).unwrap();
            assert_eq!(film.size(), (1920, 1080), "{}", a.id);
            assert!(film.frames() >= 150 && film.every() == 33_333, "{}", a.id);
            (0..3).for_each(|_| film.advance().unwrap());
            let thumb = image::load_from_memory(a.thumb).unwrap();
            assert_eq!((thumb.width(), thumb.height()), (320, 180), "{}", a.id);
            assert!(
                !a.name.is_empty() && a.light.high.iter().zip(&a.light.low).all(|(h, l)| h >= l)
            );
        }
        let ids: std::collections::HashSet<_> = all().iter().map(|a| &a.id).collect();
        assert_eq!(ids.len(), all().len());
        // Entre todos dejan sitio en los 100 MB del instalador.
        assert!(all().iter().map(|a| a.video.len()).sum::<usize>() < 60 << 20);
    }

    #[test]
    fn a_broken_line_is_left_out() {
        assert!(read("no es json").is_empty());
        let id = FILES[0].0;
        let line = |id: &str, accent: &str| {
            format!(
                r#"[{{"id":"{id}","nombre":"X","archivo":"{id}.mp4","acento":"{accent}","tema":"claro","luz":{:?},"sombra":{:?}}}]"#,
                [9; 16], [1; 16]
            )
        };
        assert!(read(&line("no-existe", "#010203")).is_empty());
        assert!(read(&line(id, "rojo")).is_empty());
        let one = read(&line(id, "#010203"));
        assert_eq!(
            (one[0].accent, one[0].pale, one[0].light.high[3]),
            ([1, 2, 3], true, 9)
        );
    }
}
