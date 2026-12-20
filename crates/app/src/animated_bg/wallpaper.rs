//! Fondo de la ventana: un bucle (`bucle.rs`) incluido, de la carpeta
//! `fondos` de los datos del usuario, o su imagen. Hay un solo fotograma en
//! memoria, en un búfer que se reutiliza; los demás siguen en el disco.
//!
//! Se mueve solo con la ventana visible y con el foco, y sin «reducir
//! movimiento» (el de DisCol o, salvo que el usuario diga lo contrario, el
//! de Windows). Si no, no hay temporizador y queda quieto. En la bandeja
//! también suelta el búfer.
//!
//! La elección vive en `ventana.ini`, junto a `fondo.ini`.
#[path = "bucle.rs"]
mod bucle;

use super::{AppPrefs, AppWindow, Backdrop, ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};
use bucle::Bucle;
use slint::{ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Los incluidos, dibujados por `tools/bucles_propios.py`.
const BUILT: [(&str, &[u8]); 6] = [
    ("agujero", include_bytes!("../../res/fondos/agujero.bucle")),
    ("agua", include_bytes!("../../res/fondos/agua.bucle")),
    ("humo", include_bytes!("../../res/fondos/humo.bucle")),
    ("brasas", include_bytes!("../../res/fondos/brasas.bucle")),
    ("niebla", include_bytes!("../../res/fondos/niebla.bucle")),
    ("aurora", include_bytes!("../../res/fondos/aurora.bucle")),
];
/// `Backdrop.photo` de la imagen del usuario y de un bucle de su carpeta.
const IMAGE: i32 = 7;
const FOLDER: i32 = 8;
/// Oscurecido por defecto: el fondo se nota y hasta el texto atenuado se
/// lee sobre una zona blanca (ver `text_is_readable_at_the_default`).
const DIM: u8 = 70;
/// Bucles de la carpeta que se listan.
const MAX_LISTED: usize = 30;

#[derive(Clone, Debug, Default, PartialEq)]
enum What {
    #[default]
    None,
    Built(usize),
    Image,
    /// Nombre del archivo en la carpeta `fondos`.
    Folder(String),
    /// Solo app_mock.
    Path(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
struct Choice {
    what: What,
    dim: u8,
    /// Se mueve aunque Windows tenga apagadas las animaciones.
    force: bool,
}

impl Default for Choice {
    fn default() -> Self {
        Choice {
            what: What::None,
            dim: DIM,
            force: false,
        }
    }
}

/// Solo un nombre de archivo `.bucle`: nunca una ruta.
fn safe_name(s: &str) -> bool {
    s.len() <= 120
        && s.len() > ".bucle".len()
        && s.ends_with(".bucle")
        && !s.contains(['/', '\\', ':'])
        && !s.contains(char::is_control)
}

impl Choice {
    /// Lo desconocido (un fondo que ya no existe) queda sin fondo.
    fn parse(s: &str) -> Choice {
        let mut c = Choice::default();
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')) {
            let v = v.trim();
            match k.trim() {
                "fondo" => {
                    c.what = match v.strip_prefix("bucle:") {
                        Some(name) if safe_name(name) => What::Folder(name.into()),
                        None if v == "imagen" => What::Image,
                        _ => BUILT
                            .iter()
                            .position(|(key, _)| *key == v)
                            .map_or(What::None, What::Built),
                    }
                }
                "oscurecido" => {
                    if let Some(n) = v.parse().ok().filter(|n| (40..=95).contains(n)) {
                        c.dim = n;
                    }
                }
                "mover" => c.force = v == "1",
                _ => {}
            }
        }
        c
    }

    fn to_text(&self) -> String {
        let what = match &self.what {
            What::Built(i) => BUILT[*i].0.to_string(),
            What::Image => "imagen".into(),
            What::Folder(name) => format!("bucle:{name}"),
            What::None | What::Path(_) => "ninguno".into(),
        };
        format!(
            "fondo={what}\noscurecido={}\nmover={}\n",
            self.dim,
            u8::from(self.force)
        )
    }

    fn photo(&self) -> i32 {
        match self.what {
            What::None => 0,
            What::Built(i) => i as i32 + 1,
            What::Image => IMAGE,
            What::Folder(_) | What::Path(_) => FOLDER,
        }
    }

    fn open(&self) -> io::Result<Bucle> {
        let dir = || folder().ok_or(io::ErrorKind::NotFound);
        Bucle::file(File::open(match &self.what {
            What::None => return Err(io::ErrorKind::NotFound.into()),
            What::Built(i) => return Bucle::built(BUILT[*i].1),
            What::Image => dir()?.with_file_name("propia.bucle"),
            What::Folder(name) => dir()?.join(name),
            What::Path(path) => path.clone(),
        })?)
    }
}

/// `%LOCALAPPDATA%\DiscordLigero\fondos`; puede no existir.
fn folder() -> Option<PathBuf> {
    Some(super::path()?.with_file_name("fondos"))
}

// ------------------------------------------------- formato anterior

/// `ventana.rgb` (hasta 0.3.0): id y oscurecido, tamaño, los píxeles ya
/// oscurecidos y los originales. Los seis fondos de entonces ya no están:
/// cada uno pasa al incluido más parecido. La imagen propia se conserva.
fn migrate(dir: &Path) -> io::Result<Choice> {
    let old = dir.join("ventana.rgb");
    let mut file = File::open(&old)?;
    let mut head = [0; 6];
    file.read_exact(&mut head)?;
    let [id, dim, a, b, c, d] = head;
    let mut choice = Choice::default();
    match id {
        // Noche, Seda, Humo, Cosmos, Vidrio y Montaña.
        1..=6 => choice.what = What::Built([1, 2, 2, 0, 4, 5][usize::from(id) - 1]),
        7 => {
            let w = u32::from(u16::from_le_bytes([a, b]));
            let h = u32::from(u16::from_le_bytes([c, d]));
            if !(1..=900).contains(&w) || !(1..=550).contains(&h) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut rgb = image::RgbImage::new(w, h);
            // Primero los oscurecidos; encima, los originales.
            file.read_exact(&mut rgb)?;
            file.read_exact(&mut rgb)?;
            save_image(dir, rgb)?;
            choice.what = What::Image;
            choice.dim = dim.clamp(40, 95);
        }
        _ => return Err(io::ErrorKind::InvalidData.into()),
    }
    drop(file);
    fs::write(dir.join("ventana.ini"), choice.to_text())?;
    fs::remove_file(old)?;
    Ok(choice)
}

fn load() -> Choice {
    super::path()
        .as_deref()
        .and_then(Path::parent)
        .map(load_from)
        .unwrap_or_default()
}

fn load_from(dir: &Path) -> Choice {
    match fs::read_to_string(dir.join("ventana.ini")) {
        Ok(s) => Choice::parse(&s),
        Err(_) => migrate(dir).unwrap_or_default(),
    }
}

fn save(c: &Choice) -> io::Result<()> {
    let Some(path) = super::path() else {
        return Ok(());
    };
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path.with_file_name("ventana.ini"), c.to_text())
}

// ------------------------------------------------- imagen del usuario

/// La reduce al tope de un bucle, con su proporción.
fn shrink(image: image::DynamicImage) -> image::RgbImage {
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let scale = (400_000. / (w * h))
        .sqrt()
        .min(f64::from(bucle::MAX_SIDE) / w.max(h));
    if scale >= 1. {
        return image.into_rgb8();
    }
    let side = |n: f64| ((n * scale) as u32).max(1);
    image.thumbnail_exact(side(w), side(h)).into_rgb8()
}

fn save_image(dir: &Path, rgb: image::RgbImage) -> io::Result<()> {
    let rgb = shrink(rgb.into());
    let tmp = dir.join("propia.tmp");
    bucle::write_still(File::create(&tmp)?, &rgb)?;
    fs::rename(tmp, dir.join("propia.bucle"))
}

fn read_image(source: &Path) -> io::Result<image::RgbImage> {
    let file = File::open(source)?;
    if file.metadata()?.len() > 20 << 20 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut reader = image::ImageReader::new(io::BufReader::new(file)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(shrink(image))
}

/// Guarda lo elegido en los datos del usuario: un bucle entra en su carpeta
/// y una imagen se convierte en uno de un solo fotograma.
fn import(source: &Path, dir: &Path) -> io::Result<What> {
    let name = source.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !safe_name(name) {
        fs::create_dir_all(dir)?;
        save_image(dir, read_image(source)?)?;
        return Ok(What::Image);
    }
    let mut b = Bucle::file(File::open(source)?)?;
    b.frame(0, &mut vec![0; (b.width * b.height * 3) as usize])?;
    let dir = dir.join("fondos");
    fs::create_dir_all(&dir)?;
    // Elegido en la propia carpeta: copiarlo sobre sí mismo lo vaciaría.
    if source.parent().map(fs::canonicalize).transpose()? != Some(fs::canonicalize(&dir)?) {
        fs::copy(source, dir.join(name))?;
    }
    Ok(What::Folder(name.into()))
}

fn list(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .take(1000)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| safe_name(n))
        .collect();
    names.sort_unstable();
    names.truncate(MAX_LISTED);
    names
}

/// «mar-de-noche.bucle» se lee «Mar de noche».
fn title(name: &str) -> SharedString {
    let stem = name[..name.len() - ".bucle".len()].replace(['-', '_'], " ");
    let mut chars = stem.chars();
    let Some(first) = chars.next() else {
        return SharedString::default();
    };
    first.to_uppercase().chain(chars).collect::<String>().into()
}

// ------------------------------------------------------- reproductor

struct Player {
    bucle: Bucle,
    pixels: SharedPixelBuffer<Rgb8Pixel>,
    tone: [u8; 256],
}

#[derive(Default)]
struct State {
    choice: RefCell<Choice>,
    player: RefCell<Option<Player>>,
    timer: Timer,
    at: Cell<usize>,
    focused: Cell<bool>,
    listed: RefCell<Vec<String>>,
}

thread_local! {
    static STATE: State = State::default();
}

/// Comprime las luces y conserva el detalle de lo que ya es oscuro. Al 70 %
/// ningún canal pasa de 76, incluso en una foto blanca.
fn tone(dim: u8) -> [u8; 256] {
    let ceiling = 255 * (100 - u32::from(dim.min(95))) / 100;
    std::array::from_fn(|x| {
        let x = x as u32;
        (x * ceiling * 255 / (ceiling * (255 - x) + x * 255)) as u8
    })
}

/// Pinta el fotograma actual en el mismo búfer, sin copiarlo: antes lo
/// sueltan la propiedad y la Image (que la relee al llamarla).
fn draw(w: &AppWindow, s: &State) -> io::Result<()> {
    let g = w.global::<Backdrop>();
    let mut slot = s.player.borrow_mut();
    let Some(p) = slot.as_mut() else {
        return Ok(());
    };
    g.set_wallpaper(Image::default());
    w.invoke_release_wallpaper();
    let out = p.pixels.make_mut_bytes();
    p.bucle.frame(s.at.get() % p.bucle.frames(), out)?;
    dl_pixels::tone(&p.tone, out);
    g.set_wallpaper(Image::from_rgb8(p.pixels.clone()));
    Ok(())
}

fn start(w: &AppWindow, s: &State) -> io::Result<()> {
    let choice = s.choice.borrow();
    let bucle = choice.open()?;
    let pixels = SharedPixelBuffer::new(bucle.width, bucle.height);
    s.player.replace(Some(Player {
        bucle,
        pixels,
        tone: tone(choice.dim),
    }));
    draw(w, s)?;
    w.global::<Backdrop>().set_photo(choice.photo());
    Ok(())
}

fn may_move(w: &AppWindow, s: &State) -> bool {
    let g = w.global::<AppPrefs>();
    s.focused.get()
        && w.window().is_visible()
        && !w.window().is_minimized()
        && !g.get_reduce_motion()
        && (s.choice.borrow().force || !g.get_system_reduce_motion())
        && s.player
            .borrow()
            .as_ref()
            .is_some_and(|p| p.bucle.frames() > 1)
}

/// Muestra el fondo si falta y lo pone en marcha o en pausa.
fn refresh(w: &AppWindow, s: &State) -> io::Result<()> {
    let missing = s.player.borrow().is_none() && s.choice.borrow().what != What::None;
    if missing && w.window().is_visible() {
        start(w, s).inspect_err(|_| release(w))?;
    }
    if !may_move(w, s) {
        s.timer.stop();
        return Ok(());
    }
    if s.timer.running() {
        return Ok(());
    }
    let fps = s.player.borrow().as_ref().map_or(1, |p| p.bucle.fps);
    let weak = w.as_weak();
    s.timer.start(
        TimerMode::Repeated,
        Duration::from_millis(1000 / u64::from(fps)),
        move || {
            if let Some(w) = weak.upgrade() {
                STATE.with(|s| tick(&w, s));
            }
        },
    );
    Ok(())
}

fn tick(w: &AppWindow, s: &State) {
    if !may_move(w, s) {
        s.timer.stop();
        return;
    }
    let frames = s.player.borrow().as_ref().map_or(1, |p| p.bucle.frames());
    s.at.set((s.at.get() + 1) % frames);
    // El archivo se rompió en marcha: sin fondo.
    if draw(w, s).is_err() {
        release(w);
    }
}

/// `focused`: la ventana tiene el foco (o app_mock dice que da igual).
pub(super) fn wake(w: &AppWindow, focused: bool) {
    STATE.with(|s| {
        s.focused.set(focused);
        // En las pruebas no manda el Windows de quien las pasa.
        if !cfg!(test) && s.choice.borrow().what != What::None {
            w.global::<AppPrefs>()
                .set_system_reduce_motion(crate::system::reduce_motion());
        }
        let _ = refresh(w, s);
    });
}

/// Suelta el fotograma y el archivo. La elección se conserva.
pub(super) fn release(w: &AppWindow) {
    STATE.with(|s| {
        s.timer.stop();
        s.player.take();
    });
    let g = w.global::<Backdrop>();
    g.set_photo(0);
    g.set_wallpaper(Image::default());
    w.invoke_release_wallpaper();
}

fn publish(w: &AppWindow, s: &State) {
    let g = w.global::<Backdrop>();
    let c = s.choice.borrow();
    g.set_dim(c.dim.into());
    g.set_force_motion(c.force);
    let name = match &c.what {
        What::Folder(name) => Some(name.as_str()),
        What::Path(path) => path.file_name().and_then(|n| n.to_str()),
        _ => None,
    };
    let at = s
        .listed
        .borrow()
        .iter()
        .position(|n| Some(n.as_str()) == name);
    g.set_loop_index(at.map_or(-1, |i| i as i32));
}

/// Cambia de fondo. Si el nuevo no se puede leer, sigue el de antes.
fn set(w: &AppWindow, s: &State, next: Choice) -> io::Result<()> {
    release(w);
    let at = if s.choice.borrow().what == next.what {
        s.at.get()
    } else {
        0
    };
    let old = (s.choice.replace(next), s.at.replace(at));
    let done = refresh(w, s).and_then(|()| save(&s.choice.borrow()));
    if done.is_err() {
        release(w);
        s.choice.replace(old.0);
        s.at.set(old.1);
        let _ = refresh(w, s);
    }
    publish(w, s);
    done
}

fn show_list(w: &AppWindow, s: &State, names: Vec<String>) {
    let titles: Vec<SharedString> = names.iter().map(|n| title(n)).collect();
    w.global::<Backdrop>()
        .set_loops(ModelRc::new(VecModel::from(titles)));
    s.listed.replace(names);
    publish(w, s);
}

/// Las acciones de Ajustes > Temas. El diálogo de archivos atiende eventos
/// mientras está abierto: ningún préstamo puede seguir vivo entonces.
fn act(w: &AppWindow, s: &State, action: &str, n: i32) -> io::Result<()> {
    let mut next = s.choice.borrow().clone();
    match (action, usize::try_from(n).unwrap_or(usize::MAX)) {
        ("none", _) => next.what = What::None,
        ("built", i) if i < BUILT.len() => next.what = What::Built(i),
        ("loop", i) => {
            let Some(name) = s.listed.borrow().get(i).cloned() else {
                return Ok(());
            };
            next.what = What::Folder(name);
        }
        ("dim", _) => next.dim = n.clamp(40, 95) as u8,
        ("force", _) => next.force = n == 1,
        // app_mock no tiene carpeta: conserva la lista que le dieron.
        ("list", _) => {
            if let Some(dir) = folder() {
                show_list(w, s, list(&dir));
            }
            return Ok(());
        }
        #[cfg(windows)]
        ("pick", _) => {
            let path = super::path();
            let Some(dir) = path.as_deref().and_then(Path::parent) else {
                return Ok(());
            };
            let Some(source) = rfd::FileDialog::new()
                .add_filter(
                    "Imágenes y bucles",
                    &["jpg", "jpeg", "png", "webp", "bucle"],
                )
                .pick_file()
            else {
                return Ok(());
            };
            // No retener dos fondos mientras se lee el nuevo.
            release(w);
            next.what = import(&source, dir).inspect_err(|_| {
                let _ = refresh(w, s);
            })?;
            show_list(w, s, list(&dir.join("fondos")));
        }
        _ => return Ok(()),
    }
    set(w, s, next)
}

pub(super) fn connect(w: &AppWindow) {
    STATE.with(|s| {
        s.choice.replace(load());
        publish(w, s);
    });
    let weak = w.as_weak();
    w.global::<Backdrop>().on_wallpaper_action(move |action, n| {
        let Some(w) = weak.upgrade() else { return };
        let error = STATE.with(|s| act(&w, s, &action, n)).is_err();
        if action == "list" {
            return;
        }
        // El efecto del chat se para mientras la ventana tenga un fondo.
        w.global::<Backdrop>().invoke_wake();
        let s = w.global::<crate::Settings>();
        s.set_error(error);
        s.set_status(
            if error {
                "No se pudo leer o guardar el fondo. Usa una imagen de hasta 20 MB o un archivo .bucle."
            } else {
                ""
            }
            .into(),
        );
    });
}

/// Solo app_mock: `1`–`6` (incluidos) o la ruta de un `.bucle`, que además
/// llena la lista de Ajustes con los de su carpeta.
#[allow(dead_code)]
pub(super) fn mock(w: &AppWindow, what: &str, dim: u8, force: bool) {
    STATE.with(|s| {
        let what = match what.parse::<usize>() {
            Ok(i) => What::Built(i.clamp(1, BUILT.len()) - 1),
            Err(_) => What::Path(what.into()),
        };
        if let What::Path(p) = &what {
            show_list(w, s, p.parent().map(list).unwrap_or_default());
        }
        if let Err(e) = set(w, s, Choice { what, dim, force }) {
            eprintln!("fondo: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_slint_backend_testing::testing_backend::mock_elapsed_time;
    use slint::Model;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("discol-fondos-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `ventana.rgb` como lo escribía la 0.3.0.
    fn old_file(id: u8, dim: u8, w: u16, h: u16) -> Vec<u8> {
        let mut v = vec![id, dim];
        v.extend(w.to_le_bytes());
        v.extend(h.to_le_bytes());
        let n = usize::from(w) * usize::from(h) * 3;
        v.extend(std::iter::repeat_n(20, n));
        v.extend(std::iter::repeat_n(200, n));
        v
    }

    #[test]
    fn the_built_in_loops_are_valid_and_dark() {
        for (key, data) in BUILT {
            let mut b = Bucle::built(data).unwrap();
            assert!(b.frames() >= 30, "{key}");
            let mut out = vec![0; (b.width * b.height * 3) as usize];
            let mut first = Vec::new();
            let len = out.len() as u64;
            for i in 0..b.frames() {
                b.frame(i, &mut out).unwrap();
                let mean = out.iter().map(|x| u64::from(*x)).sum::<u64>() / len;
                assert!(mean < 60, "{key} {i}: {mean}");
                if i == 0 {
                    first = out.clone();
                }
            }
            // Del último al primero no hay salto.
            let jump = out
                .iter()
                .zip(&first)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum::<u64>();
            assert!(jump / len < 6, "{key}");
        }
    }

    #[test]
    fn text_is_readable_at_the_default() {
        let l = |v: f64| ((v / 255. + 0.055) / 1.055).powf(2.4);
        // Lo más claro que deja el oscurecido, bajo el velo del 30 % de los
        // paneles, contra `text-muted` (#9aa1ab) y `text` (#e6e8eb).
        let white = f64::from(tone(DIM)[255]) * 0.7;
        let ratio =
            |r, g, b| (0.2126 * l(r) + 0.7152 * l(g) + 0.0722 * l(b) + 0.05) / (l(white) + 0.05);
        assert!(ratio(154., 161., 171.) >= 4.5);
        assert!(ratio(230., 232., 235.) >= 7.);
        // Y se nota: los tonos medios conservan buena parte de su luz.
        assert!(tone(DIM)[60] >= 30, "{}", tone(DIM)[60]);
        assert!(tone(90)[255] <= 25);
    }

    #[test]
    fn choice_round_trip_and_unknown_values() {
        for what in [
            What::None,
            What::Built(3),
            What::Image,
            What::Folder("mar de noche.bucle".into()),
        ] {
            let c = Choice {
                what,
                dim: 80,
                force: true,
            };
            assert_eq!(Choice::parse(&c.to_text()), c);
        }
        let c = Choice::parse("basura\nfondo=seda\noscurecido=7\n");
        assert_eq!(c, Choice::default());
        for evil in ["..\\x.bucle", "C:x.bucle", "a/b.bucle", ".bucle", "x.exe"] {
            let c = Choice::parse(&format!("fondo=bucle:{evil}"));
            assert_eq!(c.what, What::None, "{evil}");
        }
    }

    #[test]
    fn retired_wallpapers_migrate() {
        let dir = temp("migra");
        let old = dir.join("ventana.rgb");
        let ini = dir.join("ventana.ini");
        for id in 1..=6 {
            fs::write(&old, old_file(id, 90, 4, 2)).unwrap();
            let c = load_from(&dir);
            assert!(matches!(c.what, What::Built(_)) && c.dim == DIM, "{id}");
            assert!(!old.exists());
            assert_eq!(load_from(&dir), c);
            fs::remove_file(&ini).unwrap();
        }
        // La imagen propia sigue, con su oscurecido y sus píxeles sin velo.
        fs::write(&old, old_file(7, 75, 40, 20)).unwrap();
        let c = load_from(&dir);
        assert_eq!((c.what, c.dim), (What::Image, 75));
        let mut b = Bucle::file(File::open(dir.join("propia.bucle")).unwrap()).unwrap();
        let mut out = vec![0; 40 * 20 * 3];
        b.frame(0, &mut out).unwrap();
        assert!(out.iter().all(|v| v.abs_diff(200) <= 2));
        drop(b);
        fs::remove_file(&ini).unwrap();
        // Roto o cortado: sin fondo y sin error.
        let cut = &old_file(7, 75, 40, 20)[..99];
        for bytes in [cut, &[7, 90], &[9; 60], &[]] {
            fs::write(&old, bytes).unwrap();
            assert_eq!(load_from(&dir), Choice::default());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn imports_loops_and_images_and_lists_the_folder() {
        let (from, dir) = (temp("origen"), temp("datos"));
        let folder = dir.join("fondos");
        assert!(list(&folder).is_empty());
        let source = from.join("mar-de_noche.bucle");
        fs::write(&source, bucle::tests::sample(8, 8, &[1, 2])).unwrap();
        let what = import(&source, &dir).unwrap();
        assert_eq!(what, What::Folder("mar-de_noche.bucle".into()));
        // Otra vez, ya desde la carpeta: no se vacía.
        let inside = folder.join("mar-de_noche.bucle");
        import(&inside, &dir).unwrap();
        assert!(Bucle::file(File::open(&inside).unwrap()).is_ok());
        fs::write(folder.join("nota.txt"), "x").unwrap();
        assert_eq!(list(&folder), ["mar-de_noche.bucle"]);
        assert_eq!(title("mar-de_noche.bucle"), "Mar de noche");
        // Un bucle roto no entra.
        let broken = from.join("roto.bucle");
        fs::write(&broken, "DCBUCLE1").unwrap();
        assert!(import(&broken, &dir).is_err());
        assert_eq!(list(&folder).len(), 1);
        // Una imagen grande se reduce al tope.
        let photo = from.join("foto.png");
        image::RgbImage::new(1200, 1900).save(&photo).unwrap();
        assert_eq!(import(&photo, &dir).unwrap(), What::Image);
        let b = Bucle::file(File::open(dir.join("propia.bucle")).unwrap()).unwrap();
        assert!(b.width * b.height <= bucle::MAX_PIXELS && b.height > b.width);
        drop(b);
        fs::remove_dir_all(from).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plays_pauses_and_releases() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        w.show().unwrap();
        let g = w.global::<Backdrop>();
        let prefs = w.global::<AppPrefs>();
        let dir = temp("marcha");
        let path = dir.join("a.bucle");
        fs::write(&path, bucle::tests::sample(16, 8, &[20, 120, 220])).unwrap();
        let good = path.to_str().unwrap();
        let running = || STATE.with(|s| s.timer.running());
        let at = || STATE.with(|s| s.at.get());
        let pixel = || g.get_wallpaper().to_rgb8().unwrap().as_bytes()[0];
        wake(&w, true);
        assert!(!running() && g.get_photo() == 0);
        mock(&w, good, 70, false);
        assert!(running() && g.get_photo() == FOLDER);
        assert_eq!((g.get_loops().row_count(), g.get_loop_index()), (1, 0));
        let first = pixel();
        mock_elapsed_time(100);
        assert_eq!(at(), 1);
        assert!(pixel() > first);
        // Siempre el mismo búfer.
        let address = || {
            STATE.with(|s| {
                let p = s.player.borrow();
                p.as_ref().unwrap().pixels.as_bytes().as_ptr()
            })
        };
        let buffer = address();
        for _ in 0..6 {
            // Como al pintar: la Image lee y retiene el fotograma.
            assert_eq!(w.invoke_release_wallpaper(), 16);
            mock_elapsed_time(100);
            assert_eq!(address(), buffer);
        }
        // Sin foco: sin temporizador y con el último fotograma puesto.
        wake(&w, false);
        let still = at();
        assert!(!running() && g.get_photo() == FOLDER);
        mock_elapsed_time(1000);
        assert_eq!(at(), still);
        // «Reducir movimiento», de DisCol y de Windows, en marcha.
        let dis = |on| prefs.set_reduce_motion(on);
        let win = |on| prefs.set_system_reduce_motion(on);
        for set in [&dis as &dyn Fn(bool), &win] {
            wake(&w, true);
            assert!(running());
            set(true);
            mock_elapsed_time(100);
            assert!(!running() && pixel() > 0);
            wake(&w, true);
            assert!(!running());
            set(false);
        }
        // Si el usuario lo pide, Windows no lo para; DisCol, sí.
        mock(&w, good, 70, true);
        win(true);
        wake(&w, true);
        assert!(running());
        dis(true);
        wake(&w, true);
        assert!(!running());
        dis(false);
        win(false);
        // En la bandeja suelta el búfer; al volver sigue por donde iba.
        wake(&w, true);
        mock_elapsed_time(100);
        let seen = at();
        w.hide().unwrap();
        release(&w);
        wake(&w, true);
        assert!(!running() && STATE.with(|s| s.player.borrow().is_none()));
        assert_eq!(w.invoke_release_wallpaper(), 0);
        w.show().unwrap();
        wake(&w, true);
        assert!(running() && at() == seen);
        // Un archivo roto no quita el fondo que había.
        let broken = dir.join("b.bucle");
        fs::write(&broken, "nada").unwrap();
        mock(&w, broken.to_str().unwrap(), 70, false);
        assert!(running() && g.get_photo() == FOLDER);
        // Un fotograma roto a mitad del bucle: se queda sin fondo.
        let mut data = bucle::tests::sample(16, 8, &[20, 120]);
        let second = u32::from_le_bytes(data[20..24].try_into().unwrap()) as usize;
        data[second..].fill(0);
        fs::write(&broken, data).unwrap();
        mock(&w, broken.to_str().unwrap(), 70, false);
        assert!(running());
        mock_elapsed_time(100);
        assert!(!running() && g.get_photo() == 0);
        // Los incluidos y «Sin fondo», desde Ajustes.
        STATE.with(|s| {
            act(&w, s, "built", 3).unwrap();
            assert_eq!(g.get_photo(), 4);
            act(&w, s, "dim", 90).unwrap();
            assert_eq!(g.get_dim(), 90);
            act(&w, s, "loop", 99).unwrap();
            assert!(running());
            act(&w, s, "none", 0).unwrap();
            assert!(!running() && g.get_photo() == 0);
            s.choice.take();
        });
        fs::remove_dir_all(dir).unwrap();
    }
}
