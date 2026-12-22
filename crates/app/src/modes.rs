//! Perfiles de ajustes: Juego, Trabajo y Noche. Cada uno guarda un conjunto
//! de ajustes que se pone de golpe; al volver se recupera lo que había antes
//! del primero. Nunca cambian solos. Viven en `modos.ini`.
//!
//! Aquí solo está la cuenta de qué poner; `ui/modes_ui.rs` lo aplica.

/// En el orden de los botones y de los atajos.
pub const NAMES: [&str; 3] = ["Juego", "Trabajo", "Noche"];
pub const N: usize = NAMES.len();
const FILE: &str = "modos.ini";
/// Un tema guardado más grande que esto no es nuestro.
const MAX_CSS: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mode {
    pub desktop: bool,
    pub sound: bool,
    /// Sonidos de la llamada.
    pub cues: bool,
    /// Fondo en movimiento.
    pub moving: bool,
    pub animations: bool,
    /// Colores que pone; `None`: los deja como estén.
    pub theme: Option<String>,
    /// Estado que pone (0 en línea, 1 ausente, 2 no molestar, 3 invisible);
    /// `None`: no lo toca.
    pub status: Option<u8>,
}

impl Mode {
    fn factory(i: usize) -> Mode {
        let all = Mode {
            desktop: true,
            sound: true,
            cues: true,
            moving: true,
            animations: true,
            theme: None,
            status: None,
        };
        match i {
            // Nada suena ni se mueve encima del juego.
            0 => Mode {
                sound: false,
                moving: false,
                animations: false,
                ..all
            },
            1 => Mode {
                sound: false,
                ..all
            },
            _ => Mode {
                sound: false,
                cues: false,
                ..all
            },
        }
    }
}

/// Los ajustes de ahora, antes de cambiar nada.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Now {
    pub desktop: bool,
    pub sound: bool,
    pub cues: bool,
    pub reduce_motion: bool,
    pub css: String,
    pub status: u8,
}

/// Lo que había antes del perfil. El tema y el estado, solo si un perfil
/// los cambió.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Before {
    desktop: bool,
    sound: bool,
    cues: bool,
    reduce_motion: bool,
    css: Option<String>,
    status: Option<u8>,
}

/// Lo que hay que poner. `None`: no tocarlo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Apply {
    pub desktop: bool,
    pub sound: bool,
    pub cues: bool,
    pub reduce_motion: bool,
    pub moving: bool,
    pub css: Option<String>,
    pub status: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Modes {
    pub list: [Mode; N],
    active: Option<(usize, Before)>,
}

impl Default for Modes {
    fn default() -> Self {
        Modes {
            list: std::array::from_fn(Mode::factory),
            active: None,
        }
    }
}

impl Modes {
    pub fn active(&self) -> Option<usize> {
        self.active.as_ref().map(|a| a.0)
    }

    /// El fondo se queda quieto por el perfil puesto.
    pub fn still(&self) -> bool {
        self.active().is_some_and(|i| !self.list[i].moving)
    }

    /// Pone el perfil `i` (o lo vuelve a poner si se acaba de editar). Lo
    /// que cambió el perfil anterior y este no toca vuelve a su sitio.
    pub fn enter(&mut self, i: usize, now: &Now) -> Option<Apply> {
        let mode = self.list.get(i)?;
        let mut before = match self.active.take() {
            Some((_, b)) => b,
            None => Before {
                desktop: now.desktop,
                sound: now.sound,
                cues: now.cues,
                reduce_motion: now.reduce_motion,
                css: None,
                status: None,
            },
        };
        let css = match &mode.theme {
            Some(css) => {
                before.css.get_or_insert_with(|| now.css.clone());
                Some(css.clone())
            }
            None => before.css.take(),
        };
        let status = match mode.status {
            Some(s) => {
                before.status.get_or_insert(now.status);
                Some(s)
            }
            None => before.status.take(),
        };
        let out = Apply {
            desktop: mode.desktop,
            sound: mode.sound,
            cues: mode.cues,
            // Quien ya las tenía quitadas no las recupera por un perfil.
            reduce_motion: !mode.animations || before.reduce_motion,
            moving: mode.moving,
            css,
            status,
        };
        self.active = Some((i, before));
        Some(out)
    }

    /// Vuelve a lo que había antes del primer perfil.
    pub fn leave(&mut self) -> Option<Apply> {
        let (_, b) = self.active.take()?;
        Some(Apply {
            desktop: b.desktop,
            sound: b.sound,
            cues: b.cues,
            reduce_motion: b.reduce_motion,
            moving: true,
            css: b.css,
            status: b.status,
        })
    }

    pub fn parse(s: &str) -> Modes {
        let mut out = Modes::default();
        let mut active = None;
        let mut before = Before::default();
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let flag = match v {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            };
            let css = || (!v.is_empty() && v.len() <= MAX_CSS).then(|| unescape(v));
            let status = || v.parse::<u8>().ok().filter(|s| *s < 4);
            if k == "activo" {
                active = v.parse::<usize>().ok().filter(|i| *i < N);
                continue;
            }
            let Some((who, what)) = k.split_once('.') else {
                continue;
            };
            if who == "antes" {
                match (what, flag) {
                    ("escritorio", Some(on)) => before.desktop = on,
                    ("sonido", Some(on)) => before.sound = on,
                    ("llamada", Some(on)) => before.cues = on,
                    ("sin_movimiento", Some(on)) => before.reduce_motion = on,
                    // El tema de antes puede ser el de fábrica: vacío.
                    ("tema", _) if v.len() <= MAX_CSS => before.css = Some(unescape(v)),
                    ("estado", _) => before.status = status(),
                    _ => {}
                }
                continue;
            }
            let Some(m) = who.parse::<usize>().ok().and_then(|i| out.list.get_mut(i)) else {
                continue;
            };
            match (what, flag) {
                ("escritorio", Some(on)) => m.desktop = on,
                ("sonido", Some(on)) => m.sound = on,
                ("llamada", Some(on)) => m.cues = on,
                ("fondo", Some(on)) => m.moving = on,
                ("animaciones", Some(on)) => m.animations = on,
                ("tema", _) => m.theme = css(),
                ("estado", _) => m.status = status(),
                _ => {}
            }
        }
        out.active = active.map(|i| (i, before));
        out
    }

    pub fn to_text(&self) -> String {
        let n = u8::from;
        let mut s = String::new();
        for (i, m) in self.list.iter().enumerate() {
            s.push_str(&format!(
                "{i}.escritorio={}\n{i}.sonido={}\n{i}.llamada={}\n{i}.fondo={}\n{i}.animaciones={}\n",
                n(m.desktop),
                n(m.sound),
                n(m.cues),
                n(m.moving),
                n(m.animations),
            ));
            if let Some(css) = &m.theme {
                s.push_str(&format!("{i}.tema={}\n", escape(css)));
            }
            if let Some(st) = m.status {
                s.push_str(&format!("{i}.estado={st}\n"));
            }
        }
        if let Some((i, b)) = &self.active {
            s.push_str(&format!(
                "activo={i}\nantes.escritorio={}\nantes.sonido={}\nantes.llamada={}\nantes.sin_movimiento={}\n",
                n(b.desktop),
                n(b.sound),
                n(b.cues),
                n(b.reduce_motion),
            ));
            if let Some(css) = &b.css {
                s.push_str(&format!("antes.tema={}\n", escape(css)));
            }
            if let Some(st) = b.status {
                s.push_str(&format!("antes.estado={st}\n"));
            }
        }
        s
    }
}

/// Un tema en una sola línea.
fn escape(css: &str) -> String {
    css.replace('\\', "\\\\")
        .replace('\r', "")
        .replace('\n', "\\n")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (c, c == '\\') {
            (_, true) => match chars.next() {
                Some('n') => out.push('\n'),
                Some(c) => out.push(c),
                None => {}
            },
            (c, _) => out.push(c),
        }
    }
    out
}

/// El umbral de pausa total de Theme sigue teniendo prioridad sobre este límite.
pub(crate) fn background_fps(requested: u32, saving: bool) -> u32 {
    if saving { requested.min(15) } else { requested }
}

#[test]
fn battery_never_increases_the_rate() {
    assert_eq!(background_fps(60, true), 15);
    assert_eq!(background_fps(12, true), 12);
    assert_eq!(background_fps(60, false), 60);
}

pub fn load() -> Modes {
    crate::prefs::read(FILE).map_or_else(Modes::default, |s| Modes::parse(&s))
}

pub fn save(m: &Modes) {
    crate::prefs::save(FILE, &m.to_text());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saver_only_when_enabled_and_off_mains() {
        use slint::ComponentHandle;
        i_slint_backend_testing::init_no_event_loop();
        let w = crate::AppWindow::new().unwrap();
        let t = w.global::<crate::Theme>();
        let r = w.global::<crate::Resources>();
        t.set_battery_percent(80);
        assert!(!r.get_saving());
        r.set_battery(true);
        for (charge, saving) in [(80, true), (0, true), (-1, false), (100, true)] {
            t.set_battery_percent(charge);
            assert_eq!(r.get_saving(), saving);
        }
        r.set_battery(false);
        assert!(!r.get_saving());
    }

    fn now() -> Now {
        Now {
            desktop: true,
            sound: true,
            cues: true,
            reduce_motion: false,
            css: "a: 1;\nb: 2;".into(),
            status: 0,
        }
    }

    fn after(a: &Apply, was: &Now) -> Now {
        Now {
            desktop: a.desktop,
            sound: a.sound,
            cues: a.cues,
            reduce_motion: a.reduce_motion,
            css: a.css.clone().unwrap_or_else(|| was.css.clone()),
            status: a.status.unwrap_or(was.status),
        }
    }

    #[test]
    fn leaving_gives_back_what_there_was() {
        let mut m = Modes::default();
        m.list[0].theme = Some("rojo".into());
        m.list[2].status = Some(2);
        let start = now();
        let game = after(&m.enter(0, &start).unwrap(), &start);
        assert!(!game.sound && game.reduce_motion && m.still());
        assert_eq!(game.css, "rojo");
        // De Juego a Noche: el tema de Juego no se queda puesto.
        let night = after(&m.enter(2, &game).unwrap(), &game);
        assert_eq!((night.css.as_str(), night.status), (start.css.as_str(), 2));
        assert!(!night.reduce_motion && !night.cues && !m.still());
        let back = after(&m.leave().unwrap(), &night);
        assert_eq!(back, start);
        assert_eq!(m.active(), None);
        assert_eq!(m.leave(), None);
    }

    #[test]
    fn entering_twice_keeps_the_first_snapshot() {
        let mut m = Modes::default();
        let start = now();
        let game = after(&m.enter(0, &start).unwrap(), &start);
        m.list[0].sound = true;
        let again = after(&m.enter(0, &game).unwrap(), &game);
        assert!(again.sound);
        assert_eq!(after(&m.leave().unwrap(), &again), start);
        assert_eq!(m.enter(9, &start), None);
    }

    #[test]
    fn a_profile_never_turns_motion_back_on() {
        let mut m = Modes::default();
        let quiet = Now {
            reduce_motion: true,
            ..now()
        };
        assert!(m.enter(1, &quiet).unwrap().reduce_motion);
    }

    #[test]
    fn text_round_trip_with_one_active() {
        let mut m = Modes::default();
        m.list[1].theme = Some("--x: #123;\n--y: \\9;".into());
        m.list[1].status = Some(1);
        m.list[2].desktop = false;
        assert_eq!(Modes::parse(&m.to_text()), m);
        // Se cerró la app con un perfil puesto: se puede volver.
        m.enter(1, &now());
        let mut read = Modes::parse(&m.to_text());
        assert_eq!(read, m);
        assert_eq!(read.leave(), m.leave());
        // El tema de antes era el de fábrica.
        let factory = Now {
            css: String::new(),
            ..now()
        };
        m.enter(1, &factory);
        assert_eq!(
            Modes::parse(&m.to_text()).leave().unwrap().css,
            Some(String::new())
        );
    }

    #[test]
    fn broken_lines_keep_the_factory_values() {
        let text = "activo=7\n0.sonido=x\n9.sonido=1\n1.estado=8\nnada\nantes.sonido=1";
        assert_eq!(Modes::parse(text), Modes::default());
    }
}
