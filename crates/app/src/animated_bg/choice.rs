//! Qué fondo hay y cómo se ve: `ventana.ini`, junto a los demás datos del
//! usuario. Lee también lo que dejaron las versiones anteriores, cuyos fondos
//! ya no están: cada uno pasa al nuevo más parecido. Los archivos del usuario
//! (`propio.mp4`, `propia.bucle`, `clip.bucle`, `ventana.rgb` y la carpeta
//! `fondos`) no se borran nunca, y el que estaba puesto sigue puesto.

use super::reel::Source;
use super::stage::Framing;
use super::{bucle, catalog, import};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum What {
    #[default]
    None,
    /// Posición en `catalog::all`.
    Built(usize),
    Image,
    Clip,
    /// Un archivo de la carpeta `fondos`.
    Folder(String),
    /// Solo app_mock.
    Path(PathBuf),
}

/// `Backdrop.photo` del vídeo o la imagen del usuario y de uno de su carpeta;
/// los incluidos son su posición más uno.
pub const OWN: i32 = 100;
pub const FOLDER: i32 = 101;

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub what: What,
    /// «Intensidad» y «Oscurecer detrás del texto», de 0 a 2.
    pub strength: u8,
    pub shade: u8,
    /// 0 quieto, 15 o 30.
    pub fps: u32,
    pub framing: Framing,
    /// 0, 4 o 12 píxeles.
    pub blur: u8,
    /// Se mueve aunque Windows tenga apagadas las animaciones.
    pub force: bool,
}

impl Default for Choice {
    fn default() -> Self {
        Choice {
            what: What::None,
            strength: 2,
            shade: 1,
            fps: 30,
            framing: framing(&What::None),
            blur: 0,
            force: true,
        }
    }
}

/// Los incluidos llevan lo importante a la derecha, donde no hay texto: al
/// recortar por una ventana estrecha se conserva ese lado.
fn framing(what: &What) -> Framing {
    let x = if matches!(what, What::Built(_)) { 2 } else { 1 };
    Framing { zoom: 100, x, y: 1 }
}

fn built(id: &str) -> What {
    catalog::find(id).map_or(What::None, What::Built)
}

/// Los fondos de antes y el que ocupa su lugar: siempre uno que lleve el instalador.
pub const RETIRED: [(&str, &str); 25] = [
    ("agujero", "agujero-negro"),
    ("agua", "horizonte-negro"),
    ("humo", "mirada"),
    ("niebla", "cerezo-blanco"),
    ("nebulosa", "agujero-negro"),
    ("lluvia", "vagabundo"),
    ("nieve", "cerezo-blanco"),
    ("sakura", "cerezo-rosa"),
    ("estrellas", "agujero-negro"),
    ("ceniza", "caballero"),
    ("tinta", "ronin"),
    ("eclipse", "horizonte-negro"),
    ("marea", "horizonte-negro"),
    ("azotea", "cerezo-luna"),
    ("lluvia-neon", "vagabundo"),
    ("tren", "vagabundo"),
    ("petalos", "cerezo-rosa"),
    ("dragon", "ronin"),
    ("medusas", "agujero-negro"),
    ("aurora", "perfil-luz"),
    ("santuario", "cascada"),
    ("brasas", "caballero"),
    ("ojos", "mirada"),
    ("papel", "cruz-tatuaje"),
    ("nubes-claras", "cruz-tatuaje"),
];

pub fn renamed(old: &str) -> What {
    match built(old) {
        What::None => RETIRED
            .iter()
            .find(|(name, _)| *name == old)
            .map_or(What::None, |(_, id)| built(id)),
        what => what,
    }
}

/// Los que se descargaban de la galería, que se retiró entera.
fn from_gallery(name: &str) -> bool {
    name.starts_with("galeria-")
}

impl Choice {
    /// Cambia de fondo; el encuadre vuelve al suyo.
    pub fn pick(&mut self, what: What) {
        self.framing = framing(&what);
        self.what = what;
    }

    /// Cuánto se ve el fondo.
    pub fn light(&self) -> f32 {
        [0.5, 0.75, 1.][usize::from(self.strength.min(2))]
    }

    pub fn photo(&self) -> i32 {
        match self.what {
            What::None => 0,
            What::Built(i) => i as i32 + 1,
            What::Image | What::Clip => OWN,
            What::Folder(_) | What::Path(_) => FOLDER,
        }
    }

    pub fn source(&self, dir: Option<&Path>) -> io::Result<Source> {
        let own = |name: &str| dir.map(|d| Source::File(d.join(name)));
        match &self.what {
            What::None => None,
            What::Built(i) => catalog::all()
                .get(*i)
                .map(|a| Source::File(a.video.clone())),
            What::Image => own(import::IMAGE),
            What::Clip => dir.and_then(|d| own(import::newest(d))),
            What::Folder(name) => own("fondos").map(|s| s.join(name)),
            What::Path(path) => Some(Source::File(path.clone())),
        }
        .ok_or(io::ErrorKind::NotFound.into())
    }

    /// Lo desconocido (un fondo que ya no existe) queda sin fondo.
    pub fn parse(text: &str) -> Choice {
        let all: Vec<(&str, &str)> = text
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim(), v.trim()))
            .collect();
        let get = |key| all.iter().rev().find(|(k, _)| *k == key).map(|(_, v)| *v);
        let one_of = |key, good: &[u8], normal: u8| {
            let n = get(key).and_then(|v| v.parse().ok());
            n.filter(|n| good.contains(n)).unwrap_or(normal)
        };
        // Hasta la 0.5: otros fondos, y quietos si Windows no se anima.
        let old = get("oscurecido").is_some();
        let mut c = Choice::default();
        c.pick(match get("fondo").unwrap_or("ninguno") {
            "imagen" => What::Image,
            "clip" => What::Clip,
            v => match v.strip_prefix("bucle:") {
                Some(name) if old && from_gallery(name) => built("agujero-negro"),
                Some(name) if import::safe_name(name) => What::Folder(name.into()),
                Some(_) => What::None,
                None => renamed(v),
            },
        });
        c.fps = get("fps")
            .and_then(|v| v.parse().ok())
            .map_or(30, |n: u32| match n {
                0 => 0,
                1..=20 => 15,
                _ => 30,
            });
        if old && matches!(c.what, What::Built(_)) {
            return c;
        }
        c.blur = one_of("desenfoque", &[0, 4, 12], 0);
        c.strength = one_of("intensidad", &[0, 1, 2], c.strength);
        c.shade = one_of("oscurecer", &[0, 1, 2], c.shade);
        c.framing = Framing {
            zoom: get("zoom")
                .and_then(|v| v.parse().ok())
                .filter(|z| (100..=200).contains(z))
                .unwrap_or(100),
            x: one_of("horizontal", &[0, 1, 2], c.framing.x),
            y: one_of("vertical", &[0, 1, 2], c.framing.y),
        };
        // Hasta la 0.5 se guardaba siempre `mover=0`, sin que nadie lo tocara:
        // no dice que alguien lo quisiera quieto.
        c.force = old || get("mover") != Some("0");
        c
    }

    pub fn to_text(&self) -> String {
        let what = match &self.what {
            What::Built(i) => catalog::all()[*i].id.clone(),
            What::Image => "imagen".into(),
            What::Clip => "clip".into(),
            What::Folder(name) => format!("bucle:{name}"),
            What::None | What::Path(_) => "ninguno".into(),
        };
        format!(
            "fondo={what}\nintensidad={}\noscurecer={}\nfps={}\nzoom={}\nhorizontal={}\nvertical={}\ndesenfoque={}\nmover={}\n",
            self.strength,
            self.shade,
            self.fps,
            self.framing.zoom,
            self.framing.x,
            self.framing.y,
            self.blur,
            u8::from(self.force),
        )
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("ventana.ini"), self.to_text())
    }

    pub fn load(dir: &Path) -> Choice {
        let text = fs::read_to_string(dir.join("ventana.ini"));
        let mut c = match &text {
            Ok(s) => Choice::parse(s),
            Err(_) => first(dir).unwrap_or_default(),
        };
        // El efecto del chat (hasta la 0.5) solo se veía sin fondo de ventana.
        // Se mira una vez: al guardar, `ventana.ini` ya es de los de ahora.
        let past = !text.as_ref().is_ok_and(|s| s.contains("oscurecer="));
        if past && let Ok(s) = fs::read_to_string(dir.join("fondo.ini")) {
            let get = |key| {
                s.lines()
                    .filter_map(|l| l.split_once('='))
                    .find(|(k, _)| k.trim() == key)
                    .map(|(_, v)| v.trim())
            };
            if c.what == What::None && get("donde") != Some("2") {
                c.pick(renamed(get("tema").unwrap_or("")));
                // «Quieta».
                if get("velocidad") == Some("0") {
                    c.fps = 0;
                }
            }
        }
        if text.map_or(c != Choice::default(), |s| s != c.to_text()) {
            _ = c.save(dir);
        }
        c
    }
}

/// `ventana.rgb` (hasta 0.3.0): id y oscurecido, tamaño, los píxeles ya
/// oscurecidos y los originales.
fn first(dir: &Path) -> io::Result<Choice> {
    let mut file = File::open(dir.join("ventana.rgb"))?;
    let mut head = [0; 6];
    file.read_exact(&mut head)?;
    let mut c = Choice::default();
    match head[0] {
        // Noche, Seda, Humo, Cosmos, Vidrio y Montaña.
        id @ 1..=6 => c.pick(renamed(
            ["agua", "humo", "humo", "agujero", "niebla", "aurora"][usize::from(id) - 1],
        )),
        7 => {
            let side = |i: usize| u32::from(u16::from_le_bytes([head[i], head[i + 1]]));
            let (w, h) = (side(2), side(4));
            if !(1..=900).contains(&w) || !(1..=550).contains(&h) {
                return Err(bucle::bad());
            }
            let mut rgb = image::RgbImage::new(w, h);
            // Primero los oscurecidos; encima, los originales.
            file.read_exact(&mut rgb)?;
            file.read_exact(&mut rgb)?;
            // Una más nueva no se pisa.
            if !dir.join(import::IMAGE).exists() {
                import::save_image(dir, rgb)?;
            }
            c.pick(What::Image);
        }
        _ => return Err(bucle::bad()),
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::super::reel::{Sink, band};
    use super::super::tests::temp;
    use super::*;
    use dl_pixels::film::Area;

    #[test]
    fn round_trip_and_unknown_values() {
        for what in [
            What::None,
            What::Built(3),
            What::Image,
            What::Clip,
            What::Folder("mar de noche.bucle".into()),
        ] {
            let c = Choice {
                what,
                strength: 0,
                shade: 2,
                fps: 15,
                framing: Framing {
                    zoom: 150,
                    x: 0,
                    y: 2,
                },
                blur: 4,
                force: false,
            };
            assert_eq!(Choice::parse(&c.to_text()), c);
        }
        let c = Choice::parse("basura\nfondo=seda\nintensidad=7\nfps=x\nzoom=9\n");
        assert_eq!(c, Choice::default());
        for evil in ["..\\x.bucle", "C:x.bucle", "a/b.bucle", ".bucle", "x.exe"] {
            assert_eq!(
                Choice::parse(&format!("fondo=bucle:{evil}")).what,
                What::None,
                "{evil}"
            );
        }
        // Los incluidos se pegan a la derecha; lo del usuario, al centro.
        let mut c = Choice::default();
        c.pick(What::Built(0));
        assert_eq!(c.framing.x, 2);
        c.pick(What::Image);
        assert_eq!(c.framing.x, 1);
    }

    /// Un `ventana.ini` de la 0.5 con ese fondo.
    fn old(what: &str) -> String {
        format!(
            "fondo={what}\noscurecido=50\nmover=0\nfps=60\nzoom=125\nhorizontal=1\nvertical=0\ndesenfoque=4\n"
        )
    }

    fn id(c: &Choice) -> &str {
        match c.what {
            What::Built(i) => &catalog::all()[i].id,
            _ => "",
        }
    }

    #[test]
    fn every_retired_name_has_a_place() {
        assert!(RETIRED.iter().all(|(_, new)| catalog::find(new).is_some()));
        let dir = temp("elige");
        let ini = dir.join("ventana.ini");
        for (old_id, new) in [
            ("agujero", "agujero-negro"),
            ("agua", "horizonte-negro"),
            ("brasas", "caballero"),
            ("aurora", "perfil-luz"),
        ] {
            fs::write(&ini, old(old_id)).unwrap();
            let c = Choice::load(&dir);
            // Con los ajustes nuevos: a la derecha, nítido y en marcha.
            assert_eq!(
                (id(&c), c.framing.x, c.blur, c.fps, c.force),
                (new, 2, 0, 30, true)
            );
            assert_eq!(Choice::load(&dir), c);
        }
        fs::write(&ini, old("otra-cosa")).unwrap();
        assert_eq!(Choice::load(&dir).what, What::None);
        // Lo suyo se conserva como estaba.
        fs::write(&ini, old("imagen")).unwrap();
        let c = Choice::load(&dir);
        assert_eq!(
            (c.what, c.framing, c.blur),
            (
                What::Image,
                Framing {
                    zoom: 125,
                    x: 1,
                    y: 0
                },
                4
            )
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_files_of_the_gallery_are_replaced() {
        let dir = temp("carpeta");
        fs::create_dir(dir.join("fondos")).unwrap();
        let file = |name: &str| dir.join("fondos").join(name);
        let mut scene = bucle::STILL.to_vec();
        scene.extend([0; 18]);
        fs::write(file("quieto.bucle"), &scene).unwrap();
        scene[16] = 3;
        for name in ["mis-ojos.bucle", "agujero-x.bucle", "otro.bucle"] {
            fs::write(file(name), &scene).unwrap();
        }
        fs::write(file("mar.bucle"), bucle::tests::sample(8, 8, &[1, 2])).unwrap();
        let bought = "galeria-3-60-00ff.bucle";
        fs::copy(file("mar.bucle"), file(bought)).unwrap();
        fs::write(dir.join("ventana.ini"), old(&format!("bucle:{bought}"))).unwrap();
        assert_eq!(id(&Choice::load(&dir)), "agujero-negro");
        // Lo suyo sigue puesto, aunque de los efectos solo quede la imagen.
        for name in [
            "mar.bucle",
            "quieto.bucle",
            "mis-ojos.bucle",
            "agujero-x.bucle",
        ] {
            fs::write(dir.join("ventana.ini"), old(&format!("bucle:{name}"))).unwrap();
            assert_eq!(Choice::load(&dir).what, What::Folder(name.into()));
        }
        // Elegido otra vez, a sabiendas: se queda.
        let text = format!("fondo=bucle:{bought}\nintensidad=2\n");
        assert_eq!(Choice::parse(&text).what, What::Folder(bought.into()));
        assert_eq!(fs::read_dir(dir.join("fondos")).unwrap().count(), 6);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_old_chat_effect_becomes_a_wallpaper_once() {
        let dir = temp("efecto");
        let effect = dir.join("fondo.ini");
        for (text, new) in [
            ("tema=nebulosa\ndonde=0\n", "agujero-negro"),
            ("tema=sakura\n", "cerezo-rosa"),
            ("tema=sakura\ndonde=2\n", ""),
            ("tema=ninguno\ndonde=1\n", ""),
            ("", ""),
        ] {
            fs::write(&effect, text).unwrap();
            assert_eq!(id(&Choice::load(&dir)), new, "{text}");
            assert_eq!(id(&Choice::load(&dir)), new);
            // Quitarlo después lo quita del todo, y su archivo sigue ahí.
            Choice::default().save(&dir).unwrap();
            assert_eq!(Choice::load(&dir), Choice::default());
            assert!(effect.exists());
            fs::remove_file(dir.join("ventana.ini")).unwrap();
        }
        // «Quieta» era una decisión; el `mover=0` de siempre, no.
        fs::write(&effect, "tema=sakura\nvelocidad=0\n").unwrap();
        fs::write(dir.join("ventana.ini"), old("ninguno")).unwrap();
        let c = Choice::load(&dir);
        assert_eq!((id(&c), c.fps, c.force), ("cerezo-rosa", 0, true));
        // Debajo de un fondo de ventana no se veía: manda la ventana.
        fs::write(&effect, "tema=lluvia\n").unwrap();
        fs::write(dir.join("ventana.ini"), "fondo=papel\nintensidad=1\n").unwrap();
        let c = Choice::load(&dir);
        assert_eq!((id(&c), c.strength), ("cruz-tatuaje", 1));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_first_format_still_migrates() {
        let file = |id: u8, w: u16, h: u16| {
            let mut v = vec![id, 75];
            v.extend(w.to_le_bytes());
            v.extend(h.to_le_bytes());
            let n = usize::from(w) * usize::from(h) * 3;
            v.extend(std::iter::repeat_n(20, n));
            v.extend(std::iter::repeat_n(200, n));
            v
        };
        let dir = temp("migra");
        let (old, ini) = (dir.join("ventana.rgb"), dir.join("ventana.ini"));
        for id in 1..=6 {
            fs::write(&old, file(id, 4, 2)).unwrap();
            let c = Choice::load(&dir);
            assert!(matches!(c.what, What::Built(_)) && old.exists(), "{id}");
            assert_eq!(Choice::load(&dir), c);
            fs::remove_file(&ini).unwrap();
        }
        fs::write(&old, file(7, 40, 20)).unwrap();
        assert_eq!(Choice::load(&dir).what, What::Image);
        let still = bucle::Still::open(File::open(dir.join(import::IMAGE)).unwrap()).unwrap();
        // Los píxeles sin oscurecer.
        let mut out = |_: Area, px: &[u32]| assert!((px[0] & 255).abs_diff(200) <= 2);
        still
            .paint(&mut Sink {
                band: &mut band(40),
                out: &mut out,
            })
            .unwrap();
        fs::remove_file(&ini).unwrap();
        // Sin `ventana.ini` se vuelve a mirar, pero la suya no se pisa.
        let image = dir.join(import::IMAGE);
        fs::write(&image, "otra").unwrap();
        assert_eq!(Choice::load(&dir).what, What::Image);
        assert_eq!(fs::read(&image).unwrap(), b"otra");
        fs::remove_file(&ini).unwrap();
        // Roto o cortado: sin fondo y sin error.
        let cut = &file(7, 40, 20)[..99];
        for bytes in [cut, &[7, 90], &[9; 60], &[]] {
            fs::write(&old, bytes).unwrap();
            assert_eq!(Choice::load(&dir), Choice::default());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
