//! Ajustes de LilyMusic y la cola que se recuerda al cerrar. El motor no
//! guarda nada de esto: se le cuenta en cada arranque.

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use dl_music::proto::{EQ_MAX_DB, MAX_TRACKS, Service, Source, Track};
use serde::{Deserialize, Serialize};

const FILE: &str = "lilymusic.json";
const QUEUE: &str = "lilymusic-cola.json";

/// El `client_id` de Jamendo, en el Administrador de credenciales.
const KEY_USER: &str = "jamendo";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Prefs {
    // Ventana.
    pub colors: bool,
    pub docked: bool,
    pub mini: bool,
    /// Dónde se dejó el mini reproductor, en píxeles de la pantalla.
    pub mini_at: Option<(i32, i32)>,
    pub resume: bool,
    pub idle: bool,
    /// Bajar la música mientras alguien habla en la llamada.
    pub duck: bool,
    /// La barra de LilyMusic, solo con iconos.
    pub slim: bool,
    /// Fuentes, en el orden de `Source::ALL`.
    #[serde(deserialize_with = "switches")]
    pub sources: [bool; Source::ALL.len()],
    /// Buscar en los catálogos públicos, además de en las fuentes.
    pub catalog: bool,
    /// Servicios con los que se ofrece «Abrir en…», en el orden de
    /// `Service::ALL`.
    pub services: [bool; Service::ALL.len()],
    pub history: bool,
    // Sonido.
    pub volume: u8,
    pub repeat: u8,
    pub shuffle: bool,
    /// Decibelios de cada banda.
    pub eq: [f32; 10],
    /// En tanto por ciento.
    pub speed: u16,
    pub reverb: u8,
    pub bass: u8,
    /// En segundos.
    pub crossfade: u8,
    pub normalize: bool,
    pub device: Option<String>,
    /// Ajuste de la letra, en milisegundos.
    pub offset: i32,
    // Lily.
    pub shown: bool,
    pub size: u8,
    pub still: bool,
    pub walks: bool,
    pub peek: bool,
    pub greets: bool,
    pub looks: bool,
    pub dances: bool,
    /// Cómo baila: 0, según la canción.
    pub style: u8,
    // Amigos.
    pub cards: bool,
    pub floats: bool,
    pub watch: bool,
    // Sonando: fondo vivo, bordes que laten y aspecto por género.
    pub living: bool,
    pub edges: bool,
    pub by_genre: bool,
    /// Estilo de la letra: normal, máquina, neón, cómic o cine.
    pub verse_style: u8,
    pub translate: bool,
    /// La letra en el escritorio: si está, dónde y de qué tamaño.
    pub desk: bool,
    pub desk_at: Option<(i32, i32)>,
    pub desk_size: u8,
    /// Ya se borró lo del reproductor anterior.
    pub swept: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            colors: true,
            docked: false,
            mini: false,
            mini_at: None,
            resume: true,
            idle: true,
            duck: false,
            slim: false,
            // Jamendo pide una clave propia.
            sources: [true, false, true, true, true, true, true],
            catalog: true,
            services: [true; Service::ALL.len()],
            history: true,
            volume: 70,
            repeat: 0,
            shuffle: false,
            eq: [0.; 10],
            speed: 100,
            reverb: 0,
            bass: 0,
            crossfade: 0,
            normalize: false,
            device: None,
            offset: 0,
            shown: true,
            size: 100,
            still: false,
            walks: true,
            peek: true,
            greets: true,
            looks: true,
            dances: true,
            style: 0,
            cards: true,
            floats: true,
            watch: true,
            living: true,
            edges: true,
            by_genre: true,
            verse_style: 0,
            translate: true,
            desk: false,
            desk_at: None,
            desk_size: 1,
            swept: false,
        }
    }
}

/// Las fuentes que no estaban en el archivo quedan como vienen de fábrica.
fn switches<'de, D: serde::Deserializer<'de>>(
    from: D,
) -> Result<[bool; Source::ALL.len()], D::Error> {
    let mut all = Prefs::default().sources;
    for (on, saved) in all.iter_mut().zip(Vec::<bool>::deserialize(from)?) {
        *on = saved;
    }
    Ok(all)
}

impl Prefs {
    pub fn load() -> Self {
        crate::prefs::read(FILE)
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .unwrap_or_default()
            .checked()
    }

    /// El archivo se puede editar a mano: nada fuera de sus márgenes.
    fn checked(mut self) -> Self {
        self.volume = self.volume.min(100);
        self.repeat = self.repeat.min(2);
        for band in &mut self.eq {
            *band = if band.is_finite() {
                band.clamp(-EQ_MAX_DB, EQ_MAX_DB)
            } else {
                0.
            };
        }
        self.speed = self.speed.clamp(50, 200);
        self.reverb = self.reverb.min(100);
        self.bass = self.bass.min(100);
        self.crossfade = self.crossfade.min(12);
        self.offset = self.offset.clamp(-5000, 5000);
        self.size = self.size.clamp(60, 130);
        self.verse_style = self.verse_style.min(4);
        self.desk_size = self.desk_size.min(2);
        if self.style > 4 {
            self.style = 0;
        }
        if self.device.as_ref().is_some_and(|d| d.len() > 300) {
            self.device = None;
        }
        self
    }

    pub fn save(&self) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            crate::prefs::save(FILE, &text);
        }
    }

    pub fn sources(&self) -> Vec<Source> {
        Source::ALL
            .into_iter()
            .zip(self.sources)
            .filter_map(|(source, on)| on.then_some(source))
            .collect()
    }

    pub fn has(&self, source: Source) -> bool {
        self.sources().contains(&source)
    }
}

/// Lo que sonaba al cerrar.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Saved {
    pub tracks: Vec<Track>,
    pub index: usize,
    pub at_ms: u64,
}

impl Saved {
    pub fn load() -> Option<Self> {
        let saved: Self = serde_json::from_str(&crate::prefs::read(QUEUE)?).ok()?;
        saved.checked()
    }

    fn checked(mut self) -> Option<Self> {
        self.tracks.truncate(MAX_TRACKS);
        let count = self.tracks.len();
        self.tracks = self.tracks.into_iter().filter_map(Track::clean).collect();
        // Con una quitada, el índice ya no vale.
        if self.tracks.len() != count || self.index >= count {
            (self.index, self.at_ms) = (0, 0);
        }
        (!self.tracks.is_empty()).then_some(self)
    }

    pub fn save(&self) {
        if let Ok(text) = serde_json::to_string(self) {
            crate::prefs::save(QUEUE, &text);
        }
    }

    pub fn forget() {
        if let Some(path) = crate::prefs::file(QUEUE) {
            let _ = fs::remove_file(path);
        }
    }
}

/// El reproductor anterior era la web de YouTube Music, y en estas carpetas
/// guardaba una sesión de Google que ya nadie usa.
const OLD: [&str; 2] = ["DiscolFy", "YuTify"];

/// La carpeta de DisCol, donde están; `None` en las pruebas y en la app falsa.
pub(super) fn old_home() -> Option<PathBuf> {
    Some(crate::prefs::file(OLD[0])?.parent()?.to_owned())
}

/// Abre una carpeta de verdad. `None`: no está, no es una carpeta o es un
/// enlace a otro sitio. Mientras siga abierta, Windows no deja renombrarla ni
/// borrarla, así que nadie puede poner un enlace en su lugar.
fn hold(path: &Path) -> io::Result<Option<File>> {
    let mut how = File::options();
    #[cfg(windows)]
    let how = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        /// Ver lo que hay dentro. Con menos permiso no cuenta para compartir.
        const FILE_LIST_DIRECTORY: u32 = 1;
        how.access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
    };
    #[cfg(not(windows))]
    let how = {
        if fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
            return Ok(None);
        }
        how.read(true)
    };
    let dir = match how.open(path) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = dir.metadata()?;
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let link = false;
    Ok((meta.is_dir() && !link).then_some(dir))
}

/// Borra de la carpeta de DisCol lo que dejó el reproductor anterior: solo
/// los archivos que él creaba, nunca a través de un enlace, y su carpeta si
/// se queda vacía. Lo que no conoce no lo toca. Bloquea.
pub(super) fn sweep(base: &Path) -> io::Result<()> {
    let Some(_base) = hold(base)? else {
        return Ok(());
    };
    for name in OLD {
        let dir = base.join(name);
        let Some(held) = hold(&dir)? else {
            continue;
        };
        let web = dir.join("WebView2");
        // Un perfil de WebView2 siempre lleva dentro su «EBWebView».
        let profile = hold(&web)?.is_some()
            && fs::symlink_metadata(web.join("EBWebView")).is_ok_and(|m| m.is_dir());
        if profile {
            // Los enlaces que haya se quitan sin entrar en ellos.
            fs::remove_dir_all(&web)?;
        }
        for file in ["perfil.json", "musica.json"] {
            match fs::remove_file(dir.join(file)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        drop(held);
        // Con algo más dentro, Windows no la borra: así se queda.
        let _ = fs::remove_dir(&dir);
    }
    Ok(())
}

fn entry() -> Option<keyring::Entry> {
    // La app falsa y las pruebas nunca tocan las credenciales reales.
    if crate::prefs::is_volatile() {
        return None;
    }
    keyring::Entry::new("discord-ligero", KEY_USER).ok()
}

pub(super) fn jamendo() -> Option<String> {
    entry()?.get_password().ok().filter(|key| !key.is_empty())
}

/// Guarda la clave, o la borra si llega vacía. `false`: no tiene la forma
/// de un `client_id` o Windows no la guardó.
pub(super) fn set_jamendo(key: &str) -> bool {
    let key = key.trim();
    if key.is_empty() {
        if let Some(entry) = entry() {
            let _ = entry.delete_credential();
        }
        return true;
    }
    (4..=64).contains(&key.len())
        && key.bytes().all(|b| b.is_ascii_alphanumeric())
        && entry().is_some_and(|entry| entry.set_password(key).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Una carpeta de pruebas que se borra sola.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let name = format!("discol-lily-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// Un perfil como los de antes.
        fn old(&self, at: &str) -> PathBuf {
            let dir = self.0.join(at);
            fs::create_dir_all(dir.join("WebView2/EBWebView/Default")).unwrap();
            fs::write(dir.join("WebView2/EBWebView/Default/Cookies"), "x").unwrap();
            fs::write(dir.join("perfil.json"), "{}").unwrap();
            fs::write(dir.join("musica.json"), "{}").unwrap();
            dir
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(windows)]
    fn junction(from: &Path, to: &Path) {
        // `mklink` toma una barra normal por una de sus opciones.
        let plain = |p: &Path| p.display().to_string().replace('/', "\\");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J", &plain(from), &plain(to)])
            .stdout(std::process::Stdio::null())
            .status();
        assert!(made.unwrap().success());
    }

    #[test]
    fn the_old_player_leaves_nothing_of_its_own() {
        let t = Temp::new("limpia");
        let (a, b) = (t.old("DiscolFy"), t.old("YuTify"));
        fs::write(t.0.join("ajustes.txt"), "x").unwrap();
        // En una hay algo que no es suyo.
        fs::write(b.join("fotos.zip"), "x").unwrap();
        sweep(&t.0).unwrap();
        assert!(!a.exists());
        assert!(t.0.join("ajustes.txt").exists());
        let left: Vec<_> = fs::read_dir(&b)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["fotos.zip"]);
        // Sin nada que borrar tampoco falla.
        sweep(&t.0).unwrap();
        sweep(&t.0.join("no-existe")).unwrap();
    }

    #[test]
    fn a_folder_with_the_same_name_is_not_a_profile() {
        let t = Temp::new("ajena");
        let mine = t.0.join("DiscolFy/WebView2/notas.txt");
        fs::create_dir_all(mine.parent().unwrap()).unwrap();
        fs::write(&mine, "x").unwrap();
        sweep(&t.0).unwrap();
        assert!(mine.exists());
    }

    #[cfg(windows)]
    #[test]
    fn links_to_other_folders_are_never_followed() {
        let t = Temp::new("enlaces");
        let kept = |dir: &Path| {
            assert!(dir.join("perfil.json").exists());
            assert!(dir.join("WebView2/EBWebView/Default/Cookies").exists());
        };
        // La carpeta de DisCol entera es un enlace.
        let away = t.old("lejos/DiscolFy");
        junction(&t.0.join("base"), &t.0.join("lejos"));
        sweep(&t.0.join("base")).unwrap();
        kept(&away);
        // Lo es la del reproductor.
        fs::create_dir(t.0.join("casa")).unwrap();
        junction(&t.0.join("casa/DiscolFy"), &away);
        sweep(&t.0.join("casa")).unwrap();
        kept(&away);
        // Lo es su perfil, o algo que hay dentro.
        fs::create_dir_all(t.0.join("otra/DiscolFy")).unwrap();
        junction(&t.0.join("otra/DiscolFy/WebView2"), &away.join("WebView2"));
        let inside = t.old("otra/YuTify");
        junction(&inside.join("WebView2/EBWebView/enlace"), &away);
        sweep(&t.0.join("otra")).unwrap();
        kept(&away);
        assert!(!inside.exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_held_folder_cannot_be_swapped() {
        let t = Temp::new("sujeta");
        let dir = t.old("DiscolFy");
        let held = hold(&dir).unwrap();
        assert!(held.is_some());
        assert!(fs::rename(&dir, t.0.join("otra")).is_err());
        drop(held);
        assert!(fs::rename(&dir, t.0.join("otra")).is_ok());
    }

    #[test]
    fn an_edited_file_stays_in_range() {
        let p: Prefs = serde_json::from_str(
            r#"{"volume":200,"speed":9000,"eq":[99,-99,0,0,0,0,0,0,0,0],"outfit":40,"extra":9,"auto_genre":true,"style":9,"size":1,"offset":-90000,"verse_style":9,"desk_size":7}"#,
        )
        .unwrap();
        let p = p.checked();
        assert_eq!((p.volume, p.speed, p.size), (100, 200, 60));
        assert_eq!((p.eq[0], p.eq[1]), (12., -12.));
        // Los trajes de versiones anteriores se ignoran.
        assert_eq!((p.style, p.offset), (0, -5000));
        assert_eq!((p.verse_style, p.desk_size), (4, 2));
        // Lo que falta, como viene de fábrica.
        assert!(p.resume && !p.has(Source::Jamendo));
        assert!(p.has(Source::Radio));
        // La letra del escritorio, solo si se pide.
        assert!(p.living && p.edges && p.by_genre && !p.desk);
    }

    #[test]
    fn sources_newer_than_the_file_come_as_from_the_factory() {
        // Lo que guardaba la versión anterior: cinco fuentes y ningún catálogo.
        let old = r#"{"sources":[false,true,true,false,true],"volume":30}"#;
        let p: Prefs = serde_json::from_str(old).unwrap();
        let mut all = Prefs::default().sources;
        all[..5].copy_from_slice(&[false, true, true, false, true]);
        assert_eq!((p.sources, p.volume), (all, 30));
        assert!(p.catalog && !p.slim && p.services == [true; Service::ALL.len()]);
        // Y lo que se guarda se vuelve a leer igual.
        let text = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Prefs>(&text).unwrap(), p);
    }

    #[test]
    fn a_saved_queue_is_checked() {
        let song = |id: &str| Track {
            source: Source::Audius,
            id: id.into(),
            title: "Luz".into(),
            artist: "Marea".into(),
            album: String::new(),
            dur_ms: 1000,
            art: String::new(),
            genre: String::new(),
            link: String::new(),
        };
        let saved = |ids: &[&str], index| Saved {
            tracks: ids.iter().map(|id| song(id)).collect(),
            index,
            at_ms: 700,
        };
        let good = saved(&["a1", "b2"], 1).checked().unwrap();
        assert_eq!((good.index, good.at_ms), (1, 700));
        let odd = saved(&["a1", "../x"], 1).checked().unwrap();
        assert_eq!((odd.tracks.len(), odd.index, odd.at_ms), (1, 0, 0));
        assert_eq!(saved(&["../x"], 0).checked(), None);
    }
}
