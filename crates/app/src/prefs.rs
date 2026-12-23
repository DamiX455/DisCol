//! Ajustes de la app (no de la cuenta): arrancar en la bandeja, tamaño de
//! la interfaz, mensajes compactos y reducir movimiento. Viven en
//! `%LOCALAPPDATA%\DiscordLigero\ajustes.ini` (líneas `clave=valor`, sin
//! secretos); las notificaciones siguen en `avisos.ini` (`notify`).
//!
//! «Iniciar con Windows» no se guarda aquí: es el valor `DisCol` de
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, que se lee y se
//! escribe al momento.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use dl_core::idioma::Idioma;

/// Tamaño de la interfaz en %: de 80 a 150, en pasos de 10.
pub const ZOOM_MIN: u8 = 80;
pub const ZOOM_MAX: u8 = 150;
pub const ZOOM_STEP: u8 = 10;
pub const ZOOM_DEFAULT: u8 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppPrefs {
    /// Al abrir con el token guardado, quedarse en la bandeja.
    pub start_in_tray: bool,
    /// Tamaño de la interfaz en %.
    pub zoom: u8,
    /// Mensajes compactos (menos espacio entre filas).
    pub compact: bool,
    /// Sin animaciones aunque Windows no lo pida.
    pub reduce_motion: bool,
    /// Animar aunque Windows tenga apagados sus efectos de animación.
    pub always_animate: bool,
    /// Mensajes seguidos de una persona dentro de una burbuja.
    pub bubbles: bool,
    pub day_labels: bool,
    /// Idioma de la interfaz; `None`, el de Windows.
    pub language: Option<Idioma>,
}

impl Default for AppPrefs {
    fn default() -> Self {
        AppPrefs {
            start_in_tray: false,
            zoom: ZOOM_DEFAULT,
            compact: false,
            reduce_motion: false,
            always_animate: false,
            bubbles: false,
            day_labels: true,
            language: None,
        }
    }
}

impl AppPrefs {
    /// Lo desconocido o roto deja el valor por defecto.
    pub fn parse(s: &str) -> AppPrefs {
        let mut p = AppPrefs::default();
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            let flag = match v {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            };
            match (k.trim(), flag) {
                ("bandeja", Some(on)) => p.start_in_tray = on,
                ("compacto", Some(on)) => p.compact = on,
                ("sin_movimiento", Some(on)) => p.reduce_motion = on,
                ("animar_siempre", Some(on)) => p.always_animate = on,
                ("separadores", Some(on)) => p.day_labels = on,
                ("burbujas", Some(on)) => p.bubbles = on,
                ("idioma", _) => {
                    p.language = match v {
                        "es" => Some(Idioma::Es),
                        "en" => Some(Idioma::En),
                        "pt" => Some(Idioma::Pt),
                        _ => None,
                    }
                }
                ("tamano", _) => {
                    if let Ok(z) = v.parse::<u32>() {
                        p.zoom = clamp_zoom(u8::try_from(z).unwrap_or(u8::MAX));
                    }
                }
                _ => {}
            }
        }
        p
    }

    pub fn to_text(self) -> String {
        format!(
            "bandeja={}\ntamano={}\ncompacto={}\nsin_movimiento={}\nanimar_siempre={}\nburbujas={}\nseparadores={}\nidioma={}\n",
            u8::from(self.start_in_tray),
            self.zoom,
            u8::from(self.compact),
            u8::from(self.reduce_motion),
            u8::from(self.always_animate),
            u8::from(self.bubbles),
            u8::from(self.day_labels),
            match self.language {
                None => "auto",
                Some(Idioma::Es) => "es",
                Some(Idioma::En) => "en",
                Some(Idioma::Pt) => "pt",
            }
        )
    }
}

/// Redondea al paso de 10 más cercano dentro de 80–150.
pub fn clamp_zoom(z: u8) -> u8 {
    let z = z.clamp(ZOOM_MIN, ZOOM_MAX);
    (z + ZOOM_STEP / 2) / ZOOM_STEP * ZOOM_STEP
}

/// Ctrl+ (`dir` > 0), Ctrl− (< 0) o Ctrl+0 (0: vuelve al 100 %).
pub fn zoom_step(z: u8, dir: i32) -> u8 {
    match dir.signum() {
        0 => ZOOM_DEFAULT,
        1 => clamp_zoom(z.saturating_add(ZOOM_STEP)),
        _ => clamp_zoom(z.saturating_sub(ZOOM_STEP)),
    }
}

// ------------------------------------------------------------ estado global

static PREFS: Mutex<Option<AppPrefs>> = Mutex::new(None);
/// App falsa: nada se lee ni se escribe fuera del proceso.
static VOLATILE: AtomicBool = AtomicBool::new(cfg!(test));
/// «Iniciar con Windows» en memoria cuando no se toca el registro.
static FAKE_AUTOSTART: AtomicBool = AtomicBool::new(false);

/// Para el app mock: los ajustes (y el inicio con Windows) viven solo en
/// memoria; nunca toca `ajustes.ini` ni el registro.
#[allow(dead_code)]
pub fn volatile() {
    VOLATILE.store(true, Ordering::Relaxed);
}

pub fn is_volatile() -> bool {
    VOLATILE.load(Ordering::Relaxed)
}

fn path() -> Option<PathBuf> {
    // Las pruebas y el app mock nunca leen ni escriben los ajustes reales.
    if is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("DiscordLigero")
            .join("ajustes.ini"),
    )
}

/// Los ajustes actuales (leídos del archivo la primera vez).
pub fn get() -> AppPrefs {
    let mut g = PREFS.lock().unwrap_or_else(|p| p.into_inner());
    *g.get_or_insert_with(|| {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| AppPrefs::parse(&s))
            .unwrap_or_default()
    })
}

/// Cambia y guarda. Un fallo al guardar solo se anota: el cambio vale
/// hasta cerrar la app.
pub fn set(p: AppPrefs) {
    *PREFS.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    let Some(path) = path() else {
        return;
    };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, p.to_text()));
    if let Err(e) = saved {
        eprintln!("ajustes: no se pudieron guardar: {e}");
    }
}

// ------------------------------------------------- archivos de otros ajustes

/// `%LOCALAPPDATA%\\DiscordLigero\\<name>`; `None` en las pruebas y en la app
/// falsa, que nunca tocan los ajustes reales.
pub fn file(name: &str) -> Option<PathBuf> {
    if is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordLigero").join(name))
}

pub fn read(name: &str) -> Option<String> {
    try_read(name).ok().flatten()
}

/// `Ok(None)`: todavía no existe. Un error es que está y no se deja leer.
pub fn try_read(name: &str) -> std::io::Result<Option<String>> {
    let Some(path) = file(name) else {
        return Ok(None);
    };
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Guarda el archivo entero o deja el anterior: se escribe al lado y se
/// cambia de una vez. Un fallo solo se anota.
pub fn save(name: &str, text: &str) {
    let Some(path) = file(name) else {
        return;
    };
    let new = path.with_extension("nuevo");
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&new, text))
        .and_then(|_| std::fs::rename(&new, &path));
    if let Err(e) = saved {
        eprintln!("{name}: no se pudo guardar: {e}");
    }
}

// ------------------------------------------------------- iniciar con Windows

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "DisCol";

/// Texto del valor `Run`: la ruta del ejecutable entre comillas.
pub fn run_command(exe: &std::path::Path) -> String {
    format!("\"{}\"", exe.display())
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// ¿Está DisCol en el inicio de Windows (con esta misma ruta)?
#[cfg(windows)]
pub fn autostart() -> bool {
    if is_volatile() {
        return FAKE_AUTOSTART.load(Ordering::Relaxed);
    }
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let (key, value) = (wide(RUN_KEY), wide(RUN_VALUE));
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: cadenas UTF-16 terminadas en NUL y un búfer con su tamaño en
    // bytes; el resto de punteros puede ser nulo.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if r != 0 {
        return false;
    }
    let n = (len as usize / 2).saturating_sub(1).min(buf.len());
    let current = String::from_utf16_lossy(&buf[..n]);
    std::env::current_exe().is_ok_and(|exe| current == run_command(&exe))
}

/// Añade o quita DisCol del inicio de Windows (solo el usuario actual).
#[cfg(windows)]
pub fn set_autostart(on: bool) -> Result<(), String> {
    if is_volatile() {
        FAKE_AUTOSTART.store(on, Ordering::Relaxed);
        return Ok(());
    }
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    let (key, value) = (wide(RUN_KEY), wide(RUN_VALUE));
    let r = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let data = wide(&run_command(&exe));
        // SAFETY: cadenas UTF-16 terminadas en NUL; el tamaño va en bytes
        // e incluye el NUL final, como pide REG_SZ.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        }
    } else {
        // SAFETY: cadenas UTF-16 terminadas en NUL.
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) };
        // Ya no estaba: nada que quitar.
        if r == windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND {
            0
        } else {
            r
        }
    };
    if r == 0 {
        Ok(())
    } else {
        Err(tf!("error {} del registro", r))
    }
}

#[cfg(not(windows))]
pub fn autostart() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_autostart(_on: bool) -> Result<(), String> {
    Err(t!("solo en Windows").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_round_trip() {
        assert_eq!(AppPrefs::parse(""), AppPrefs::default());
        let p = AppPrefs {
            start_in_tray: true,
            zoom: 120,
            compact: true,
            reduce_motion: true,
            always_animate: true,
            bubbles: true,
            day_labels: false,
            language: Some(Idioma::Pt),
        };
        assert_eq!(AppPrefs::parse(&p.to_text()), p);
    }

    #[test]
    fn broken_lines_keep_defaults_and_zoom_is_clamped() {
        let p = AppPrefs::parse("basura\nbandeja=sí\ntamano=300\ncompacto = 1\r\nsin_movimiento=0");
        assert!(!p.start_in_tray);
        assert_eq!(p.zoom, ZOOM_MAX);
        assert_eq!(AppPrefs::parse("idioma=fr").language, None);
        assert!(p.compact);
        assert_eq!(AppPrefs::parse("tamano=10").zoom, ZOOM_MIN);
        assert_eq!(AppPrefs::parse("tamano=114").zoom, 110);
        assert_eq!(AppPrefs::parse("tamano=x").zoom, ZOOM_DEFAULT);
    }

    #[test]
    fn zoom_steps_stop_at_the_ends() {
        assert_eq!(zoom_step(100, 1), 110);
        assert_eq!(zoom_step(100, -1), 90);
        assert_eq!(zoom_step(150, 1), 150);
        assert_eq!(zoom_step(80, -1), 80);
        assert_eq!(zoom_step(130, 0), 100);
    }

    #[test]
    fn run_value_quotes_the_path() {
        let p = std::path::Path::new(r"C:\Program Files\DisCol\discol.exe");
        assert_eq!(run_command(p), r#""C:\Program Files\DisCol\discol.exe""#);
    }
}
