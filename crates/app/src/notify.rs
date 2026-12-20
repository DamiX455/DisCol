//! Notificaciones de escritorio: preferencias (activadas, sonido), la
//! puerta final antes de un globo (interruptor y No molestar) y el texto
//! del título (autor y servidor/#canal o «Mensaje directo»).
//!
//! Las preferencias viven en `%LOCALAPPDATA%\DiscordLigero\avisos.ini`
//! (dos líneas `clave=0|1`, sin secretos). Se leen una vez y se guardan al
//! cambiarlas desde el menú de la bandeja.

use std::path::PathBuf;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use dl_core::model::ChannelKind;
use dl_core::text;

/// Preferencias de notificación. Por defecto, todo activado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefs {
    /// «Notificaciones de escritorio».
    pub desktop: bool,
    /// Sonido de Windows con cada globo.
    pub sound: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            desktop: true,
            sound: true,
        }
    }
}

impl Prefs {
    /// Lee `escritorio=0|1` y `sonido=0|1`; lo desconocido o roto deja el
    /// valor por defecto.
    pub fn parse(s: &str) -> Prefs {
        let mut p = Prefs::default();
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let on = match v.trim() {
                "1" => true,
                "0" => false,
                _ => continue,
            };
            match k.trim() {
                "escritorio" => p.desktop = on,
                "sonido" => p.sound = on,
                _ => {}
            }
        }
        p
    }

    pub fn to_text(self) -> String {
        format!(
            "escritorio={}\nsonido={}\n",
            u8::from(self.desktop),
            u8::from(self.sound)
        )
    }
}

/// Puerta final de un aviso de mensaje: el interruptor está activado y el
/// estado propio no es No molestar. Las llamadas entrantes no pasan por aquí.
pub fn allowed(prefs: Prefs, dnd: bool) -> bool {
    prefs.desktop && !dnd
}

/// Dónde se escribió: «Servidor › #canal», el nombre del grupo (o «Grupo»)
/// o «Mensaje directo».
pub fn place(guild: Option<&str>, channel: &str, kind: ChannelKind) -> String {
    match (guild, kind) {
        (Some(g), _) => format!(
            "{} › #{}",
            text::display_line(g),
            text::display_line(channel)
        ),
        (None, ChannelKind::GroupDm) => {
            let name = text::display_line(channel);
            if name.is_empty() {
                t!("Grupo").into()
            } else {
                name
            }
        }
        (None, _) => t!("Mensaje directo").into(),
    }
}

/// «Autor · lugar», recortado a `max` caracteres. El lugar ocupa como mucho
/// la mitad; el autor se queda con el resto.
pub fn title(author: &str, place: &str, max: usize) -> String {
    let place = text::cut(place, max / 2);
    let suffix = format!(" · {place}");
    let room = max.saturating_sub(suffix.chars().count()).max(1);
    format!("{}{suffix}", text::cut(&text::display_line(author), room))
}

// ------------------------------------------------------------ estado global

static LOAD: Once = Once::new();
static DESKTOP: AtomicBool = AtomicBool::new(true);
static SOUND: AtomicBool = AtomicBool::new(true);

fn path() -> Option<PathBuf> {
    // Las pruebas nunca leen ni escriben las preferencias reales.
    if cfg!(test) {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordLigero").join("avisos.ini"))
}

fn load() {
    LOAD.call_once(|| {
        let p = path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| Prefs::parse(&s))
            .unwrap_or_default();
        DESKTOP.store(p.desktop, Ordering::Relaxed);
        SOUND.store(p.sound, Ordering::Relaxed);
    });
}

/// Las preferencias actuales (leídas del archivo la primera vez).
pub fn prefs() -> Prefs {
    load();
    Prefs {
        desktop: DESKTOP.load(Ordering::Relaxed),
        sound: SOUND.load(Ordering::Relaxed),
    }
}

/// Cambia y guarda las preferencias. Un fallo al guardar solo se anota: el
/// cambio sigue valiendo hasta cerrar la app.
pub fn set(p: Prefs) {
    load();
    DESKTOP.store(p.desktop, Ordering::Relaxed);
    SOUND.store(p.sound, Ordering::Relaxed);
    let Some(path) = path() else {
        return;
    };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, p.to_text()));
    if let Err(e) = saved {
        eprintln!("avisos: no se pudieron guardar las preferencias: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_default_on_and_round_trip() {
        assert_eq!(Prefs::parse(""), Prefs::default());
        assert!(Prefs::default().desktop && Prefs::default().sound);
        let p = Prefs {
            desktop: false,
            sound: true,
        };
        assert_eq!(Prefs::parse(&p.to_text()), p);
        let p = Prefs {
            desktop: true,
            sound: false,
        };
        assert_eq!(Prefs::parse(&p.to_text()), p);
    }

    #[test]
    fn broken_prefs_keep_defaults() {
        let p = Prefs::parse("basura\nescritorio=quizá\nsonido = 0\r\notro=1");
        assert!(p.desktop);
        assert!(!p.sound);
    }

    #[test]
    fn switch_and_dnd_gate_message_notifications() {
        let on = Prefs::default();
        let off = Prefs {
            desktop: false,
            ..on
        };
        assert!(allowed(on, false));
        assert!(!allowed(on, true), "No molestar silencia los avisos");
        assert!(!allowed(off, false), "interruptor apagado");
        assert!(!allowed(off, true));
    }

    #[test]
    fn place_names_guild_group_or_dm() {
        assert_eq!(
            place(Some("Rust ES"), "general", ChannelKind::Text),
            "Rust ES › #general"
        );
        assert_eq!(place(None, "", ChannelKind::Dm), "Mensaje directo");
        assert_eq!(place(None, "Amigos", ChannelKind::GroupDm), "Amigos");
        assert_eq!(place(None, " ", ChannelKind::GroupDm), "Grupo");
        assert_eq!(
            place(Some("a\u{202E}b"), "c\nd", ChannelKind::Text),
            "a\u{FFFD}b › #c d"
        );
    }

    #[test]
    fn title_keeps_place_and_fits() {
        assert_eq!(title("Ana", "Mensaje directo", 63), "Ana · Mensaje directo");
        let t = title(&"a".repeat(200), "Rust ES › #general", 63);
        assert!(t.ends_with(" · Rust ES › #general"));
        assert_eq!(t.chars().count(), 63);
        let t = title("Ana", &"s".repeat(200), 63);
        assert!(t.starts_with("Ana · "));
        assert!(t.chars().count() <= 63);
    }
}
