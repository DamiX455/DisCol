//! Preferencias del traductor, la actividad propia, el monitor de recursos
//! y el modo streamer. Viven en `%LOCALAPPDATA%\DiscordLigero\extras.ini`
//! (líneas `clave=valor`, sin secretos). Todo apagado por defecto.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// Idiomas de destino. «app» se resuelve solo al pulsar Traducir.
pub const LANGS: [(&str, &str); 13] = [
    ("es", "Español"),
    ("en", "Inglés"),
    ("pt", "Portugués"),
    ("fr", "Francés"),
    ("it", "Italiano"),
    ("de", "Alemán"),
    ("ca", "Catalán"),
    ("ru", "Ruso"),
    ("pl", "Polaco"),
    ("ja", "Japonés"),
    ("ko", "Coreano"),
    ("zh-CN", "Chino"),
    ("app", "Idioma de la aplicación"),
];

/// Juegos con los que empieza la lista (el usuario la edita).
const GAMES: [(&str, &str); 13] = [
    ("RobloxPlayerBeta.exe", "Roblox"),
    ("Minecraft.Windows.exe", "Minecraft"),
    ("cs2.exe", "Counter-Strike 2"),
    ("VALORANT-Win64-Shipping.exe", "VALORANT"),
    ("League of Legends.exe", "League of Legends"),
    ("dota2.exe", "Dota 2"),
    ("GTA5.exe", "Grand Theft Auto V"),
    ("RDR2.exe", "Red Dead Redemption 2"),
    ("Overwatch.exe", "Overwatch 2"),
    ("Terraria.exe", "Terraria"),
    ("Stardew Valley.exe", "Stardew Valley"),
    ("factorio.exe", "Factorio"),
    ("osu!.exe", "osu!"),
];

/// Nunca se detectan ni entran en la lista, aunque el usuario lo intente:
/// el lanzador de Epic, sus juegos y los antitrampas.
const NEVER: [&str; 8] = [
    "epicgames",
    "epiconline",
    "epicweb",
    "rocketleague",
    "easyanticheat",
    "fortnite",
    "fallguys",
    "battleye",
];

const MAX_GAMES: usize = 64;
const MAX_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub exe: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extras {
    /// Índice en [`LANGS`].
    pub lang: usize,
    /// El usuario aceptó mandar textos al traductor.
    pub translate_ok: bool,
    pub game: bool,
    pub spotify: bool,
    pub monitor: bool,
    pub gifs: bool,
    pub avatars: bool,
    pub hover: bool,
    pub streamer: bool,
    /// Modo streamer solo mientras se comparte la pantalla.
    pub streamer_auto: bool,
    pub games: Vec<Game>,
}

impl Default for Extras {
    fn default() -> Self {
        Extras {
            lang: LANGS.len() - 1,
            translate_ok: false,
            game: false,
            spotify: false,
            monitor: false,
            gifs: true,
            avatars: true,
            hover: true,
            streamer: false,
            streamer_auto: false,
            games: GAMES
                .iter()
                .map(|(exe, name)| Game {
                    exe: (*exe).into(),
                    name: (*name).into(),
                })
                .collect(),
        }
    }
}

/// ¿Es un nombre que nunca se toca? Solo cuentan letras y cifras.
pub fn never(text: &str) -> bool {
    let flat: String = text
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    NEVER.iter().any(|n| flat.contains(n)) || flat == "eac" || flat == "eacexe"
}

/// «juego.exe = Nombre» (o solo «juego.exe») tal como lo escribe el usuario.
pub fn parse_game(line: &str) -> Result<Game, &'static str> {
    let (exe, name) = line.split_once(['=', '|']).unwrap_or((line, ""));
    let (exe, name) = (exe.trim(), name.trim());
    if exe.is_empty() {
        return Err(t!(
            "Escribe el nombre del programa, por ejemplo «juego.exe»."
        ));
    }
    if exe.chars().count() > MAX_NAME || name.chars().count() > MAX_NAME {
        return Err(t!("Como mucho 64 caracteres por nombre."));
    }
    if exe
        .chars()
        .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
    {
        return Err(t!("Solo el nombre del archivo, sin carpetas."));
    }
    let mut exe = exe.to_owned();
    if !exe.to_lowercase().ends_with(".exe") {
        exe.push_str(".exe");
    }
    let name = if name.is_empty() {
        exe[..exe.len() - 4].to_owned()
    } else {
        name.chars().filter(|c| !c.is_control()).collect()
    };
    if never(&exe) || never(&name) {
        return Err(t!("DisCol no detecta ese programa."));
    }
    Ok(Game { exe, name })
}

impl Extras {
    /// Lo desconocido o roto deja el valor por defecto.
    pub fn parse(s: &str) -> Extras {
        let mut p = Extras::default();
        let mut games: Option<Vec<Game>> = None;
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
                ("traducir_acepta", Some(on)) => p.translate_ok = on,
                ("juego_activo", Some(on)) => p.game = on,
                ("spotify", Some(on)) => p.spotify = on,
                ("gif", Some(on)) => p.gifs = on,
                ("avatares", Some(on)) => p.avatars = on,
                ("raton", Some(on)) => p.hover = on,
                ("monitor", Some(on)) => p.monitor = on,
                ("streamer", Some(on)) => p.streamer = on,
                ("streamer_auto", Some(on)) => p.streamer_auto = on,
                ("idioma", _) => {
                    if let Some(i) = LANGS.iter().position(|l| l.0 == v) {
                        p.lang = i;
                    }
                }
                // La lista entera va en el archivo; vacía si no hay ninguno.
                ("juegos", _) => {
                    games.get_or_insert_default();
                }
                ("juego", _) => {
                    let list = games.get_or_insert_default();
                    if let Ok(g) = parse_game(v)
                        && list.len() < MAX_GAMES
                    {
                        list.push(g);
                    }
                }
                _ => {}
            }
        }
        if let Some(games) = games {
            p.games = games;
        }
        p
    }

    pub fn to_text(&self) -> String {
        let n = u8::from;
        let mut s = format!(
            "idioma={}\ntraducir_acepta={}\njuego_activo={}\nspotify={}\nmonitor={}\ngif={}\navatares={}\nraton={}\nstreamer={}\nstreamer_auto={}\njuegos={}\n",
            LANGS[self.lang].0,
            n(self.translate_ok),
            n(self.game),
            n(self.spotify),
            n(self.monitor),
            n(self.gifs),
            n(self.avatars),
            n(self.hover),
            n(self.streamer),
            n(self.streamer_auto),
            self.games.len()
        );
        for g in &self.games {
            s.push_str(&format!("juego={}|{}\n", g.exe, g.name));
        }
        s
    }

    pub fn add_game(&mut self, line: &str) -> Result<(), &'static str> {
        let game = parse_game(line)?;
        // El mismo programa otra vez cambia su nombre.
        if let Some(g) = self
            .games
            .iter_mut()
            .find(|g| g.exe.eq_ignore_ascii_case(&game.exe))
        {
            g.name = game.name;
            return Ok(());
        }
        if self.games.len() >= MAX_GAMES {
            return Err(t!("La lista está llena (64 juegos)."));
        }
        self.games.insert(0, game);
        Ok(())
    }
}

// ------------------------------------------------------------ estado global

static EXTRAS: Mutex<Option<Extras>> = Mutex::new(None);

fn path() -> Option<PathBuf> {
    // Las pruebas y el app mock nunca leen ni escriben los ajustes reales.
    if crate::prefs::is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordLigero").join("extras.ini"))
}

fn slot() -> MutexGuard<'static, Option<Extras>> {
    EXTRAS.lock().unwrap_or_else(|p| p.into_inner())
}

/// Lee de los ajustes (del archivo la primera vez) sin copiarlos.
pub fn with<R>(f: impl FnOnce(&Extras) -> R) -> R {
    f(slot().get_or_insert_with(|| {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| Extras::parse(&s))
            .unwrap_or_default()
    }))
}

/// Cambia y guarda. Un fallo al guardar solo se anota: el cambio vale
/// hasta cerrar la app.
pub fn update<R>(f: impl FnOnce(&mut Extras) -> R) -> R {
    with(|_| ());
    let mut g = slot();
    let p = g.get_or_insert_default();
    let before = p.clone();
    let r = f(p);
    if *p == before {
        return r;
    }
    let text = p.to_text();
    drop(g);
    if let Some(path) = path() {
        let saved = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(&path, text));
        if let Err(e) = saved {
            eprintln!("extras: no se pudieron guardar: {e}");
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_off_by_default() {
        let p = Extras::default();
        assert_eq!(LANGS[p.lang].0, "app");
        assert_eq!(LANGS[Extras::parse("idioma=es").lang].0, "es");
        assert!(!(p.translate_ok || p.game || p.spotify || p.monitor));
        assert!(!(p.streamer || p.streamer_auto));
        assert!(p.games.iter().all(|g| !never(&g.exe) && !never(&g.name)));
    }

    #[test]
    fn animation_preferences_round_trip() {
        let p = Extras::parse("gif=0\navatares=0\nraton=0");
        assert!(!p.gifs && !p.avatars && !p.hover);
        assert_eq!(Extras::parse(&p.to_text()), p);
        let p = Extras::parse("gif=mal");
        assert!(p.gifs && p.avatars && p.hover);
    }

    #[test]
    fn text_round_trip() {
        let mut p = Extras {
            lang: 3,
            spotify: true,
            streamer_auto: true,
            ..Default::default()
        };
        p.add_game("Mi juego=El mío").unwrap();
        assert_eq!(p.games[0].exe, "Mi juego.exe");
        assert_eq!(Extras::parse(&p.to_text()), p);
        p.games.clear();
        assert_eq!(Extras::parse(&p.to_text()), p);
        assert_eq!(
            Extras::parse("idioma=xx\nstreamer=si\nnada"),
            Extras::default()
        );
    }

    #[test]
    fn forbidden_programs_never_enter_the_list() {
        for s in [
            "EpicGamesLauncher.exe",
            "epic games launcher",
            "RocketLeague.exe",
            "rocket league",
            "EasyAntiCheat_EOS.exe",
            "EAC.exe",
            "juego.exe=Rocket League",
            "FortniteClient-Win64-Shipping.exe",
        ] {
            assert!(parse_game(s).is_err(), "{s}");
            assert!(Extras::default().add_game(s).is_err(), "{s}");
            assert!(Extras::parse(&format!("juego={s}")).games.is_empty(), "{s}");
        }
        // Parecidos que sí valen.
        assert!(parse_game("peach.exe").is_ok());
    }

    #[test]
    fn games_are_checked_and_not_repeated() {
        for s in ["", " = x", "C:\\a\\b.exe", "a/b", &"x".repeat(65)] {
            assert!(parse_game(s).is_err(), "{s}");
        }
        let mut p = Extras::default();
        let n = p.games.len();
        p.add_game("ROBLOXplayerbeta.exe = Mi Roblox").unwrap();
        assert_eq!(p.games.len(), n);
        assert_eq!(p.games[0].name, "Mi Roblox");
        while p.games.len() < MAX_GAMES {
            p.add_game(&format!("j{}", p.games.len())).unwrap();
        }
        assert!(p.add_game("uno más").is_err());
    }
}
