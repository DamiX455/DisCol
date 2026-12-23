//! Preferencias de cristal, barra lateral, inicio, bloqueo, vista previa y
//! clima, en un solo archivo de líneas `clave=valor`, sin secretos. Lo
//! desconocido o roto deja el valor de fábrica.

use crate::board::Board;
use crate::glass::Level;
use crate::weather::{self, Place, Report};

/// Lo que hay que mantener pulsado para ver un chat, en ms.
pub const HOLDS: [u32; 3] = [300, 450, 700];
/// Minutos sin tocar nada antes de bloquear; 0, nunca.
pub const IDLES: [u32; 6] = [0, 1, 5, 10, 30, 60];

#[derive(Debug, Clone, PartialEq)]
pub struct Prefs {
    pub level: Level,
    /// Luz de ambiente en el cristal cuando no hay fondo de pantalla.
    pub ambient: bool,
    /// El brillo sigue la hora; si no, viene siempre de la izquierda.
    pub sun: bool,
    pub floating: bool,
    pub home: bool,
    /// Ir al inicio al abrir DisCol, en vez de al último servidor.
    pub home_first: bool,
    pub board: Board,
    pub lock: bool,
    pub lock_idle: u32,
    pub lock_text: bool,
    pub lock_music: bool,
    /// Se cerró DisCol con la pantalla puesta: al abrir, sigue puesta.
    pub locked: bool,
    pub peek: bool,
    pub hold: u32,
    pub weather: bool,
    pub place: Option<Place>,
    pub fahrenheit: bool,
    pub effect: bool,
    /// Última consulta de clima, también si falló (ms de época).
    pub asked: Option<u64>,
    pub report: Option<Report>,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs {
            level: Level::Normal,
            ambient: true,
            sun: true,
            floating: true,
            home: true,
            home_first: false,
            board: Board::default(),
            lock: true,
            lock_idle: 0,
            lock_text: false,
            lock_music: true,
            locked: false,
            peek: true,
            hold: HOLDS[1],
            weather: false,
            place: None,
            fahrenheit: false,
            effect: false,
            asked: None,
            report: None,
        }
    }
}

impl Prefs {
    pub fn parse(s: &str) -> Prefs {
        let mut p = Prefs::default();
        let (mut place, mut at) = (Place::default(), None);
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')) {
            let v = v.trim();
            let set = |b: &mut bool| match v {
                "1" => *b = true,
                "0" => *b = false,
                _ => {}
            };
            match k.trim() {
                "cristal-nivel" => {
                    p.level = Level::from_index(v.parse().unwrap_or(1));
                }
                "cristal-ambiente" => set(&mut p.ambient),
                "cristal-hora" => set(&mut p.sun),
                "lateral-flotante" => set(&mut p.floating),
                "inicio" => set(&mut p.home),
                "inicio-primero" => set(&mut p.home_first),
                "widgets" => p.board = Board::parse(v),
                "bloqueo" => set(&mut p.lock),
                "bloqueo-minutos" => {
                    p.lock_idle = v.parse().ok().filter(|n| IDLES.contains(n)).unwrap_or(0);
                }
                "bloqueo-texto" => set(&mut p.lock_text),
                "bloqueo-musica" => set(&mut p.lock_music),
                "bloqueada" => set(&mut p.locked),
                "vista-previa" => set(&mut p.peek),
                "vista-previa-ms" => {
                    p.hold = v
                        .parse()
                        .ok()
                        .filter(|n| HOLDS.contains(n))
                        .unwrap_or(HOLDS[1]);
                }
                "clima" => set(&mut p.weather),
                "clima-ciudad" => place.name = v.chars().take(80).collect(),
                "clima-region" => place.region = v.chars().take(80).collect(),
                "clima-sitio" => {
                    at = v.split_once(',').and_then(|(a, b)| {
                        let (a, b) = (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?);
                        ((-90. ..=90.).contains(&a) && (-180. ..=180.).contains(&b))
                            .then_some((a, b))
                    });
                }
                "clima-fahrenheit" => set(&mut p.fahrenheit),
                "clima-efecto" => set(&mut p.effect),
                "clima-consulta" => p.asked = v.parse().ok(),
                "clima-ultimo" => p.report = weather::load(v),
                _ => {}
            }
        }
        if let Some((lat, lon)) = at
            && !place.name.is_empty()
        {
            (place.lat, place.lon) = (lat, lon);
            p.place = Some(place);
        } else {
            p.report = None;
        }
        p
    }

    pub fn to_text(&self) -> String {
        let b = u8::from;
        let mut s = format!(
            "cristal-nivel={}\ncristal-ambiente={}\ncristal-hora={}\n\
             lateral-flotante={}\n\
             inicio={}\ninicio-primero={}\nwidgets={}\n\
             bloqueo={}\nbloqueo-minutos={}\nbloqueo-texto={}\nbloqueo-musica={}\nbloqueada={}\n\
             vista-previa={}\nvista-previa-ms={}\n\
             clima={}\nclima-fahrenheit={}\nclima-efecto={}\n",
            self.level.index(),
            b(self.ambient),
            b(self.sun),
            b(self.floating),
            b(self.home),
            b(self.home_first),
            self.board.to_text(),
            b(self.lock),
            self.lock_idle,
            b(self.lock_text),
            b(self.lock_music),
            b(self.locked),
            b(self.peek),
            self.hold,
            b(self.weather),
            b(self.fahrenheit),
            b(self.effect),
        );
        if let Some(p) = &self.place {
            let line = |s: &str| s.replace(['\n', '\r'], " ");
            s.push_str(&format!(
                "clima-ciudad={}\nclima-region={}\nclima-sitio={:.2},{:.2}\n",
                line(&p.name),
                line(&p.region),
                p.lat,
                p.lon
            ));
            if let Some(r) = &self.report {
                s.push_str(&format!("clima-ultimo={}\n", weather::save(r)));
            }
        }
        if let Some(t) = self.asked {
            s.push_str(&format!("clima-consulta={t}\n"));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Kind;

    #[test]
    fn everything_comes_back() {
        let mut p = Prefs {
            level: Level::Deep,
            ambient: false,
            sun: false,
            floating: false,
            home: false,
            home_first: true,
            lock: false,
            lock_idle: 10,
            lock_text: true,
            lock_music: false,
            locked: true,
            peek: false,
            hold: 700,
            weather: true,
            place: Some(Place {
                name: "Bogotá".into(),
                region: "Bogotá D.C., Colombia".into(),
                lat: 4.61,
                lon: -74.08,
            }),
            fahrenheit: true,
            effect: true,
            asked: Some(1_798_000_000_000),
            report: Some(Report {
                temp: 14.5,
                feels: 13.,
                wind: 4.,
                ..Default::default()
            }),
            ..Default::default()
        };
        p.board.remove(Kind::Notes);
        assert_eq!(Prefs::parse(&p.to_text()), p);
        assert_eq!(Prefs::parse(&Prefs::default().to_text()), Prefs::default());
    }

    #[test]
    fn rubbish_keeps_the_factory_values() {
        let p = Prefs::parse(
            "cristal-nivel=9\ncristal-hora=quizá\nbloqueo-minutos=7\nvista-previa-ms=1\n\
             clima-sitio=200,3\nclima-ciudad=Lima\nclima-ultimo=1;1;1;0;1\nno sé",
        );
        assert_eq!(p, Prefs::default());
    }

    #[test]
    fn a_city_without_coordinates_is_no_city() {
        assert_eq!(Prefs::parse("clima=1\nclima-ciudad=Lima").place, None);
        assert_eq!(Prefs::parse("clima-sitio=1,1").place, None);
    }
}
