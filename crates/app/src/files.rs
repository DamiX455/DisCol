//! Files attached to a message: the native picker (on its own thread), the
//! limits checked before anything is read, and the read itself (on the
//! network thread's blocking pool).
//!
//! Nothing here runs on the Slint thread except [`check`], which only adds
//! numbers.

use std::io::Read;
use std::path::PathBuf;

/// Discord's limit per message.
pub const MAX_FILES: usize = 10;
/// Up to this total the files travel inside the message; larger ones are
/// streamed to a store first (`net_upload.rs`).
pub const MAX_INLINE: u64 = 10 * 1024 * 1024;
/// Largest single file any store takes (Litterbox; Discord stops at
/// 500 MB with Nitro, and says so itself).
pub const MAX_FILE: u64 = 1_000_000_000;

pub const TOO_MANY: &str = "Como mucho 10 archivos.";
pub const TOO_LARGE: &str = "Cada archivo puede pesar 1 GB como mucho.";
pub const UNREADABLE: &str = "No se pudo leer el archivo.";

/// A chosen file: where it is, the name shown and sent, its size when it
/// was chosen and, for a picture, a small preview for its chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub thumb: Option<Thumb>,
}

/// Longest side of a chip preview, in pixels (at most 64×64×4 = 16 KiB,
/// and only while the chip exists).
pub const THUMB_SIDE: u32 = 64;
/// Pictures larger than this are not decoded for a preview (the decode
/// would cost more memory than the preview is worth).
const THUMB_MAX_PIXELS: u64 = 4_200_000;
const THUMB_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// RGBA pixels of a chip preview.
#[derive(Clone, PartialEq, Eq)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    pub rgba: std::sync::Arc<[u8]>,
}

impl std::fmt::Debug for Thumb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Thumb({}x{})", self.width, self.height)
    }
}

impl Thumb {
    /// A preview of `rgba` (`width`×`height`) whose longest side is
    /// [`THUMB_SIDE`] at most. `None` if the sizes do not match.
    pub fn of(width: u32, height: u32, rgba: &[u8]) -> Option<Thumb> {
        let view = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(width, height, rgba)?;
        let long = width.max(height).max(1);
        let scale = |side: u32| {
            u32::try_from((u64::from(side) * u64::from(THUMB_SIDE.min(long))) / u64::from(long))
                .unwrap_or(1)
                .max(1)
        };
        let small = image::imageops::thumbnail(&view, scale(width), scale(height));
        let (w, h) = small.dimensions();
        Some(Thumb {
            width: w,
            height: h,
            rgba: small.into_raw().into(),
        })
    }

    /// The preview of a picture file, if it is one and small enough to
    /// decode. Blocking: never on the Slint thread.
    pub fn of_file(path: &std::path::Path, size: u64) -> Option<Thumb> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif")
            || size > THUMB_MAX_BYTES
        {
            return None;
        }
        let (w, h) = image::ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()?;
        if u64::from(w) * u64::from(h) > THUMB_MAX_PIXELS {
            return None;
        }
        let img = image::ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()?
            .into_rgba8();
        Thumb::of(img.width(), img.height(), img.as_raw())
    }
}

/// `files` with a preview for each picture, and the pictures without their
/// GPS and other data (`exif`). Blocking.
pub fn with_thumbs(mut files: Vec<Picked>) -> Vec<Picked> {
    for f in &mut files {
        if f.thumb.is_none() {
            f.thumb = Thumb::of_file(&f.path, f.size);
        }
    }
    if crate::guard::strip_photos() {
        crate::exif::clean_all(&mut files, &crate::clipboard::paste_dir());
    }
    files
}

/// The limits, from sizes alone: nothing is read.
pub fn check(files: &[Picked]) -> Result<(), &'static str> {
    if files.len() > MAX_FILES {
        return Err(t!(TOO_MANY));
    }
    if files.iter().any(|f| f.size > MAX_FILE) {
        return Err(t!(TOO_LARGE));
    }
    Ok(())
}

/// Whether they fit inside the message itself.
pub fn inline(files: &[Picked]) -> bool {
    files.iter().map(|f| f.size).sum::<u64>() <= MAX_INLINE
}

/// Name and size of each path from its metadata (blocking: never call it
/// on the Slint thread). A folder or a missing file is unreadable.
pub fn describe(paths: Vec<PathBuf>) -> Result<Vec<Picked>, &'static str> {
    paths
        .into_iter()
        .map(|path| {
            let meta = std::fs::metadata(&path).map_err(|_| t!(UNREADABLE))?;
            if !meta.is_file() {
                return Err(t!(UNREADABLE));
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "archivo".to_owned());
            Ok(Picked {
                path,
                name,
                size: meta.len(),
                thumb: None,
            })
        })
        .collect()
}

/// Checks the sizes again (a file may have grown since it was chosen) and
/// reads every file, never past the total limit. Blocking.
pub fn read_all(files: &[Picked]) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    if files.is_empty() {
        return Err(t!(UNREADABLE));
    }
    let now = describe(files.iter().map(|f| f.path.clone()).collect())?;
    check(&now)?;
    let mut left = MAX_INLINE;
    let mut out = Vec::with_capacity(now.len());
    for (f, chosen) in now.iter().zip(files) {
        let file = std::fs::File::open(&f.path).map_err(|_| t!(UNREADABLE))?;
        // One byte past what is left tells a file that grew meanwhile.
        let mut bytes = Vec::with_capacity(usize::try_from(f.size.min(left)).unwrap_or(0));
        file.take(left + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| t!(UNREADABLE))?;
        let len = bytes.len() as u64;
        if len > left {
            return Err(t!(TOO_LARGE));
        }
        left -= len;
        out.push((chosen.name.clone(), bytes));
    }
    Ok(out)
}

/// Opens the system's file picker on its own thread (owned by `owner`, the
/// main window, when known) and calls `done` there with the chosen paths,
/// or an empty list when the user cancels. `false`: the thread could not
/// start and `done` will never run.
#[cfg(windows)]
pub fn pick(owner: Option<isize>, done: impl FnOnce(Vec<PathBuf>) + Send + 'static) -> bool {
    let spawned = std::thread::Builder::new()
        .name("selector".into())
        .spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title(t!("Adjuntar archivos"));
            if let Some(owner) = owner.and_then(Owner::new) {
                dialog = dialog.set_parent(&owner);
            }
            done(dialog.pick_files().unwrap_or_default());
        });
    if spawned.is_err() {
        eprintln!("ui: no se pudo abrir el selector de archivos");
    }
    spawned.is_ok()
}

#[cfg(not(windows))]
pub fn pick(_owner: Option<isize>, done: impl FnOnce(Vec<PathBuf>) + Send + 'static) -> bool {
    done(Vec::new());
    true
}

/// Like [`pick`], for one picture (avatar or banner): `done` gets `None`
/// when the user cancels. Runs on the picker's own thread.
#[cfg(windows)]
pub fn pick_image(
    owner: Option<isize>,
    title: &str,
    done: impl FnOnce(Option<PathBuf>) + Send + 'static,
) -> bool {
    let title = title.to_owned();
    let spawned = std::thread::Builder::new()
        .name("selector".into())
        .spawn(move || {
            let mut dialog = rfd::FileDialog::new()
                .set_title(&title)
                .add_filter(t!("Imágenes"), &["png", "jpg", "jpeg", "webp", "gif"]);
            if let Some(owner) = owner.and_then(Owner::new) {
                dialog = dialog.set_parent(&owner);
            }
            done(dialog.pick_file());
        });
    spawned.is_ok()
}

#[cfg(not(windows))]
pub fn pick_image(
    _owner: Option<isize>,
    _title: &str,
    done: impl FnOnce(Option<PathBuf>) + Send + 'static,
) -> bool {
    done(None);
    true
}

/// Como [`pick_image`], para un sonido de aviso.
#[cfg(windows)]
pub fn pick_sound(
    owner: Option<isize>,
    done: impl FnOnce(Option<PathBuf>) + Send + 'static,
) -> bool {
    std::thread::Builder::new()
        .name("selector".into())
        .spawn(move || {
            let mut dialog = rfd::FileDialog::new()
                .set_title(t!("Elegir sonido"))
                .add_filter(t!("Sonidos"), &["wav", "ogg", "mp3"]);
            if let Some(owner) = owner.and_then(Owner::new) {
                dialog = dialog.set_parent(&owner);
            }
            done(dialog.pick_file());
        })
        .is_ok()
}

#[cfg(not(windows))]
pub fn pick_sound(
    _owner: Option<isize>,
    done: impl FnOnce(Option<PathBuf>) + Send + 'static,
) -> bool {
    done(None);
    true
}

/// Pregunta por un archivo en otro hilo, con la ventana como dueña, y sigue
/// en el de la interfaz si se eligió uno. Abierto en el de la interfaz, la
/// ventana no se pintaba, Windows se lo pedía sin parar (un núcleo entero) y
/// los clics de mientras se cumplían juntos al cerrarlo. `false`: no se
/// pudo abrir.
#[cfg(windows)]
pub fn ask(
    w: &crate::AppWindow,
    choose: impl FnOnce(rfd::FileDialog) -> Option<PathBuf> + Send + 'static,
    done: impl FnOnce(&crate::AppWindow, PathBuf) + Send + 'static,
) -> bool {
    use slint::ComponentHandle;
    let owner = crate::system::native_hwnd(w.window());
    let weak = w.as_weak();
    std::thread::Builder::new()
        .name("selector".into())
        .spawn(move || {
            let mut dialog = rfd::FileDialog::new();
            if let Some(owner) = owner.and_then(Owner::new) {
                dialog = dialog.set_parent(&owner);
            }
            if let Some(path) = choose(dialog) {
                let _ = weak.upgrade_in_event_loop(move |w| done(&w, path));
            }
        })
        .is_ok()
}

/// The main window's HWND, so the dialog is modal to it.
#[cfg(windows)]
struct Owner(raw_window_handle::Win32WindowHandle);

#[cfg(windows)]
impl Owner {
    fn new(hwnd: isize) -> Option<Self> {
        std::num::NonZeroIsize::new(hwnd)
            .map(|h| Owner(raw_window_handle::Win32WindowHandle::new(h)))
    }
}

#[cfg(windows)]
impl raw_window_handle::HasWindowHandle for Owner {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let raw = raw_window_handle::RawWindowHandle::Win32(self.0);
        // SAFETY: the main window outlives the dialog: closing it only
        // hides it, and the HWND is only an owner for the modal dialog.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
    }
}

#[cfg(windows)]
impl raw_window_handle::HasDisplayHandle for Owner {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked(size: u64) -> Picked {
        Picked {
            path: PathBuf::from("x"),
            name: "x".into(),
            size,
            thumb: None,
        }
    }

    #[test]
    fn limits_from_sizes() {
        assert_eq!(check(&[picked(MAX_FILE), picked(MAX_FILE)]), Ok(()));
        assert_eq!(check(&[picked(1), picked(MAX_FILE + 1)]), Err(TOO_LARGE));
        assert!(inline(&[picked(MAX_INLINE)]));
        assert!(!inline(&[picked(MAX_INLINE), picked(1)]));
        assert_eq!(check(&[picked(u64::MAX), picked(u64::MAX)]), Err(TOO_LARGE));
        assert_eq!(check(&vec![picked(1); 10]), Ok(()));
        assert_eq!(check(&vec![picked(1); 11]), Err(TOO_MANY));
    }

    #[test]
    fn no_dialog_opens_on_the_ui_thread() {
        // Estos la abren ya en su propio hilo.
        let own = ["files.rs", "attachment_tools.rs", "chat_video.rs"];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![src];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && !own.iter().any(|name| path.ends_with(name))
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        !text.contains("FileDialog::new()"),
                        "{} no usa files::ask",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn unreadable_and_grown_files() {
        let dir = std::env::temp_dir().join(format!("dl-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(describe(vec![dir.clone()]), Err(UNREADABLE));
        assert_eq!(describe(vec![dir.join("no-existe")]), Err(UNREADABLE));
        let path = dir.join("a.txt");
        std::fs::write(&path, b"hola").unwrap();
        let chosen = describe(vec![path.clone()]).unwrap();
        assert_eq!(chosen[0].name, "a.txt");
        assert_eq!(chosen[0].size, 4);
        assert_eq!(
            read_all(&chosen).unwrap(),
            [("a.txt".to_owned(), b"hola".to_vec())]
        );
        // Grew past the limit after it was chosen: refused before reading.
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_INLINE + 1)
            .unwrap();
        assert_eq!(read_all(&chosen), Err(TOO_LARGE));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn previews_are_small_and_only_for_pictures() {
        let rgba = vec![200u8; 640 * 320 * 4];
        let t = Thumb::of(640, 320, &rgba).unwrap();
        assert_eq!((t.width, t.height), (64, 32));
        assert_eq!(t.rgba.len(), 64 * 32 * 4);
        // Already small: kept as is.
        let t = Thumb::of(10, 5, &rgba[..200]).unwrap();
        assert_eq!((t.width, t.height), (10, 5));
        // Sizes that do not match the pixels.
        assert!(Thumb::of(10, 10, &rgba[..20]).is_none());

        let dir = std::env::temp_dir().join(format!("dl-thumbs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("a.png");
        image::RgbaImage::from_pixel(300, 100, image::Rgba([1, 2, 3, 255]))
            .save(&png)
            .unwrap();
        let txt = dir.join("b.txt");
        std::fs::write(&txt, b"hola").unwrap();
        let out = with_thumbs(describe(vec![png, txt]).unwrap());
        let t = out[0].thumb.as_ref().unwrap();
        assert_eq!((t.width, t.height), (64, 21));
        assert!(out[1].thumb.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
