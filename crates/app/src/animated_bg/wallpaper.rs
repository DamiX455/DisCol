//! Fondo de la ventana: uno incluido, uno de la carpeta `fondos` de los datos
//! del usuario, o su imagen. Aquí están la elección y cuándo se mueve; lo
//! pinta `engine.rs`.
//!
//! Se mueve solo con la ventana visible y con el foco, y sin «reducir
//! movimiento» (el de DisCol o, salvo que el usuario diga lo contrario, el
//! de Windows). Si no, no hay hilo ni temporizador y queda quieto. Con un
//! juego a pantalla completa la ventana no tiene el foco. En la bandeja
//! suelta también la imagen.
//!
//! La elección vive en `ventana.ini`, junto a `fondo.ini`.
#[path = "bucle.rs"]
pub(crate) mod bucle;
#[cfg(any(windows, test))]
#[path = "clip.rs"]
mod clip;
#[path = "engine.rs"]
mod engine;
#[path = "escena.rs"]
pub(crate) mod escena;
#[path = "pace.rs"]
mod pace;
#[path = "pages.rs"]
mod pages;

use super::{AppPrefs, AppWindow, Backdrop, ComponentHandle};
use bucle::Source;
use dl_pixels::still::Framing;
use engine::Engine;
use i_slint_backend_winit::live;
use pace::{Governor, Pace, STEPS};
use slint::winit_030::WinitWindowAccessor;
use slint::{ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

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
/// Intentos, cada 100 ms, de encontrar la ventana recién creada.
const RETRIES: u32 = 30;
/// Bucles de la carpeta que se listan.
const MAX_LISTED: usize = 64;

#[derive(Clone, Debug, Default, PartialEq)]
enum What {
    #[default]
    None,
    Built(usize),
    Image,
    Clip,
    /// Nombre del archivo en la carpeta `fondos`.
    Folder(String),
    /// Solo app_mock.
    Path(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
struct Choice {
    what: What,
    dim: u8,
    framing: Framing,
    /// Se mueve aunque Windows tenga apagadas las animaciones.
    force: bool,
    /// «Fluidez del fondo»: 15, 30 o 60 pasos por segundo como mucho.
    fps: u32,
}

impl Default for Choice {
    fn default() -> Self {
        Choice {
            what: What::None,
            dim: DIM,
            framing: Framing::default(),
            force: false,
            fps: 60,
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
                        None if v == "clip" => What::Clip,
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
                "zoom" => {
                    c.framing.zoom = v
                        .parse()
                        .ok()
                        .filter(|z| (100..=200).contains(z))
                        .unwrap_or(100)
                }
                "horizontal" => c.framing.x = v.parse().ok().filter(|x| *x <= 2).unwrap_or(1),
                "vertical" => c.framing.y = v.parse().ok().filter(|y| *y <= 2).unwrap_or(1),
                "desenfoque" => {
                    c.framing.blur = v
                        .parse()
                        .ok()
                        .filter(|d| matches!(d, 0 | 4 | 12))
                        .unwrap_or(0)
                }
                "mover" => c.force = v == "1",
                "fps" => {
                    if let Some(n) = v.parse().ok().filter(|n| STEPS.contains(n)) {
                        c.fps = n;
                    }
                }
                _ => {}
            }
        }
        c
    }

    fn to_text(&self) -> String {
        let what = match &self.what {
            What::Built(i) => BUILT[*i].0.to_string(),
            What::Image => "imagen".into(),
            What::Clip => "clip".into(),
            What::Folder(name) => format!("bucle:{name}"),
            What::None | What::Path(_) => "ninguno".into(),
        };
        format!(
            "fondo={what}\noscurecido={}\nmover={}\nfps={}\nzoom={}\nhorizontal={}\nvertical={}\ndesenfoque={}\n",
            self.dim,
            u8::from(self.force),
            self.fps,
            self.framing.zoom,
            self.framing.x,
            self.framing.y,
            self.framing.blur
        )
    }

    fn photo(&self) -> i32 {
        match self.what {
            What::None => 0,
            What::Built(i) => i as i32 + 1,
            What::Image | What::Clip => IMAGE,
            What::Folder(_) | What::Path(_) => FOLDER,
        }
    }

    fn open(&self) -> io::Result<Source> {
        let dir = || folder().ok_or(io::ErrorKind::NotFound);
        Ok(Source::File(File::open(match &self.what {
            What::None => return Err(io::ErrorKind::NotFound.into()),
            What::Built(i) => return Ok(Source::Built(BUILT[*i].1)),
            What::Image => dir()?.with_file_name("propia.bucle"),
            What::Clip => dir()?.with_file_name("clip.bucle"),
            What::Folder(name) => dir()?.join(name),
            What::Path(path) => path.clone(),
        })?))
    }
}

pub(crate) fn download_dir() -> Option<PathBuf> {
    folder()
}

pub(crate) fn apply_download(w: &AppWindow, name: &str, fps: u8) -> io::Result<()> {
    if !safe_name(name) {
        return Err(bucle::bad());
    }
    let dir = folder().ok_or(io::ErrorKind::NotFound)?;
    engine::check(Source::File(File::open(dir.join(name))?))?;
    STATE.with(|s| {
        let mut next = s.choice.borrow().clone();
        next.what = What::Folder(name.into());
        next.fps = u32::from(fps);
        release(w);
        set(w, s, next)?;
        show_list(w, s, list(&dir));
        w.global::<Backdrop>().invoke_wake();
        Ok(())
    })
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

/// La reduce a 2560×1440 (o esos píxeles con otra forma), con su proporción.
fn shrink(image: image::DynamicImage) -> image::RgbImage {
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let scale = (f64::from(escena::MAX_PIXELS) / (w * h))
        .sqrt()
        .min(f64::from(escena::MAX_SIDE) / w.max(h));
    if scale >= 1. && w.min(h) >= 2. {
        return image.into_rgb8();
    }
    let side = |n: f64| ((n * scale.min(1.)) as u32).max(2);
    image.thumbnail_exact(side(w), side(h)).into_rgb8()
}

fn save_image(dir: &Path, rgb: image::RgbImage) -> io::Result<()> {
    let rgb = shrink(rgb.into());
    let tmp = dir.join("propia.tmp");
    escena::write_still(io::BufWriter::new(File::create(&tmp)?), &rgb)?;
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
/// y una imagen se convierte en uno que no se mueve.
fn import(source: &Path, dir: &Path) -> io::Result<What> {
    let name = source.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !safe_name(name) {
        fs::create_dir_all(dir)?;
        save_image(dir, read_image(source)?)?;
        return Ok(What::Image);
    }
    engine::check(Source::File(File::open(source)?))?;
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

#[derive(Default)]
struct State {
    choice: RefCell<Choice>,
    engine: RefCell<Option<Rc<Engine>>>,
    /// Segundos de animación: sigue por donde iba tras una pausa.
    clock: Cell<f64>,
    last: Cell<Option<Instant>>,
    governor: RefCell<Option<Governor>>,
    pace: RefCell<Option<Pace>>,
    /// Marca el paso mientras no haya una ventana de Windows (pruebas).
    timer: Timer,
    /// La ventana que ya pinta este fondo.
    installed: Cell<Option<live::WindowId>>,
    retry: Timer,
    tries: Cell<u32>,
    focused: Cell<bool>,
    listed: RefCell<Vec<String>>,
    #[cfg(feature = "mock")]
    log: RefCell<Vec<(Instant, f32)>>,
}

thread_local! {
    static STATE: State = State::default();
}

/// Abre el fondo elegido. Se verá cuando `install` lo ponga en la ventana.
fn start(w: &AppWindow, s: &State) -> io::Result<()> {
    let choice = s.choice.borrow();
    let weak = w.as_weak();
    let engine = Engine::open(choice.open()?, choice.dim, move || {
        let _ = weak.upgrade_in_event_loop(|w| STATE.with(|s| arrived(&w, s)));
    })?;
    engine.adjust(choice.dim, choice.framing)?;
    #[cfg(windows)]
    if engine.is_video() && choice.framing.blur > 0 {
        engine.soften(choice.open()?, choice.framing.blur)?;
    }
    s.engine.replace(Some(Rc::new(engine)));
    s.tries.set(0);
    w.global::<Backdrop>().set_photo(choice.photo());
    Ok(())
}

/// La imagen de la escena está lista (o el archivo no servía).
fn arrived(w: &AppWindow, s: &State) {
    let engine = s.engine.borrow().clone();
    match engine.as_ref().map(|e| e.arrived()) {
        Some(Ok(true)) => install(w, s, true),
        Some(Err(_)) if engine.as_ref().is_some_and(|e| e.is_video()) => {
            // Si falta espacio, conservar el vídeo original y no repetir
            // un trabajo fallido al restaurar la ventana.
            s.choice.borrow_mut().framing.blur = 0;
            let _ = save(&s.choice.borrow());
            publish(w, s);
            let settings = w.global::<crate::Settings>();
            settings.set_error(true);
            settings.set_status(
                t!("No se pudo preparar el desenfoque. Se conserva el vídeo original.").into(),
            );
        }
        Some(Err(_)) => release(w),
        _ => {}
    }
}

/// Pone el fondo detrás de la ventana, que se repinta entera. Nada, si ya lo
/// tiene y no es `again`.
fn install(w: &AppWindow, s: &State, again: bool) {
    let Some(engine) = s.engine.borrow().clone() else {
        return;
    };
    let id = w.window().with_winit_window(|win| {
        if again || s.installed.get() != Some(win.id()) {
            live::set_backdrop(win, Some(engine));
            w.window().request_redraw();
        }
        win.id()
    });
    s.installed.set(id);
    if id.is_none() && s.tries.replace(s.tries.get() + 1) < RETRIES {
        let weak = w.as_weak();
        s.retry.start(
            TimerMode::SingleShot,
            Duration::from_millis(100),
            move || {
                if let Some(w) = weak.upgrade() {
                    STATE.with(|s| {
                        let _ = refresh(&w, s);
                    });
                }
            },
        );
    }
}

fn may_move(w: &AppWindow, s: &State) -> bool {
    let g = w.global::<AppPrefs>();
    s.focused.get()
        && w.window().is_visible()
        && !w.window().is_minimized()
        && !g.get_reduce_motion()
        && !w.global::<Backdrop>().get_still()
        && (s.choice.borrow().force || !g.get_system_reduce_motion())
        && !w.global::<crate::Theme>().get_low_power()
        && s.engine.borrow().as_ref().is_some_and(|e| e.top_fps() > 0)
}

fn pause(s: &State) {
    s.timer.stop();
    s.pace.take();
    s.governor.take();
    s.last.set(None);
    if let Some(e) = &*s.engine.borrow() {
        e.set_moving(false);
    }
}

/// Muestra el fondo si falta y lo pone en marcha o en pausa.
fn refresh(w: &AppWindow, s: &State) -> io::Result<()> {
    let visible = w.window().is_visible();
    if visible && s.engine.borrow().is_none() && s.choice.borrow().what != What::None {
        start(w, s).inspect_err(|_| release(w))?;
    }
    let Some(engine) = s.engine.borrow().clone().filter(|_| visible) else {
        pause(s);
        return Ok(());
    };
    if !may_move(w, s) {
        pause(s);
        install(w, s, false);
        return Ok(());
    }
    // Al volver de una pausa hay que pintar otra vez la interfaz: se guarda
    // para moverse detrás de ella.
    let again = engine.set_moving(true);
    install(w, s, again);
    let top = crate::modes::background_fps(
        s.choice.borrow().fps.min(engine.top_fps()),
        w.global::<crate::Resources>().get_saving(),
    );
    if s.governor.borrow().as_ref().is_none_or(|g| g.top != top) {
        s.timer.stop();
        if let Some(p) = &*s.pace.borrow() {
            p.set_fps(top);
        }
        engine.fps.set(top);
        s.governor.replace(Some(Governor::new(top)));
    }
    let fps = engine.fps.get();
    let weak = w.as_weak();
    if s.installed.get().is_some() {
        s.timer.stop();
        if s.pace.borrow().is_none() {
            let notify = move |at| {
                let _ = weak.upgrade_in_event_loop(move |w| STATE.with(|s| tick(&w, s, at)));
            };
            s.pace.replace(Pace::start(fps, notify).ok());
        }
    } else if !s.timer.running() {
        let every = Duration::from_millis(1000 / u64::from(fps));
        s.timer.start(TimerMode::Repeated, every, move || {
            if let Some(w) = weak.upgrade() {
                STATE.with(|s| tick(&w, s, Instant::now()));
            }
        });
    }
    Ok(())
}

// Solo penalizar repintados cuando el reloj ya pierde pasos.
fn frame_cost(ms: f32, dt: f64, fps: u32, touched: f32) -> f32 {
    let budget = 1000. / fps.max(1) as f32;
    if touched > 0. && dt * 1000. > f64::from(budget) * 1.35 {
        ms.max(budget)
    } else {
        ms
    }
}

#[test]
fn video_only_yields_when_late() {
    assert_eq!(frame_cost(3., 1. / 60., 60, 0.9), 3.);
    let mut g = Governor::new(60);
    for _ in 0..65 {
        g.feed(frame_cost(3., 0.033, 60, 0.9));
    }
    assert!(g.fps < 60);
}

/// Un paso: avanza hasta `at` y pinta lo que se movió.
fn tick(w: &AppWindow, s: &State, at: Instant) {
    let Some(engine) = s.engine.borrow().clone() else {
        return;
    };
    if !may_move(w, s) {
        pause(s);
        return;
    }
    let touched = engine.take_touched();
    let begin = Instant::now();
    let dt = match s.last.replace(Some(at)) {
        Some(last) => at.saturating_duration_since(last).as_secs_f64(),
        None => 0.,
    };
    // Tras un tirón sigue desde donde estaba, sin dar un salto.
    s.clock.set(s.clock.get() + dt.min(0.1));
    // El archivo se rompió en marcha: sin fondo.
    if engine.advance(s.clock.get()).is_err() {
        release(w);
        return;
    }
    if s.installed.get().is_some() {
        w.window().with_winit_window(live::step);
    }
    let ms = begin.elapsed().as_secs_f32() * 1000.;
    #[cfg(feature = "mock")]
    s.log.borrow_mut().push((Instant::now(), ms));
    if let Some(g) = &mut *s.governor.borrow_mut()
        && g.feed(frame_cost(ms, dt, engine.fps.get(), touched))
    {
        engine.fps.set(g.fps);
        if let Some(p) = &*s.pace.borrow() {
            p.set_fps(g.fps);
        }
    }
    attended(s);
}

fn attended(s: &State) {
    if let Some(p) = &*s.pace.borrow() {
        p.attended();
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

/// Suelta la imagen y el archivo. La elección se conserva.
pub(super) fn release(w: &AppWindow) {
    STATE.with(|s| {
        pause(s);
        s.retry.stop();
        live::clear_backdrops();
        if s.installed.take().is_some() {
            w.window().request_redraw();
        }
        s.engine.take();
    });
    w.global::<Backdrop>().set_photo(0);
}

fn publish(w: &AppWindow, s: &State) {
    let g = w.global::<Backdrop>();
    let c = s.choice.borrow();
    g.set_dim(c.dim.into());
    g.set_enlarge(c.framing.zoom.into());
    g.set_anchor_x(c.framing.x.into());
    g.set_anchor_y(c.framing.y.into());
    g.set_softness(c.framing.blur.into());
    g.set_force_motion(c.force);
    g.set_fluency(c.fps as i32);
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

/// Cambia de fondo o cómo se ve. Si el nuevo no se puede leer, sigue el de
/// antes.
fn set(w: &AppWindow, s: &State, next: Choice) -> io::Result<()> {
    let old = s.choice.replace(next);
    let same = s.choice.borrow().what == old.what;
    let engine = s.engine.borrow().clone();
    let done = match engine {
        // Solo el oscurecido, el movimiento o la fluidez: sin parpadeo.
        Some(engine)
            if same
                && (!engine.is_video() || old.framing.blur == s.choice.borrow().framing.blur) =>
        {
            pause(s);
            let (dim, framing) = {
                let c = s.choice.borrow();
                (c.dim, c.framing)
            };
            let redraw = if dim == old.dim && framing == old.framing {
                Ok(())
            } else {
                engine.adjust(dim, framing).map(|()| install(w, s, true))
            };
            redraw.and_then(|()| refresh(w, s))
        }
        _ => {
            release(w);
            refresh(w, s)
        }
    };
    let done = done.and_then(|()| save(&s.choice.borrow()));
    if done.is_err() {
        release(w);
        s.choice.replace(old);
        let _ = refresh(w, s);
    } else if !same {
        s.clock.set(0.);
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

#[cfg(windows)]
fn convert_clip(w: &AppWindow, source: PathBuf, dir: PathBuf) -> io::Result<()> {
    let weak = w.as_weak();
    let before = STATE.with(|s| s.choice.borrow().what.clone());
    let work = move || {
        let result = clip::import(&source, &dir);
        let _ = weak.upgrade_in_event_loop(move |w| clip_ready(&w, before, result));
    };
    std::thread::Builder::new()
        .name("importar-fondo".into())
        .spawn(work)?;
    w.global::<Backdrop>().set_importing(true);
    Ok(())
}

#[cfg(windows)]
fn clip_ready(w: &AppWindow, before: What, result: io::Result<()>) {
    w.global::<Backdrop>().set_importing(false);
    let result = result.and_then(|()| {
        STATE.with(|s| {
            let mut next = s.choice.borrow().clone();
            if next.what != before {
                return Ok(());
            }
            next.what = What::Clip;
            release(w);
            set(w, s, next)
        })
    });
    w.global::<Backdrop>().invoke_wake();
    let settings = w.global::<crate::Settings>();
    settings.set_error(result.is_err());
    let message = if result.is_err() {
        t!("No se pudo importar el vídeo. Usa un MP4 o GIF de hasta 1280 × 720 y 64 MB.")
    } else {
        ""
    };
    settings.set_status(message.into());
}

/// El archivo elegido: un vídeo se convierte aparte y lo demás se pone ya.
#[cfg(windows)]
fn picked(w: &AppWindow, source: PathBuf) -> io::Result<()> {
    let path = super::path();
    let Some(dir) = path.as_deref().and_then(Path::parent) else {
        return Ok(());
    };
    if source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4") || ext.eq_ignore_ascii_case("gif"))
    {
        if w.global::<Backdrop>().get_importing() {
            return Ok(());
        }
        return convert_clip(w, source, dir.to_path_buf());
    }
    STATE.with(|s| {
        // No retener dos fondos mientras se lee el nuevo.
        release(w);
        let what = crate::images::catch_decode(|| import(&source, dir))
            .unwrap_or_else(|_| Err(io::ErrorKind::InvalidData.into()))
            .inspect_err(|_| {
                let _ = refresh(w, s);
            })?;
        show_list(w, s, list(&dir.join("fondos")));
        let mut next = s.choice.borrow().clone();
        next.what = what;
        set(w, s, next)
    })
}

/// Lo que se ve al acabar una acción de Ajustes > Temas.
fn report(w: &AppWindow, error: bool) {
    // El efecto del chat se para mientras la ventana tenga un fondo.
    w.global::<Backdrop>().invoke_wake();
    let s = w.global::<crate::Settings>();
    s.set_error(error);
    s.set_status(
        if error {
            t!("No se pudo leer o guardar el fondo. Usa una imagen de hasta 20 MB o un archivo .bucle.")
        } else {
            ""
        }
        .into(),
    );
}

/// Las acciones de Ajustes > Temas.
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
        ("zoom", _) => next.framing.zoom = n.clamp(100, 200) as u8,
        ("x", _) => next.framing.x = n.clamp(0, 2) as u8,
        ("y", _) => next.framing.y = n.clamp(0, 2) as u8,
        ("blur", 0 | 4 | 12) => next.framing.blur = n as u8,
        ("dim", _) => next.dim = n.clamp(40, 95) as u8,
        ("force", _) => next.force = n == 1,
        ("fps", n) if STEPS.contains(&(n as u32)) => next.fps = n as u32,
        // app_mock no tiene carpeta: conserva la lista que le dieron.
        ("list", _) => {
            if let Some(dir) = folder() {
                show_list(w, s, list(&dir));
            }
            return Ok(());
        }
        #[cfg(windows)]
        ("pick", _) => {
            let opened = crate::files::ask(
                w,
                |dialog| {
                    let kinds = ["jpg", "jpeg", "png", "webp", "bucle", "gif", "mp4"];
                    dialog
                        .add_filter(t!("Imágenes, vídeos y bucles"), &kinds)
                        .pick_file()
                },
                |w, source| report(w, picked(w, source).is_err()),
            );
            return if opened {
                Ok(())
            } else {
                Err(io::ErrorKind::Other.into())
            };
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
    w.global::<Backdrop>().on_preview(|| {
        STATE.with(|s| {
            s.engine
                .borrow()
                .as_ref()
                .map_or_else(slint::Image::default, |e| e.preview())
        })
    });
    w.global::<Backdrop>()
        .on_wallpaper_action(move |action, n| {
            let Some(w) = weak.upgrade() else { return };
            let error = STATE.with(|s| act(&w, s, &action, n)).is_err();
            if action != "list" {
                report(&w, error);
            }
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
        let fps = std::env::var("DL_MOCK_FONDO_FPS").ok();
        let next = Choice {
            what,
            dim,
            force,
            framing: Framing::default(),
            fps: fps.and_then(|v| v.parse().ok()).unwrap_or(60),
        };
        if let Err(e) = set(w, s, next) {
            eprintln!("fondo: {e}");
        }
    });
    #[cfg(feature = "mock")]
    if let Ok(v) = std::env::var("DL_MOCK_FONDO_MEDIDA")
        && let Some((seconds, file)) = v.split_once(':')
    {
        measure(seconds.parse().unwrap_or(10), file.into());
    }
}

/// `DL_MOCK_FONDO_MEDIDA=10:archivo`: tras 5 s de calma, mide 10 s de pasos.
#[cfg(feature = "mock")]
fn measure(seconds: u64, file: PathBuf) {
    Timer::single_shot(Duration::from_secs(5), || {
        STATE.with(|s| s.log.borrow_mut().clear());
    });
    Timer::single_shot(Duration::from_secs(5 + seconds), move || {
        STATE.with(|s| {
            let log = s.log.take();
            let mut gaps: Vec<f64> = log
                .windows(2)
                .map(|p| (p[1].0 - p[0].0).as_secs_f64() * 1000.)
                .collect();
            let mut costs: Vec<f64> = log.iter().map(|l| l.1.into()).collect();
            gaps.sort_by(f64::total_cmp);
            costs.sort_by(f64::total_cmp);
            let at = |v: &[f64], k: f64| v.get((v.len() as f64 * k) as usize).copied();
            let line = |v: &[f64]| {
                let [a, b, c] = [0.5, 0.95, 0.99].map(|k| at(v, k).unwrap_or(0.));
                let worst = v.last().copied().unwrap_or(0.);
                format!("p50 {a:.2} p95 {b:.2} p99 {c:.2} peor {worst:.2} ms")
            };
            let text = format!(
                "{:.1} pasos/s; intervalo {}; coste {}\n",
                log.len() as f64 / seconds as f64,
                line(&gaps),
                line(&costs)
            );
            let _ = fs::write(&file, text);
        });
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
    fn the_built_in_ones_are_valid_and_move() {
        for (key, data) in BUILT {
            engine::check(Source::Built(data)).unwrap();
            let e = Engine::open(Source::Built(data), DIM, || {}).unwrap();
            assert_eq!(e.top_fps(), 60, "{key}");
        }
    }

    #[test]
    fn text_is_readable_at_the_default() {
        let l = |v: f64| ((v / 255. + 0.055) / 1.055).powf(2.4);
        // Lo más claro que deja el oscurecido, bajo el velo del 30 % de los
        // paneles, contra `text-muted` (#9aa1ab) y `text` (#e6e8eb).
        let top = dl_pixels::still::ceiling(DIM);
        let white = f64::from(top) * 0.7;
        let ratio =
            |r, g, b| (0.2126 * l(r) + 0.7152 * l(g) + 0.0722 * l(b) + 0.05) / (l(white) + 0.05);
        assert!(ratio(154., 161., 171.) >= 4.5);
        assert!(ratio(230., 232., 235.) >= 7.);
        // Y se nota: los tonos medios conservan buena parte de su luz.
        assert!(dl_pixels::still::tone(60., top) >= 30.);
        assert!(dl_pixels::still::ceiling(90) <= 25.);
    }

    #[test]
    fn choice_round_trip_and_unknown_values() {
        for what in [
            What::None,
            What::Built(3),
            What::Image,
            What::Clip,
            What::Folder("mar de noche.bucle".into()),
        ] {
            let c = Choice {
                what,
                dim: 80,
                framing: Framing {
                    zoom: 150,
                    x: 0,
                    y: 2,
                    blur: 4,
                },
                force: true,
                fps: 30,
            };
            assert_eq!(Choice::parse(&c.to_text()), c);
        }
        let c = Choice::parse("basura\nfondo=seda\noscurecido=7\nfps=59\n");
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
        let own = |dir: &Path| {
            let file = File::open(dir.join("propia.bucle")).unwrap();
            escena::Escena::open(Source::File(file)).unwrap()
        };
        let planes = own(&dir).still((40, 20), 0).unwrap();
        assert!(planes.as_ref()[..800].iter().all(|v| v.abs_diff(200) <= 2));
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
        assert!(engine::check(Source::File(File::open(&inside).unwrap())).is_ok());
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
        image::RgbImage::new(2000, 3900).save(&photo).unwrap();
        assert_eq!(import(&photo, &dir).unwrap(), What::Image);
        let file = File::open(dir.join("propia.bucle")).unwrap();
        let e = escena::Escena::open(Source::File(file)).unwrap();
        assert!(e.width * e.height > 3_000_000 && e.height > e.width);
        drop(e);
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
        let at = || STATE.with(|s| s.clock.get());
        let pixel = || STATE.with(|s| s.engine.borrow().as_ref().unwrap().first_byte());
        // El reloj de los pasos es el real.
        let pass = |ms| {
            std::thread::sleep(Duration::from_millis(ms));
            mock_elapsed_time(ms);
        };
        wake(&w, true);
        assert!(!running() && g.get_photo() == 0);
        mock(&w, good, 70, false);
        assert!(running() && g.get_photo() == FOLDER);
        assert_eq!((g.get_loops().row_count(), g.get_loop_index()), (1, 0));
        let first = pixel();
        pass(100);
        assert_eq!((at(), pixel()), (0., first));
        pass(110);
        assert!(at() > 0.09 && pixel() > first);
        // Sin foco: sin temporizador y con el último fotograma puesto.
        wake(&w, false);
        let still = (at(), pixel());
        assert!(!running() && g.get_photo() == FOLDER);
        pass(200);
        assert_eq!((at(), pixel()), still);
        // «Reducir movimiento», de DisCol y de Windows, en marcha.
        let dis = |on| prefs.set_reduce_motion(on);
        let win = |on| prefs.set_system_reduce_motion(on);
        for set in [&dis as &dyn Fn(bool), &win] {
            wake(&w, true);
            assert!(running());
            set(true);
            pass(100);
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
        // En la bandeja suelta la imagen; al volver sigue por donde iba.
        wake(&w, true);
        pass(100);
        pass(100);
        let seen = at();
        w.hide().unwrap();
        release(&w);
        wake(&w, true);
        assert!(!running() && STATE.with(|s| s.engine.borrow().is_none()));
        w.show().unwrap();
        wake(&w, true);
        assert!(running() && at() == seen && seen > 0.);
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
        pass(100);
        pass(110);
        assert!(!running() && g.get_photo() == 0);
        // Los incluidos y «Sin fondo», desde Ajustes.
        STATE.with(|s| {
            act(&w, s, "built", 3).unwrap();
            assert_eq!(g.get_photo(), 4);
            act(&w, s, "dim", 90).unwrap();
            assert_eq!(g.get_dim(), 90);
            act(&w, s, "fps", 30).unwrap();
            assert!(running() && g.get_fluency() == 30);
            act(&w, s, "fps", 31).unwrap();
            assert_eq!(s.engine.borrow().as_ref().unwrap().fps.get(), 30);
            act(&w, s, "loop", 99).unwrap();
            assert!(running());
            act(&w, s, "none", 0).unwrap();
            assert!(!running() && g.get_photo() == 0);
            s.choice.take();
        });
        fs::remove_dir_all(dir).unwrap();
    }
}
