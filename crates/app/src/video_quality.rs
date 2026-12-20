//! Calidad de la pantalla compartida (Go Live), la pantalla que se emite y
//! el límite de Discord según la suscripción.
//!
//! Tres resoluciones: 720p a 60 fps, y 1080p y 2K (1440p) a 60, 90 o 120
//! fps. DisCol emite lo que el usuario pide; Discord anuncia para Go Live
//! 720p30 sin Nitro, 1080p60 con Nitro Basic y hasta 4K60 con Nitro, y
//! puede rebajar lo que reciben los demás. El diálogo lo dice con claridad.
//!
//! La elección vive en atómicos del proceso (un byte) y se guarda en
//! `%LOCALAPPDATA%\DiscordLigero\video.ini` (`resolucion=`, `fps=`, y el
//! audio de lo compartido en `audio=` y `volumen=`): un
//! archivo propio para no pisar `ajustes.ini`. La interfaz la cambia en el
//! diálogo de «Compartir pantalla» y el hilo de red la lee al lanzar el
//! auxiliar y al anunciar el flujo (op 12). Con una emisión en marcha,
//! [`apply_live`] despierta a ese hilo y lo nuevo se aplica sin cortarla.

#[path = "video_windows.rs"]
mod video_windows;
pub use video_windows::{minimized, windows};

#[path = "share_previews.rs"]
pub mod previews;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resolution {
    /// 1280 × 720.
    P720,
    /// 1920 × 1080.
    P1080,
    /// 2560 × 1440 (2K).
    P1440,
}

/// Lo que se elige en el diálogo: resolución y fotogramas por segundo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quality {
    pub res: Resolution,
    /// 60, 90 o 120 (720p siempre 60).
    pub fps: u32,
}

/// Lo que se codifica y se anuncia a Discord para una calidad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}

/// Suscripción leída del READY (`user.premium_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Premium {
    None,
    Basic,
    Nitro,
}

/// Los fps que se pueden pedir en 1080p y 2K.
pub const FPS: [u32; 3] = [60, 90, 120];

impl Resolution {
    pub const ALL: [Self; 3] = [Self::P720, Self::P1080, Self::P1440];

    pub fn index(self) -> u8 {
        self as u8
    }

    pub fn from_index(i: i32) -> Self {
        Self::ALL[i.clamp(0, 2) as usize]
    }

    pub fn size(self) -> (u32, u32) {
        match self {
            Self::P720 => (1280, 720),
            Self::P1080 => (1920, 1080),
            Self::P1440 => (2560, 1440),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "2K (1440p)",
        }
    }

    /// Solo 1080p y 2K dejan elegir 90 o 120 fps.
    pub fn fps_configurable(self) -> bool {
        self != Self::P720
    }
}

impl Default for Quality {
    fn default() -> Self {
        Self::new(Resolution::P1080, 60)
    }
}

impl Quality {
    /// Ajusta los fps a los permitidos para la resolución.
    pub fn new(res: Resolution, fps: u32) -> Self {
        let fps = if res.fps_configurable() {
            *FPS.iter().find(|&&f| f >= fps).unwrap_or(&120)
        } else {
            60
        };
        Self { res, fps }
    }

    /// Índice de los fps en [`FPS`] (0 = 60).
    pub fn fps_index(self) -> u8 {
        FPS.iter().position(|&f| f == self.fps).unwrap_or(0) as u8
    }

    pub fn with_fps_index(self, i: i32) -> Self {
        Self::new(self.res, FPS[i.clamp(0, 2) as usize])
    }

    pub fn with_res(self, res: Resolution) -> Self {
        Self::new(res, self.fps)
    }

    /// Bitrate acorde: unos 4 Mbit/s en 720p60, 8 en 1080p60 y 12 en
    /// 1440p60; más fps piden más bits. 20 Mbit/s es el techo del auxiliar.
    pub fn limits(self) -> Limits {
        let (width, height) = self.res.size();
        let kbps = match (self.res, self.fps) {
            (Resolution::P720, _) => 4_000,
            (Resolution::P1080, 60) => 8_000,
            (Resolution::P1080, 90) => 10_000,
            (Resolution::P1080, _) => 12_000,
            (Resolution::P1440, 60) => 12_000,
            (Resolution::P1440, 90) => 16_000,
            (Resolution::P1440, _) => 20_000,
        };
        Limits {
            width,
            height,
            fps: self.fps,
            kbps,
        }
    }

    pub fn label(self) -> String {
        tf!("{} · {} fps", self.res.name(), self.fps)
    }

    fn pack(self) -> u8 {
        self.res.index() | (self.fps_index() << 2)
    }

    fn unpack(b: u8) -> Self {
        Self::new(
            Resolution::from_index(i32::from(b & 3)),
            FPS[usize::from((b >> 2) & 3).min(2)],
        )
    }

    /// `video.ini`: lo desconocido o roto deja el valor por defecto.
    pub fn parse(text: &str) -> Self {
        let mut res = Quality::default().res;
        let mut fps = 60;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match (k.trim(), v.trim()) {
                ("resolucion", "720") => res = Resolution::P720,
                ("resolucion", "1080") => res = Resolution::P1080,
                ("resolucion", "1440") => res = Resolution::P1440,
                ("fps", v) => fps = v.parse().unwrap_or(60),
                _ => {}
            }
        }
        Self::new(res, fps)
    }

    pub fn to_text(self) -> String {
        format!("resolucion={}\nfps={}\n", self.res.size().1, self.fps)
    }
}

impl Premium {
    /// `premium_type` de Discord: 0 ninguno, 1 Nitro Classic, 2 Nitro,
    /// 3 Nitro Basic.
    pub fn from_type(t: u8) -> Self {
        match t {
            1 | 2 => Self::Nitro,
            3 => Self::Basic,
            _ => Self::None,
        }
    }

    /// Lo máximo que Discord anuncia para un Go Live: (alto, fps).
    pub fn cap(self) -> (u32, u32) {
        match self {
            Self::None => (720, 30),
            Self::Basic => (1080, 60),
            Self::Nitro => (2160, 60),
        }
    }

    /// La resolución más alta que cabe en el límite (para la etiqueta
    /// «Nitro» del diálogo).
    pub fn max_res(self) -> Resolution {
        let (h, _) = self.cap();
        *Resolution::ALL
            .iter()
            .rev()
            .find(|r| r.size().1 <= h)
            .unwrap_or(&Resolution::P720)
    }
}

/// Se lee de `video.ini` la primera vez que se pide ([`chosen`]).
static CHOSEN: AtomicU8 = AtomicU8::new(0);
/// 0xff: aún no llegó el READY (se trata como sin Nitro).
static PREMIUM: AtomicU8 = AtomicU8::new(0xff);
static SOURCE: Mutex<Option<Source>> = Mutex::new(None);

/// Lo que el usuario eligió compartir en el diálogo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Un punto de la pantalla, en coordenadas virtuales.
    Screen(i32, i32),
    /// Una ventana y su proceso dueño.
    Window { hwnd: isize, pid: u32 },
}

pub fn set_premium(premium_type: u8) {
    PREMIUM.store(premium_type, Ordering::Relaxed);
}

/// El tipo tal como lo da Discord; 0 si no se sabe.
pub fn premium_type() -> u8 {
    match PREMIUM.load(Ordering::Relaxed) {
        0xff => 0,
        t => t,
    }
}

pub fn premium() -> Premium {
    Premium::from_type(PREMIUM.load(Ordering::Relaxed))
}

/// La calidad que eligió el usuario, que es también la que se emite:
/// Discord puede rebajarla para quien mira, pero DisCol envía lo pedido.
pub fn chosen() -> Quality {
    // Una sola vez, y los demás hilos esperan: lo leído nunca pisa lo que
    // el usuario acaba de elegir.
    static LOADED: Once = Once::new();
    LOADED.call_once(|| {
        let text = path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        let (on, volume) = parse_audio(&text);
        CHOSEN.store(Quality::parse(&text).pack(), Ordering::Relaxed);
        AUDIO.store(on, Ordering::Relaxed);
        VOLUME.store(volume, Ordering::Relaxed);
    });
    Quality::unpack(CHOSEN.load(Ordering::Relaxed))
}

/// Elige y guarda (si cambió).
pub fn choose(q: Quality) {
    chosen();
    let old = CHOSEN.swap(q.pack(), Ordering::Relaxed);
    if old != q.pack() {
        save(q);
    }
}

pub fn set_source(source: Option<Source>) {
    *SOURCE.lock().unwrap_or_else(|p| p.into_inner()) = source;
}

/// Nombre de lo elegido, como en la lista: «brave · Título».
static NAME: Mutex<String> = Mutex::new(String::new());

pub fn set_name(name: String) {
    *NAME.lock().unwrap_or_else(|p| p.into_inner()) = name;
}

pub fn name() -> String {
    NAME.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// El programa de una línea «programa · Título».
fn program(name: &str) -> String {
    name.split(" · ").next().unwrap_or("").to_lowercase()
}

/// Un navegador reproduce todas sus pestañas con el mismo proceso de audio:
/// no se puede separar una.
pub fn is_browser(name: &str) -> bool {
    matches!(
        program(name).as_str(),
        "brave"
            | "chrome"
            | "chromium"
            | "msedge"
            | "firefox"
            | "opera"
            | "opera_gx"
            | "vivaldi"
            | "arc"
            | "zen"
            | "librewolf"
            | "waterfox"
    )
}

/// ¿Puede ser DRM lo que sale en negro? En una pantalla, un navegador o un
/// reproductor sí; un editor o una terminal negros son así.
pub fn may_be_protected(source: Option<Source>, name: &str) -> bool {
    matches!(source, Some(Source::Screen(..)))
        || is_browser(name)
        || [
            "netflix",
            "max",
            "hbo",
            "disney",
            "primevideo",
            "applicationframehost",
            "wwahost",
        ]
        .iter()
        .any(|p| program(name).starts_with(p))
}

/// El audio de lo compartido: encendido y volumen (0–[`MAX_VOLUME`] %).
pub const MAX_VOLUME: u8 = 200;
static AUDIO: AtomicBool = AtomicBool::new(true);
static VOLUME: AtomicU8 = AtomicU8::new(100);
static LIVE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn audio_on() -> bool {
    chosen();
    AUDIO.load(Ordering::Relaxed)
}

pub fn volume() -> u8 {
    chosen();
    VOLUME.load(Ordering::Relaxed)
}

/// Aplica ya. Se guarda al soltar el control ([`store`]), no en cada paso.
pub fn set_audio(on: bool, volume: u8) {
    chosen();
    VOLUME.store(volume.min(MAX_VOLUME), Ordering::Relaxed);
    if AUDIO.swap(on, Ordering::Relaxed) != on {
        apply_live();
    }
}

/// Guarda calidad y audio.
pub fn store() {
    save(chosen());
}

/// Hay algo nuevo que aplicar a la emisión en marcha.
pub fn apply_live() {
    LIVE.notify_one();
}

pub async fn live_change() {
    LIVE.notified().await;
}

pub fn source() -> Option<Source> {
    *SOURCE.lock().unwrap_or_else(|p| p.into_inner())
}

fn path() -> Option<std::path::PathBuf> {
    // Las pruebas y la app falsa no tocan los ajustes reales.
    if cfg!(any(test, feature = "mock")) {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        std::path::PathBuf::from(base)
            .join("DiscordLigero")
            .join("video.ini"),
    )
}

/// `audio=` (`si`/`no`) y `volumen=` de `video.ini`; por defecto, con audio
/// al 100 %.
fn parse_audio(text: &str) -> (bool, u8) {
    let mut out = (true, 100);
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        match (k.trim(), v.trim()) {
            ("audio", v) => out.0 = v != "no",
            ("volumen", v) => out.1 = v.parse().unwrap_or(100).min(MAX_VOLUME),
            _ => {}
        }
    }
    out
}

fn audio_text(on: bool, volume: u8) -> String {
    format!("audio={}\nvolumen={volume}\n", if on { "si" } else { "no" })
}

fn save(q: Quality) {
    if let Some(p) = path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let audio = audio_text(
            AUDIO.load(Ordering::Relaxed),
            VOLUME.load(Ordering::Relaxed),
        );
        let _ = std::fs::write(p, q.to_text() + &audio);
    }
}

/// El aviso para el usuario si pidió más de lo que Discord anuncia para su
/// cuenta. DisCol emite igualmente lo pedido.
pub fn notice(q: Quality, premium: Premium) -> Option<String> {
    let (h, fps) = premium.cap();
    if q.res.size().1 <= h && q.fps <= fps {
        return None;
    }
    let account = match premium {
        Premium::None => t!("Sin Nitro, Discord limita Go Live a 720p y 30 fps"),
        Premium::Basic => t!("Con Nitro Basic, Discord limita Go Live a 1080p y 60 fps"),
        Premium::Nitro => t!("Discord limita Go Live a 60 fps, también con Nitro"),
    };
    Some(tf!(
        "{}. DisCol emite a {}, pero Discord puede rebajar lo que \
         reciben los demás.",
        account,
        q.label()
    ))
}

/// Una pantalla conectada, en el orden de Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub label: String,
    /// Su centro, en coordenadas virtuales: lo que recibe el auxiliar.
    pub at: (i32, i32),
    /// Izquierda, arriba, ancho y alto.
    pub rect: (i32, i32, i32, i32),
    pub primary: bool,
}

/// Una línea de la lista: «Pantalla 1 · 2560 × 1440 (principal)».
pub fn screen_label(n: usize, width: i32, height: i32, primary: bool) -> String {
    tf!(
        "Pantalla {} · {} × {}{}",
        n,
        width,
        height,
        if primary { t!(" (principal)") } else { "" }
    )
}

/// Las pantallas conectadas (16 como mucho).
#[cfg(windows)]
pub fn screens() -> Vec<Screen> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    };
    const MONITORINFOF_PRIMARY: u32 = 1;

    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        // SAFETY: `data` es el `Vec` que pasa `screens`, vivo durante la
        // enumeración, que es síncrona y en este mismo hilo.
        let out = unsafe { &mut *(data as *mut Vec<(RECT, bool)>) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: HMONITOR de la enumeración y estructura con su tamaño.
        if out.len() < 16 && unsafe { GetMonitorInfoW(m, &mut info) } != 0 {
            out.push((info.rcMonitor, info.dwFlags & MONITORINFOF_PRIMARY != 0));
        }
        1
    }

    let mut rects: Vec<(RECT, bool)> = Vec::new();
    // SAFETY: sin HDC ni recorte; el callback solo usa `rects`, vivo hasta
    // que vuelve la llamada.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(each),
            &raw mut rects as LPARAM,
        )
    };
    rects
        .into_iter()
        .enumerate()
        .map(|(i, (r, primary))| Screen {
            label: screen_label(i + 1, r.right - r.left, r.bottom - r.top, primary),
            at: (
                r.left + (r.right - r.left) / 2,
                r.top + (r.bottom - r.top) / 2,
            ),
            rect: (r.left, r.top, r.right - r.left, r.bottom - r.top),
            primary,
        })
        .collect()
}

#[cfg(not(windows))]
pub fn screens() -> Vec<Screen> {
    Vec::new()
}

/// Fotogramas enviados por segundo, en ventanas de [`Meter::WINDOW`]: lo
/// que el auxiliar consigue de verdad, frente a lo pedido.
pub struct Meter {
    since: Option<Instant>,
    frames: u32,
    pub asked: u32,
    /// Ya se avisó al usuario de que no llega (una vez por emisión).
    warned: bool,
}

/// Una medida cerrada.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measured {
    pub fps: f64,
    /// La primera vez que no llega al 85 % de lo pedido.
    pub warn: bool,
}

impl Meter {
    pub const WINDOW: Duration = Duration::from_secs(5);

    pub fn new(asked: u32) -> Self {
        Self {
            since: None,
            frames: 0,
            asked,
            warned: false,
        }
    }

    pub fn frame(&mut self, now: Instant) -> Option<Measured> {
        let since = *self.since.get_or_insert(now);
        self.frames += 1;
        let elapsed = now.saturating_duration_since(since);
        if elapsed < Self::WINDOW {
            return None;
        }
        // Intervalos entre el primero y este: frames − 1.
        let fps = f64::from(self.frames - 1) / elapsed.as_secs_f64();
        self.since = Some(now);
        self.frames = 1;
        let low = fps < f64::from(self.asked) * 0.85;
        let warn = low && !self.warned;
        self.warned |= low;
        Some(Measured { fps, warn })
    }
}

/// El aviso si el equipo no llega a los fps pedidos.
pub fn slow_notice(m: Measured, asked: u32) -> String {
    tf!(
        "La pantalla se emite a {} fps de {} pedidos: el equipo no llega. \
         Prueba con menos fps o menos resolución.",
        format_args!("{:.0}", m.fps),
        asked
    )
}

/// Los atómicos son del proceso: las pruebas que los cambian, de una en una.
#[cfg(test)]
pub static TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_qualities_and_their_fps() {
        assert_eq!(Quality::new(Resolution::P720, 120).fps, 60);
        for res in [Resolution::P1080, Resolution::P1440] {
            for (i, fps) in FPS.iter().enumerate() {
                let q = Quality::new(res, *fps);
                assert_eq!(q.fps_index() as usize, i);
                assert_eq!(q.limits().fps, *fps);
                assert_eq!(q.with_fps_index(i as i32), q);
            }
            assert_eq!(Quality::new(res, 75).fps, 90);
            assert_eq!(Quality::new(res, 500).fps, 120);
        }
        let l = Quality::new(Resolution::P1440, 120).limits();
        assert_eq!(
            (l.width, l.height, l.fps, l.kbps),
            (2560, 1440, 120, 20_000)
        );
        let l = Quality::new(Resolution::P720, 60).limits();
        assert_eq!((l.width, l.height, l.fps), (1280, 720, 60));
        // 720p no deja subir los fps; al volver a 1080p se recuerdan 60.
        let q = Quality::new(Resolution::P1080, 120).with_res(Resolution::P720);
        assert_eq!(q.fps, 60);
        // Más resolución o más fps, nunca menos bits; dentro del techo.
        let mut last = 0;
        for res in Resolution::ALL {
            for fps in FPS {
                let k = Quality::new(res, fps).limits().kbps;
                assert!(k >= last && k <= 20_000);
                last = k;
            }
        }
    }

    #[test]
    fn packs_and_saves() {
        for res in Resolution::ALL {
            for fps in FPS {
                let q = Quality::new(res, fps);
                assert_eq!(Quality::unpack(q.pack()), q);
                assert_eq!(Quality::parse(&q.to_text()), q);
            }
        }
        assert_eq!(Quality::parse(""), Quality::default());
        assert_eq!(Quality::parse("resolucion=4k\nfps=x"), Quality::default());
        assert_eq!(
            Quality::parse("fps=90\nresolucion=1440\n"),
            Quality::new(Resolution::P1440, 90)
        );
    }

    #[test]
    fn audio_settings_and_programs() {
        assert_eq!(parse_audio(""), (true, 100));
        assert_eq!(parse_audio(&audio_text(false, 140)), (false, 140));
        assert_eq!(parse_audio("audio=no\nvolumen=250"), (false, 200));
        assert_eq!(parse_audio("volumen=999"), (true, 100));
        // Un archivo con las dos partes se lee entero.
        let both = Quality::default().to_text() + &audio_text(false, 7);
        assert_eq!(Quality::parse(&both), Quality::default());
        assert_eq!(parse_audio(&both), (false, 7));
        assert!(is_browser("brave · HBO Max"));
        assert!(!is_browser("notepad · brave · x"));
        let window = Some(Source::Window { hwnd: 1, pid: 1 });
        assert!(may_be_protected(window, "msedge · Netflix"));
        assert!(!may_be_protected(window, "Code · main.rs"));
        assert!(may_be_protected(Some(Source::Screen(0, 0)), "Pantalla 1"));
    }

    #[test]
    fn premium_caps_and_notice() {
        assert_eq!(Premium::from_type(0).max_res(), Resolution::P720);
        assert_eq!(Premium::from_type(3).max_res(), Resolution::P1080);
        assert_eq!(Premium::from_type(2).max_res(), Resolution::P1440);
        assert_eq!(Premium::from_type(1).max_res(), Resolution::P1440);
        assert_eq!(Premium::from_type(0xff), Premium::None);
        let q720 = Quality::new(Resolution::P720, 60);
        // Sin Nitro, incluso 720p60 pasa de los 30 fps de Discord.
        assert!(notice(q720, Premium::None).unwrap().contains("Sin Nitro"));
        assert!(notice(q720, Premium::Basic).is_none());
        let q = Quality::new(Resolution::P1440, 60);
        let n = notice(q, Premium::Basic).unwrap();
        assert!(n.contains("1080p") && n.contains("2K (1440p) · 60 fps"));
        assert!(notice(q, Premium::Nitro).is_none());
        let fast = Quality::new(Resolution::P1080, 120);
        assert!(notice(fast, Premium::Nitro).unwrap().contains("60 fps"));
    }

    #[test]
    fn screen_labels() {
        assert_eq!(
            screen_label(1, 2560, 1440, true),
            "Pantalla 1 · 2560 × 1440 (principal)"
        );
        assert_eq!(
            screen_label(2, 1920, 1080, false),
            "Pantalla 2 · 1920 × 1080"
        );
    }

    #[cfg(windows)]
    #[test]
    fn screens_are_listed() {
        // Puede no haber pantallas en una sesión sin escritorio.
        let all = screens();
        assert!(all.iter().all(|s| s.label.starts_with("Pantalla ")));
        assert!(all.iter().filter(|s| s.primary).count() <= 1);
    }

    #[test]
    fn meter_measures_and_warns_once() {
        let t0 = Instant::now();
        let mut m = Meter::new(120);
        let mut out = Vec::new();
        // 60 fps reales durante 11 s.
        for i in 0..=660u32 {
            if let Some(r) = m.frame(t0 + Duration::from_micros(16_667) * i) {
                out.push(r);
            }
        }
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|r| (r.fps - 60.0).abs() < 0.5), "{out:?}");
        assert!(out[0].warn && !out[1].warn);
        let mut ok = Meter::new(60);
        for i in 0..=400u32 {
            if let Some(r) = ok.frame(t0 + Duration::from_micros(16_667) * i) {
                assert!(!r.warn);
            }
        }
        assert!(slow_notice(out[0], 120).contains("60 fps de 120"));
    }

    #[test]
    fn chosen_round_trip() {
        let _one = TEST.blocking_lock();
        choose(Quality::new(Resolution::P1440, 90));
        assert_eq!(chosen(), Quality::new(Resolution::P1440, 90));
        let window = Source::Window { hwnd: 7, pid: 9 };
        set_source(Some(window));
        assert_eq!(source(), Some(window));
        set_source(None);
        choose(Quality::default());
    }
}
