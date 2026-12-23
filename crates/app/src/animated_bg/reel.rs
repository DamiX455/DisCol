//! Lo que se puede poner detrás de la ventana, fotograma a fotograma: un
//! vídeo H.264 (los incluidos y el del usuario), un bucle de JPEG o una imagen
//! (los `.bucle` de versiones anteriores, `bucle.rs`).

use super::bucle::{self, Bucle, Still};
use dl_pixels::film::{Area, BAND, Film, pitch};
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::*;

/// Recibe la imagen por trozos: cuál es y la franja donde está.
pub type Paint<'a> = dyn FnMut(Area, &[u32]) + 'a;

/// Dónde se escribe y quién lo recibe. La franja mide `pitch(ancho)` × `BAND`
/// píxeles.
pub struct Sink<'a> {
    pub band: &'a mut [u32],
    pub out: &'a mut Paint<'a>,
}

/// De dónde sale un fondo. Se abre cada vez que hace falta y se suelta en las
/// pausas largas.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Built(&'static [u8]),
    File(PathBuf),
}

// Hay uno o dos vivos: una caja no ahorraría nada.
#[allow(clippy::large_enum_variant)]
pub enum Reel {
    Film(Film<Data>),
    Loop {
        from: Bucle,
        next: usize,
        rgb: Vec<u8>,
    },
    Still(Still),
}

/// Los bytes de un vídeo: los del .exe o los de un archivo, que tampoco se
/// lee entero: Windows trae cada trozo cuando hace falta.
pub enum Data {
    Built(&'static [u8]),
    File(Map),
}

/// Un archivo proyectado en memoria. Mientras lo esté, Windows no deja que
/// nadie lo recorte ni lo borre.
pub struct Map(MEMORY_MAPPED_VIEW_ADDRESS, usize);
// SAFETY: solo se lee, y la proyección vale desde cualquier hilo.
unsafe impl Send for Map {}

impl Map {
    fn new(file: &File) -> io::Result<Map> {
        let len = file.metadata()?.len();
        if len == 0 || len > MAX_FILM {
            return Err(bucle::bad());
        }
        // SAFETY: el archivo está abierto para leer y `len` no es cero; la
        // vista mantiene viva la proyección, cuya asa se cierra ya.
        unsafe {
            let map = CreateFileMappingW(
                HANDLE(file.as_raw_handle()),
                None,
                PAGE_READONLY,
                0,
                0,
                None,
            )?;
            let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, len as usize);
            let error = io::Error::last_os_error();
            _ = CloseHandle(map);
            if view.Value.is_null() {
                Err(error)
            } else {
                Ok(Map(view, len as usize))
            }
        }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: la vista es nuestra y nadie la usa ya.
        unsafe { _ = UnmapViewOfFile(self.0) };
    }
}

impl AsRef<[u8]> for Data {
    fn as_ref(&self) -> &[u8] {
        match self {
            Data::Built(d) => d,
            // SAFETY: la vista mide eso y vive tanto como `self`.
            Data::File(m) => unsafe { std::slice::from_raw_parts(m.0.Value.cast(), m.1) },
        }
    }
}

const MAX_FILM: u64 = 64 << 20;

fn film(data: Data) -> io::Result<Reel> {
    let film = Film::open(data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let (w, h) = film.size();
    if w.min(h) < 2 || w.max(h) > 2560 {
        return Err(bucle::bad());
    }
    Ok(Reel::Film(film))
}

impl Source {
    pub fn join(self, name: &str) -> Source {
        match self {
            Source::File(path) => Source::File(path.join(name)),
            built => built,
        }
    }

    pub fn open(&self) -> io::Result<Reel> {
        let path = match self {
            Source::Built(data) => return film(Data::Built(data)),
            Source::File(path) => path,
        };
        let file = File::open(path)?;
        match &bucle::magic(&file)? {
            bucle::LOOP => {
                let from = Bucle::open(file)?;
                let rgb = vec![0; from.size.0 * from.size.1 * 3];
                Ok(Reel::Loop { from, next: 0, rgb })
            }
            bucle::STILL => Ok(Reel::Still(Still::open(file)?)),
            _ => film(Data::File(Map::new(&file)?)),
        }
    }
}

fn broken(e: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

impl Reel {
    pub fn size(&self) -> (usize, usize) {
        match self {
            Reel::Film(f) => f.size(),
            Reel::Loop { from, .. } => from.size,
            Reel::Still(s) => s.size,
        }
    }

    /// Microsegundos de cada fotograma; 0 si no se mueve.
    pub fn every(&self) -> u64 {
        match self {
            Reel::Film(f) if f.frames() > 1 => f.every(),
            Reel::Loop { from, .. } if from.frames() > 1 => 1_000_000 / u64::from(from.fps),
            _ => 0,
        }
    }

    /// Fotograma que se ve, desde 1.
    pub fn frame(&self) -> usize {
        match self {
            Reel::Film(f) => f.frame(),
            Reel::Loop { next, .. } => *next,
            Reel::Still(_) => 1,
        }
    }

    /// Se puede ver entero. Los del bucle van sueltos: hay que mirar cada uno.
    pub fn check(&mut self) -> io::Result<()> {
        match self {
            Reel::Film(film) => (0..film.frames()).try_for_each(|_| film.advance().map_err(broken)),
            Reel::Loop { from, rgb, .. } => (0..from.frames()).try_for_each(|i| from.frame(i, rgb)),
            Reel::Still(still) => still.paint(&mut Sink {
                band: &mut band(still.size.0),
                out: &mut |_, _| {},
            }),
        }
    }

    /// Pasa `n` fotogramas (de cada vuelta se sigue en la siguiente) y, si se
    /// pide, pinta el último: lo que ha cambiado, o todo con `whole`.
    pub fn advance(&mut self, n: usize, whole: bool, sink: Option<Sink>) -> io::Result<()> {
        match self {
            Reel::Film(film) => {
                for _ in 0..n {
                    film.advance().map_err(broken)?;
                }
                if whole {
                    film.touch();
                }
                if let Some(sink) = sink {
                    film.paint(sink.band, sink.out);
                }
            }
            Reel::Loop { from, next, rgb } => {
                *next = (*next + n - 1) % from.frames() + 1;
                if let Some(mut sink) = sink {
                    from.frame(*next - 1, rgb)?;
                    sink.rgb(rgb, from.size.0, 0);
                }
            }
            Reel::Still(still) => {
                if let Some(mut sink) = sink {
                    still.paint(&mut sink)?;
                }
            }
        }
        Ok(())
    }
}

impl Sink<'_> {
    /// Entrega filas RGB, desde la fila `first`.
    pub fn rgb(&mut self, rgb: &[u8], width: usize, first: usize) {
        for (i, rows) in rgb.chunks(width * 3 * BAND).enumerate() {
            for (to, row) in self
                .band
                .chunks_exact_mut(pitch(width))
                .zip(rows.chunks_exact(width * 3))
            {
                for (to, &[r, g, b]) in to.iter_mut().zip(row.as_chunks::<3>().0) {
                    *to = u32::from_be_bytes([255, r, g, b]);
                }
            }
            let h = rows.len() / (width * 3);
            (self.out)(
                Area {
                    x: 0,
                    y: first + i * BAND,
                    w: width,
                    h,
                },
                self.band,
            );
        }
    }
}

/// Una franja para una imagen de ese ancho.
pub fn band(width: usize) -> Vec<u32> {
    vec![0; pitch(width) * BAND]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_goes_out_in_bands() {
        let rgb: Vec<u8> = (0..2 * 60 * 3).map(|i| i as u8).collect();
        let mut seen = Vec::new();
        let mut out = |a: Area, px: &[u32]| seen.push((a, px[0], a.rows(px, 16).count()));
        Sink {
            band: &mut band(2),
            out: &mut out,
        }
        .rgb(&rgb, 2, 7);
        let area = |y, h| Area { x: 0, y, w: 2, h };
        assert_eq!(
            seen,
            [
                (area(7, 48), 0xff000102, 48),
                (area(55, 12), 0xff202122, 12)
            ]
        );
    }

    #[test]
    fn a_file_is_not_read_whole_and_a_broken_one_is_an_error() {
        let path = std::env::temp_dir().join(format!("discol-mapa-{}", std::process::id()));
        let source = Source::File(path.clone());
        for data in [
            &b""[..],
            b"corto",
            &[0; 5000],
            b"\0\0\0\x18ftypisom\0\0\0\0",
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(source.open().is_err());
        }
        std::fs::write(&path, [7; 9000]).unwrap();
        let map = Map::new(&File::open(&path).unwrap()).unwrap();
        assert_eq!(Data::File(map).as_ref(), [7; 9000]);
        std::fs::remove_file(path).unwrap();
        assert!(source.open().is_err());
    }
}
