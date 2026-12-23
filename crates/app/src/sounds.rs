//! Sonidos elegidos: el aviso de un servidor o de una persona y el que suena
//! cuando esa persona entra en nuestra llamada. Cada uno es de fábrica
//! ([`CHIMES`]) o un archivo propio, copiado a la carpeta de ajustes.
//!
//! En memoria solo están las elecciones; el archivo se lee al sonar y el
//! hilo y el altavoz existen mientras suena.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use dl_voice::{CHIMES, Clip, Cue, CuePlayer, FRAME_SAMPLES, SAMPLE_RATE, StereoFrame};

#[path = "sound_events.rs"]
pub(crate) mod events;
pub(crate) use events::{connect, notification, on_update, outgoing};

use crate::voice_note::Speaker;
use crate::{audio_prefs, prefs};

/// Un sonido propio dura y pesa esto como mucho.
pub const MAX_SECONDS: u64 = 5;
pub const MAX_BYTES: u64 = 1024 * 1024;
/// Elecciones guardadas como mucho.
const MAX_ENTRIES: usize = 256;
const FILE: &str = "sonidos.ini";

const TOO_BIG: &str = "El archivo pesa más de 1 MB.";
const TOO_LONG: &str = "El sonido dura más de 5 segundos.";
const UNKNOWN: &str = "No se entiende ese archivo. Vale un WAV, OGG o MP3.";
const NOT_COPIED: &str = "No se pudo copiar el archivo.";

/// Para quién es un sonido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Avisos de un servidor.
    Server,
    /// Avisos de una persona; gana al del servidor.
    Friend,
    /// Esa persona entra en nuestra llamada.
    Join,
}

impl Kind {
    const ALL: [(Kind, &'static str); 3] = [
        (Kind::Server, "servidor"),
        (Kind::Friend, "persona"),
        (Kind::Join, "entrada"),
    ];
}

/// Qué suena. Sin elección guardada suena lo de siempre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Silent,
    /// Índice en [`CHIMES`].
    Factory(u8),
    /// Copia en la carpeta de sonidos, y el nombre del original.
    File(u64, String),
}

impl Choice {
    fn parse(s: &str) -> Option<Self> {
        let (kind, rest) = s.split_at_checked(1)?;
        match kind {
            "-" => Some(Choice::Silent),
            "f" => Some(Choice::Factory(rest.parse().ok()?)),
            "a" => {
                let (hash, name) = rest.split_once(',')?;
                Some(Choice::File(
                    u64::from_str_radix(hash, 16).ok()?,
                    name.into(),
                ))
            }
            _ => None,
        }
    }

    fn text(&self) -> String {
        match self {
            Choice::Silent => "-".into(),
            Choice::Factory(i) => format!("f{i}"),
            Choice::File(hash, name) => format!("a{hash:x},{name}"),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Choice::Silent => t!("Ninguno"),
            Choice::Factory(i) => t!(CHIMES.get(usize::from(*i)).unwrap_or(&CHIMES[0]).name),
            Choice::File(_, name) => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub id: u64,
    pub choice: Choice,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Book(Vec<Entry>);

impl Book {
    /// Una línea `servidor|persona|entrada=<id>,<elección>` por sonido; lo
    /// roto se ignora.
    fn parse(s: &str) -> Self {
        let mut book = Book::default();
        for line in s.lines() {
            let entry = line.split_once('=').and_then(|(kind, rest)| {
                let kind = Kind::ALL.iter().find(|k| k.1 == kind.trim())?.0;
                let (id, choice) = rest.trim().split_once(',')?;
                Some((kind, id.parse().ok()?, Choice::parse(choice)?))
            });
            if let Some((kind, id, choice)) = entry {
                book.set(kind, id, Some(choice));
            }
        }
        book
    }

    fn text(&self) -> String {
        let name = |k: Kind| Kind::ALL.iter().find(|x| x.0 == k).map_or("", |x| x.1);
        self.0
            .iter()
            .map(|e| format!("{}={},{}\n", name(e.kind), e.id, e.choice.text()))
            .collect()
    }

    fn get(&self, kind: Kind, id: u64) -> Option<&Choice> {
        self.0
            .iter()
            .find(|e| e.kind == kind && e.id == id)
            .map(|e| &e.choice)
    }

    fn set(&mut self, kind: Kind, id: u64, choice: Option<Choice>) {
        self.0.retain(|e| e.kind != kind || e.id != id);
        let Some(choice) = choice else { return };
        if self.0.len() >= MAX_ENTRIES {
            self.0.remove(0);
        }
        self.0.push(Entry { kind, id, choice });
    }

    /// El aviso de un mensaje: el de la persona o el del servidor.
    fn notice(&self, guild: Option<u64>, author: u64) -> Option<Choice> {
        self.get(Kind::Friend, author)
            .or_else(|| self.get(Kind::Server, guild?))
            .cloned()
    }

    fn uses(&self, file: u64) -> bool {
        self.0
            .iter()
            .any(|e| matches!(e.choice, Choice::File(h, _) if h == file))
    }
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);

fn slot() -> MutexGuard<'static, Option<Book>> {
    BOOK.lock().unwrap_or_else(|p| p.into_inner())
}

fn with<R>(f: impl FnOnce(&mut Book) -> R) -> R {
    f(slot().get_or_insert_with(|| {
        prefs::read(FILE)
            .map(|s| Book::parse(&s))
            .unwrap_or_default()
    }))
}

pub fn get(kind: Kind, id: u64) -> Option<Choice> {
    with(|b| b.get(kind, id).cloned())
}

pub fn all() -> Vec<Entry> {
    with(|b| b.0.clone())
}

pub fn notice(guild: Option<u64>, author: u64) -> Option<Choice> {
    with(|b| b.notice(guild, author))
}

/// Guarda la elección (`None`: lo de siempre) y borra el archivo que ya no
/// use nadie.
pub fn set(kind: Kind, id: u64, choice: Option<Choice>) {
    let (text, orphan) = with(|b| {
        let before = b.get(kind, id).cloned();
        b.set(kind, id, choice);
        let orphan = match before {
            Some(Choice::File(h, _)) if !b.uses(h) => Some(h),
            _ => None,
        };
        (b.text(), orphan)
    });
    prefs::save(FILE, &text);
    if let Some(h) = orphan {
        let _ = std::fs::remove_file(folder().join(format!("{h:x}")));
    }
}

/// Las copias de los archivos propios. Las pruebas y la app falsa usan una
/// carpeta temporal suya.
fn folder() -> PathBuf {
    prefs::file("sonidos").unwrap_or_else(|| {
        std::env::temp_dir().join(format!("discol-sonidos-prueba-{}", std::process::id()))
    })
}

/// El archivo de una elección [`Choice::File`].
pub fn data(hash: u64) -> Option<Arc<[u8]>> {
    read(&folder().join(format!("{hash:x}"))).ok()
}

fn read(path: &Path) -> Result<Arc<[u8]>, &'static str> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|_| t!(crate::files::UNREADABLE))?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| t!(crate::files::UNREADABLE))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(t!(TOO_BIG));
    }
    Ok(bytes.into())
}

/// Comprueba un archivo del usuario (tamaño, formato, duración) y lo copia.
/// Lo decodifica entero: nunca en el hilo de la interfaz.
pub fn import(path: &Path) -> Result<Choice, &'static str> {
    let bytes = read(path)?;
    let rate = u64::from(SAMPLE_RATE);
    // Se mide algo más para distinguir «largo» de «no se entiende».
    let samples = Clip::open(Arc::clone(&bytes))
        .ok_or(t!(UNKNOWN))?
        .measure(MAX_SECONDS * 4 * rate)
        .ok_or(t!(TOO_LONG))?;
    // Los codecs añaden unas muestras al final.
    if samples > MAX_SECONDS * rate + rate / 10 {
        return Err(t!(TOO_LONG));
    }
    let mut h = std::hash::DefaultHasher::new();
    bytes.hash(&mut h);
    let hash = h.finish();
    let dir = folder();
    std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(dir.join(format!("{hash:x}")), &bytes))
        .map_err(|_| t!(NOT_COPIED))?;
    let name: String = path
        .file_stem()
        .map(|n| dl_core::text::display_line(&n.to_string_lossy()))
        .unwrap_or_default()
        .chars()
        .take(40)
        .collect();
    Ok(Choice::File(hash, name))
}

// ------------------------------------------------------------------ sonar

/// El número del último sonido: uno nuevo corta el anterior.
static TURN: AtomicU64 = AtomicU64::new(0);

enum Source {
    Cue(CuePlayer),
    Clip(Clip),
    Ring(u64),
}

impl Source {
    fn of(choice: &Choice) -> Option<Self> {
        match choice {
            Choice::Silent => None,
            Choice::Factory(i) => {
                let mut p = CuePlayer::new();
                p.play(Cue::Chime(*i));
                Some(Source::Cue(p))
            }
            Choice::File(hash, _) => Clip::open(data(*hash)?).map(Source::Clip),
        }
    }

    /// 20 ms más; `false`: se acabó.
    fn frame(&mut self, out: &mut StereoFrame, gain: f32) -> bool {
        out.fill(0.);
        match self {
            Source::Cue(p) => {
                if !p.playing() {
                    return false;
                }
                p.mix_into(out, gain);
            }
            Source::Ring(at) => {
                if *at >= crate::call::RING_ON.as_millis() as u64 * u64::from(SAMPLE_RATE) / 1000 {
                    return false;
                }
                for pair in out.as_chunks_mut::<2>().0 {
                    pair.fill(crate::call::ring_sample(*at, SAMPLE_RATE) * gain);
                    *at += 1;
                }
            }
            Source::Clip(c) => {
                if !c.frame(out) {
                    return false;
                }
                for x in out {
                    *x = (*x * gain).clamp(-1., 1.);
                }
            }
        }
        true
    }
}

/// Hace sonar una elección en su propio hilo, con el volumen de los sonidos.
pub fn play(choice: &Choice) {
    if *choice == Choice::Silent {
        return;
    }
    let choice = choice.clone();
    let gain = f32::from(audio_prefs::get().cue_volume) / 100.;
    spawn(gain, move || Source::of(&choice));
}

fn spawn(gain: f32, make: impl FnOnce() -> Option<Source> + Send + 'static) {
    if gain <= 0. || crate::guard::hidden() {
        return;
    }
    let turn = TURN.fetch_add(1, Ordering::Relaxed) + 1;
    let _ = std::thread::Builder::new()
        .name("aviso".into())
        .spawn(move || {
            if TURN.load(Ordering::Relaxed) == turn
                && let Some(source) = make()
            {
                playing(turn, source, gain);
            }
        });
}

fn playing(turn: u64, mut source: Source, gain: f32) {
    let Some(mut speaker) = Speaker::open() else {
        return;
    };
    let mut frame = [0.; 2 * FRAME_SAMPLES];
    let mut left = MAX_SECONDS * 50 + 25;
    loop {
        if crate::guard::hidden() || TURN.load(Ordering::Relaxed) != turn || speaker.lost() {
            return;
        }
        for _ in 0..speaker.wanted() {
            left = left.saturating_sub(1);
            if left == 0 || !source.frame(&mut frame, gain) {
                // Lo que queda en el altavoz.
                std::thread::sleep(Duration::from_millis(120));
                return;
            }
            speaker.push(&frame);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// ¿Deja Windows sonar un aviso ahora? No durante un juego a pantalla
/// completa, una presentación o las horas de silencio.
pub fn may_sound() -> bool {
    if crate::guard::hidden() {
        return false;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::{
            QUNS_ACCEPTS_NOTIFICATIONS, SHQueryUserNotificationState,
        };
        let mut state = 0;
        // SAFETY: solo escribe el estado en `state`.
        unsafe {
            SHQueryUserNotificationState(&mut state) < 0 || state == QUNS_ACCEPTS_NOTIFICATIONS
        }
    }
    #[cfg(not(windows))]
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn wav(seconds: f32) -> Vec<u8> {
        let n = (8000. * seconds) as u32;
        let mut v = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        v.extend(16u32.to_le_bytes());
        v.extend([1, 0, 1, 0]);
        v.extend(8000u32.to_le_bytes());
        v.extend(16000u32.to_le_bytes());
        v.extend([2, 0, 16, 0]);
        v.extend(b"data");
        v.extend((n * 2).to_le_bytes());
        for i in 0..n {
            v.extend((((i as f32 * 0.3).sin() * 9000.) as i16).to_le_bytes());
        }
        v
    }

    #[test]
    fn choices_round_trip_and_garbage_is_ignored() {
        let mut b = Book::default();
        b.set(Kind::Server, 1, Some(Choice::Factory(3)));
        b.set(Kind::Friend, 1, Some(Choice::Silent));
        b.set(
            Kind::Join,
            2,
            Some(Choice::File(0xabc, "Mi, sonido=1".into())),
        );
        assert_eq!(Book::parse(&b.text()), b);
        let bad = "servidor=x,f1\npersona=1\nentrada=1,z\nentrada=1,a\nhola\n=\nservidor=1,ñ";
        assert_eq!(Book::parse(bad), Book::default());
    }

    #[test]
    fn a_person_wins_over_the_server() {
        let mut b = Book::default();
        b.set(Kind::Server, 10, Some(Choice::Factory(1)));
        b.set(Kind::Friend, 20, Some(Choice::Factory(2)));
        assert_eq!(b.notice(Some(10), 20), Some(Choice::Factory(2)));
        assert_eq!(b.notice(Some(10), 21), Some(Choice::Factory(1)));
        assert_eq!(b.notice(None, 21), None);
        // Los ids de personas y servidores no se mezclan.
        assert_eq!(b.notice(Some(20), 10), None);
        b.set(Kind::Friend, 20, None);
        assert_eq!(b.notice(None, 20), None);
    }

    #[test]
    fn own_files_are_checked_copied_and_removed() {
        let dir = std::env::temp_dir().join(format!("discol-sonido-t-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        assert_eq!(import(&put("a.wav", &wav(6.))), Err(TOO_LONG));
        assert_eq!(import(&put("b.txt", b"hola")), Err(UNKNOWN));
        let big = vec![0; MAX_BYTES as usize + 1];
        assert_eq!(import(&put("c.wav", &big)), Err(TOO_BIG));
        assert!(import(&dir.join("nada")).is_err());

        let ok = import(&put("Mi sonido.wav", &wav(1.))).unwrap();
        assert_eq!(ok.label(), "Mi sonido");
        let Choice::File(hash, _) = ok.clone() else {
            panic!()
        };
        assert!(data(hash).is_some());
        // Dos lo usan: al quitar uno, el archivo se queda.
        set(Kind::Friend, 900, Some(ok.clone()));
        set(Kind::Join, 900, Some(ok));
        set(Kind::Friend, 900, None);
        assert!(data(hash).is_some());
        set(Kind::Join, 900, Some(Choice::Factory(0)));
        assert!(data(hash).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
        let _ = std::fs::remove_dir_all(folder());
    }

    #[test]
    fn every_factory_sound_ends() {
        for i in 0..CHIMES.len() as u8 {
            let mut s = Source::of(&Choice::Factory(i)).unwrap();
            let mut out = [0.; 2 * FRAME_SAMPLES];
            let mut n = 0;
            while s.frame(&mut out, 0.5) {
                n += 1;
                assert!(n < 100);
            }
            assert!(n > 5, "{i}");
        }
        assert!(Source::of(&Choice::Silent).is_none());
    }
}
