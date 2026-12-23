//! Ajustes de privacidad (`privacidad.ini`): imágenes difuminadas, datos de
//! las fotos, caché al cerrar, y en quién y en qué dominios se confía para
//! no preguntar.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[path = "guard_session.rs"]
mod session;
pub use session::*;
const FILE: &str = "privacidad.ini";
/// Personas y dominios que se recuerdan; el más antiguo se olvida.
const MAX_PEOPLE: usize = 200;
const MAX_DOMAINS: usize = 200;
const MAX_DOMAIN: usize = 253;

/// Qué imágenes del chat se difuminan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Blur {
    #[default]
    Never,
    All,
    /// Las de quien no es amigo.
    Strangers,
}

impl Blur {
    pub fn from_index(i: i32) -> Blur {
        match i {
            1 => Blur::All,
            2 => Blur::Strangers,
            _ => Blur::Never,
        }
    }

    /// Las mías se ven siempre.
    pub fn applies(self, mine: bool, friend: bool) -> bool {
        !mine && (self == Blur::All || (self == Blur::Strangers && !friend))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    pub blur: Blur,
    /// Quitar el GPS y lo demás de las fotos al adjuntarlas.
    pub strip: bool,
    pub clean_cache: bool,
    pub ask_call: bool,
    /// A quién se llama sin preguntar: su id, o el del grupo.
    pub people: Vec<u64>,
    pub ask_link: bool,
    pub phishing: bool,
    pub identities: bool,
    pub trusted: Vec<u64>,
    pub reports: bool,
    pub connections: bool,
    pub domains: Vec<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            blur: Blur::Never,
            strip: true,
            clean_cache: false,
            ask_call: true,
            people: Vec::new(),
            ask_link: true,
            phishing: true,
            identities: true,
            trusted: Vec::new(),
            reports: true,
            connections: true,
            domains: Vec::new(),
        }
    }
}

fn domain_ok(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= MAX_DOMAIN
        && d.contains('.')
        && d.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'_')
        })
}

impl Prefs {
    pub fn parse(s: &str) -> Prefs {
        let mut p = Prefs::default();
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else {
                continue;
            };
            let flag = match v {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            };
            match (k, flag) {
                ("difuminar", _) => p.blur = Blur::from_index(v.parse().unwrap_or(0)),
                ("limpiar_fotos", Some(on)) => p.strip = on,
                ("limpiar_cache", Some(on)) => p.clean_cache = on,
                ("confirmar_llamada", Some(on)) => p.ask_call = on,
                ("phishing", Some(on)) => p.phishing = on,
                ("avisar_enlaces", Some(on)) => p.ask_link = on,
                ("detectar", Some(on)) => p.identities = on,
                ("informes", Some(on)) => p.reports = on,
                ("conexiones", Some(on)) => p.connections = on,
                ("identidad", _) => {
                    if let Ok(id) = v.parse() {
                        p.trust_identity(id)
                    }
                }
                ("persona", _) => {
                    if let Ok(id) = v.parse() {
                        p.trust_person(id);
                    }
                }
                ("dominio", _) => p.trust_domain(v),
                _ => {}
            }
        }
        p
    }

    pub fn to_text(&self) -> String {
        let mut s = format!(
            "difuminar={}\nlimpiar_fotos={}\nlimpiar_cache={}\nconfirmar_llamada={}\navisar_enlaces={}\nphishing={}\n",
            self.blur as u8,
            u8::from(self.strip),
            u8::from(self.clean_cache),
            u8::from(self.ask_call),
            u8::from(self.ask_link),
            u8::from(self.phishing),
        );
        s.push_str(&format!(
            "detectar={}\ninformes={}\nconexiones={}\n",
            self.identities as u8, self.reports as u8, self.connections as u8
        ));
        for id in &self.trusted {
            s.push_str(&format!("identidad={id}\n"));
        }
        for id in &self.people {
            s.push_str(&format!("persona={id}\n"));
        }
        for d in &self.domains {
            s.push_str(&format!("dominio={d}\n"));
        }
        s
    }

    pub fn trust_identity(&mut self, id: u64) {
        if id != 0 && !self.trusted.contains(&id) {
            if self.trusted.len() >= MAX_PEOPLE {
                self.trusted.remove(0);
            }
            self.trusted.push(id);
        }
    }
    pub fn trust_person(&mut self, id: u64) {
        if id != 0 && !self.people.contains(&id) {
            if self.people.len() == MAX_PEOPLE {
                self.people.remove(0);
            }
            self.people.push(id);
        }
    }

    pub fn trust_domain(&mut self, d: &str) {
        if domain_ok(d) && !self.domains.iter().any(|x| x == d) {
            if self.domains.len() == MAX_DOMAINS {
                self.domains.remove(0);
            }
            self.domains.push(d.to_owned());
        }
    }
}

static PREFS: Mutex<Option<Prefs>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Prefs) -> R) -> R {
    let mut g = PREFS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| {
        crate::prefs::read(FILE).map_or_else(Prefs::default, |s| Prefs::parse(&s))
    }))
}

pub fn get() -> Prefs {
    with(|p| p.clone())
}

pub fn detect() -> bool {
    with(|p| p.identities)
}
pub fn check_identity(id: u64) -> bool {
    with(|p| p.identities && !p.trusted.contains(&id))
}
pub fn blur() -> Blur {
    with(|p| p.blur)
}

pub fn strip_photos() -> bool {
    with(|p| p.strip)
}

/// Cambia los ajustes y los guarda.
pub fn change(f: impl FnOnce(&mut Prefs)) {
    let text = with(|p| {
        f(p);
        p.to_text()
    });
    crate::prefs::save(FILE, &text);
}

// ---------------------------------------------------------- caché al cerrar

/// Lo que deja DisCol y se puede borrar: imágenes pegadas o limpiadas,
/// instaladores ya bajados y el navegador del inicio de sesión. Nunca los
/// ajustes, los fondos ni la sesión, que no están en esta lista.
fn cached(temp: &Path, local: Option<&Path>) -> Vec<PathBuf> {
    let ours = |name: &str| {
        name.starts_with(crate::clipboard::DIR_PREFIX)
            || name
                .strip_prefix("DisCol-")
                .and_then(|n| n.strip_suffix(".exe"))
                .is_some_and(|v| {
                    !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                })
    };
    let mut out: Vec<PathBuf> = std::fs::read_dir(temp)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| ours(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    out.extend(local.map(|l| l.join("DiscordLigero").join("entrar")));
    out
}

/// Al salir, si está encendido. La caché de imágenes vive en la memoria y
/// se va con el proceso.
pub fn clean_on_exit() {
    if crate::prefs::is_volatile() || !with(|p| p.clean_cache) {
        return;
    }
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    for path in cached(&std::env::temp_dir(), local.as_deref()) {
        // Un enlace no se sigue: se borra él, no a dónde apunta.
        let _ = match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&path),
            Ok(_) => std::fs::remove_file(&path),
            Err(_) => continue,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_round_trip() {
        assert_eq!(Prefs::parse(""), Prefs::default());
        let mut p = Prefs {
            blur: Blur::Strangers,
            strip: false,
            clean_cache: true,
            ask_call: false,
            ask_link: false,
            phishing: false,
            ..Prefs::default()
        };
        p.trust_identity(42);
        p.trust_person(7);
        p.trust_person(7);
        p.trust_domain("ejemplo.org");
        p.trust_domain("con espacio.org");
        p.trust_domain("otro.org\ndifuminar=1");
        assert_eq!(p.people, [7]);
        assert_eq!(p.domains, ["ejemplo.org"]);
        assert_eq!(Prefs::parse(&p.to_text()), p);
        assert_eq!(
            Prefs::parse("difuminar=9\nlimpiar_fotos=x"),
            Prefs::default()
        );
    }

    #[test]
    fn lists_have_a_limit() {
        let mut p = Prefs::default();
        for i in 1..=MAX_PEOPLE as u64 + 5 {
            p.trust_person(i);
            p.trust_domain(&format!("a{i}.org"));
        }
        assert_eq!((p.people.len(), p.domains.len()), (MAX_PEOPLE, MAX_DOMAINS));
        assert_eq!((p.people[0], p.domains[0].as_str()), (6, "a6.org"));
    }

    #[test]
    fn whose_pictures_are_blurred() {
        for (blur, mine, friend, want) in [
            (Blur::Never, false, false, false),
            (Blur::All, false, true, true),
            (Blur::All, true, false, false),
            (Blur::Strangers, false, true, false),
            (Blur::Strangers, false, false, true),
            (Blur::Strangers, true, false, false),
        ] {
            assert_eq!(blur.applies(mine, friend), want);
        }
    }

    #[test]
    fn only_the_cache_is_listed() {
        let dir = std::env::temp_dir().join(format!("discol-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["discol-pegado-12", "otra"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["DisCol-0.3.1.exe", "DisCol-copia.exe", "ajustes.ini"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let mut got = cached(&dir, Some(Path::new("local")));
        got.sort();
        let mut want = vec![
            dir.join("DisCol-0.3.1.exe"),
            dir.join("discol-pegado-12"),
            Path::new("local").join("DiscordLigero").join("entrar"),
        ];
        want.sort();
        assert_eq!(got, want);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
