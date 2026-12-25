//! El fondo de la ventana: un vídeo en bucle de los que trae la app o algo del
//! usuario. Aquí están la elección, cuándo se mueve y Ajustes › Fondos; cada
//! pieza vive en `animated_bg/`:
//!
//! - `catalog` lo incluido, `import` lo del usuario, `choice` lo elegido;
//! - `reel` y `bucle` abren cada formato, `player` lo mueve al ritmo de
//!   `rhythm` y `stage` lo compone Windows detrás de la interfaz;
//! - `veil` calcula cuánto velo piden los textos y `cover` si se ve algo.
//!
//! El vídeo no repinta la interfaz ni usa la gráfica en este proceso. Se para
//! con la ventana oculta, minimizada o tapada; en la bandeja no queda nada.

#[path = "animated_bg/bucle.rs"]
mod bucle;
#[path = "animated_bg/catalog.rs"]
mod catalog;
#[path = "animated_bg/choice.rs"]
mod choice;
#[path = "animated_bg/cover.rs"]
mod cover;
#[path = "animated_bg/import.rs"]
mod import;
#[path = "animated_bg/player.rs"]
mod player;
#[path = "animated_bg/preview.rs"]
mod preview;
#[path = "animated_bg/reel.rs"]
mod reel;
#[path = "animated_bg/rhythm.rs"]
mod rhythm;
#[path = "animated_bg/stage.rs"]
mod stage;
#[path = "animated_bg/veil.rs"]
mod veil;

use crate::{AppPrefs, AppWindow, Backdrop, Scene, Settings, Theme};
use choice::{Choice, What};
use i_slint_backend_winit::live;
use player::{Event, Order};
use preview::Preview;
use slint::winit_030::WinitWindowAccessor;
use slint::{
    Color, ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak,
};
use stage::{Look, Stage};
use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use windows::Win32::Foundation::HWND;

/// Intentos, cada 100 ms, de encontrar la ventana recién creada.
const RETRIES: u32 = 30;
/// Fotogramas de vista previa sin que nadie los pinte para darla por cerrada.
const UNSEEN: u32 = 10;
/// Lo que mide la copia que miran los cristales.
const COPY: (usize, usize) = (180, 112);

struct State {
    window: Weak<AppWindow>,
    choice: RefCell<Choice>,
    /// El fondo abierto y la ventana en la que está.
    stage: RefCell<Option<(Rc<Stage>, live::WindowId)>>,
    /// Cuenta las veces que se abre uno: los avisos de los anteriores, que
    /// llegan de otro hilo, no valen.
    turn: Cell<u32>,
    light: Cell<veil::Light>,
    retry: Timer,
    tries: Cell<u32>,
    listed: RefCell<Vec<String>>,
    preview: RefCell<Option<Preview>>,
    preview_timer: Timer,
    /// La tarjeta que tiene el puntero encima, aunque aún no se mueva.
    under: Cell<i32>,
    /// Fotogramas de la vista previa desde la última vez que se pintó.
    unseen: Cell<u32>,
    /// El tamaño de la ventana con el que Windows no dejó poner la interfaz
    /// encima (`Backdrop::refused`).
    refused: Cell<Option<slint::PhysicalSize>>,
    /// Los datos del usuario.
    dir: Option<PathBuf>,
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

fn state() -> Option<Rc<State>> {
    STATE.with_borrow(Clone::clone)
}

/// `%LOCALAPPDATA%\DiscordLigero`; nada en las pruebas.
fn data_dir() -> Option<PathBuf> {
    if crate::prefs::is_volatile() {
        return None;
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("DiscordLigero"))
}

fn rgb(c: Color) -> [u8; 3] {
    [c.red(), c.green(), c.blue()]
}

impl State {
    /// Lo que hace falta para que el fondo se vea y se mueva como toca.
    fn refresh(self: &Rc<Self>) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        // Oculta no hay nada que hacer: `hidden` ya lo soltó todo.
        if !w.window().is_visible() {
            return;
        }
        if self.choice.borrow().what == What::None || w.global::<Theme>().get_ultra() {
            return self.release();
        }
        // En las pruebas no manda el Windows de quien las pasa.
        if !cfg!(test) {
            w.global::<AppPrefs>()
                .set_system_reduce_motion(crate::system::reduce_motion());
        }
        let id = w.window().with_winit_window(|win| win.id());
        let open = self
            .stage
            .borrow()
            .as_ref()
            .map(|(stage, id)| (stage.clone(), *id));
        match open {
            Some((stage, at)) if Some(at) == id => {
                stage.player().order(self.order(&w));
                self.dress(&w, &stage);
            }
            _ if self.refused.get() == Some(w.window().size()) => {}
            _ => {
                self.release();
                if self.open(&w).is_err() {
                    self.release();
                }
            }
        }
    }

    /// Cómo se mueve ahora mismo.
    fn order(&self, w: &AppWindow) -> Order {
        let c = self.choice.borrow();
        let prefs = w.global::<AppPrefs>();
        let calm = prefs.get_reduce_motion() || prefs.get_system_reduce_motion() && !c.force;
        if calm || c.fps == 0 {
            return Order {
                fps: 0,
                first: true,
            };
        }
        if w.global::<Backdrop>().get_still() || w.global::<Theme>().get_low_power() {
            return Order {
                fps: 0,
                first: false,
            };
        }
        let saving = w.global::<crate::Resources>().get_saving();
        Order {
            fps: crate::modes::background_fps(c.fps, saving),
            first: false,
        }
    }

    fn open(self: &Rc<Self>, w: &AppWindow) -> io::Result<()> {
        let found = w.window().with_winit_window(|win| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match win.window_handle().ok()?.as_raw() {
                RawWindowHandle::Win32(h) => Some((HWND(h.hwnd.get() as _), win.id())),
                _ => None,
            }
        });
        let Some((owner, id)) = found.flatten() else {
            if self.tries.replace(self.tries.get() + 1) < RETRIES {
                let me = Rc::downgrade(self);
                self.retry.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(100),
                    move || {
                        if let Some(s) = me.upgrade() {
                            s.refresh();
                        }
                    },
                );
            }
            return Ok(());
        };
        self.tries.set(0);
        let turn = self.turn.get().wrapping_add(1);
        self.turn.set(turn);
        let c = self.choice.borrow();
        let known = match c.what {
            What::Built(i) => Some(catalog::all()[i].light),
            _ => None,
        };
        self.light.set(known.unwrap_or(veil::ANY_LIGHT));
        let weak = self.window.clone();
        let tell = move |event| {
            _ = weak.upgrade_in_event_loop(move |w| {
                if let Some(s) = state().filter(|s| s.turn.get() == turn) {
                    s.arrived(&w, event);
                }
            });
        };
        let source = c.source(self.dir.as_deref())?;
        let stage = Stage::open(owner, source, known.is_none(), tell)?;
        self.stage.replace(Some((Rc::new(stage), id)));
        Ok(())
    }

    /// Avisos del reproductor.
    fn arrived(self: &Rc<Self>, w: &AppWindow, event: Event) {
        let Some(stage) = self.stage.borrow().as_ref().map(|s| s.0.clone()) else {
            return;
        };
        match event {
            Event::Ready => {
                self.dress(w, &stage);
                w.global::<Backdrop>()
                    .set_photo(self.choice.borrow().photo());
                self.show(w, &stage);
                stage.player().order(self.order(w));
            }
            Event::Light(light) => {
                self.light.set(light);
                self.dress(w, &stage);
            }
            Event::Failed => self.release(),
        }
    }

    /// Cuánto se ve el fondo, qué parte, y lo opacos que son los paneles para
    /// que todos sus textos se lean.
    fn dress(&self, w: &AppWindow, stage: &Rc<Stage>) {
        let (t, g) = (w.global::<Theme>(), w.global::<Backdrop>());
        let c = self.choice.borrow();
        let size = w.window().size();
        let shown = stage.shown((size.width as usize, size.height as usize), c.framing);
        let range = self.light.get().behind(shown);
        // El peor de los colores que llevan texto encima.
        let need = [t.get_bg(), t.get_surface(), t.get_surface_2()]
            .map(|color| {
                let (text, muted) = (rgb(t.get_text()), rgb(t.get_text_muted()));
                veil::alpha(
                    veil::Panel {
                        color: rgb(color),
                        text,
                        muted,
                    },
                    range,
                    c.shade,
                )
            })
            .into_iter()
            .fold(0., f32::max);
        let (light, panel) = veil::split(need);
        // Lo que asoma por debajo: con el tema claro, el fondo se aclara.
        let base = if t.get_light() { 0xffffff } else { 0 };
        let old = live::Backdrop::base(&**stage);
        _ = stage.adjust(Look {
            light: light * c.light(),
            base,
            framing: c.framing,
            blur: c.blur,
        });
        if g.get_veil() != panel {
            g.set_veil(panel);
        }
        // Ese color se pinta con la ventana entera.
        if old != base && g.get_photo() != 0 {
            self.show(w, stage);
        }
    }

    /// La interfaz se pinta entera, con su transparencia, sobre el fondo.
    fn show(&self, w: &AppWindow, stage: &Rc<Stage>) {
        w.window()
            .with_winit_window(|win| live::set_backdrop(win, Some(stage.clone())));
        w.window().request_redraw();
    }

    /// Lo que se ve ahora detrás de la ventana, en pequeño.
    fn copy(&self) -> Option<Image> {
        let stage = self.stage.borrow();
        let rgb = stage.as_ref()?.0.copy(COPY).ok()?;
        let (w, h) = (COPY.0 as u32, COPY.1 as u32);
        Some(Image::from_rgb8(
            slint::SharedPixelBuffer::clone_from_slice(&rgb, w, h),
        ))
    }

    /// Suelta la imagen y el archivo. La elección se conserva.
    fn release(&self) {
        self.retry.stop();
        self.turn.set(self.turn.get().wrapping_add(1));
        let open = self.stage.take();
        let Some(w) = self.window.upgrade() else {
            return;
        };
        if open.is_some() {
            live::clear_backdrops();
            w.window().request_redraw();
        }
        let g = w.global::<Backdrop>();
        if g.get_photo() != 0 {
            g.set_photo(0);
        }
    }

    // --------------------------------------------------------- ajustes

    fn publish(&self) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let g = w.global::<Backdrop>();
        let c = self.choice.borrow();
        g.set_chosen(c.photo());
        g.set_strength(c.strength.into());
        g.set_shade(c.shade.into());
        g.set_rate(c.fps as i32);
        g.set_enlarge(c.framing.zoom.into());
        g.set_anchor_x(c.framing.x.into());
        g.set_anchor_y(c.framing.y.into());
        g.set_softness(c.blur.into());
        g.set_force_motion(c.force);
        let name = match &c.what {
            What::Folder(name) => Some(name.as_str()),
            _ => None,
        };
        let at = self
            .listed
            .borrow()
            .iter()
            .position(|n| Some(n.as_str()) == name);
        g.set_loop_index(at.map_or(-1, |i| i as i32));
        g.set_own(own(self.dir.as_deref()).is_some());
    }

    /// Cambia de fondo o cómo se ve. Si el nuevo no se puede leer, sigue el de
    /// antes.
    fn set(self: &Rc<Self>, next: Choice) -> io::Result<()> {
        self.put(next, false)
    }

    /// `again`: el archivo es otro, aunque la elección sea la misma.
    fn put(self: &Rc<Self>, next: Choice, again: bool) -> io::Result<()> {
        let dir = self.dir.as_deref();
        if next.what != What::None {
            next.source(dir)?.open()?;
        }
        if let Some(dir) = dir {
            next.save(dir)?;
        }
        let old = self.choice.replace(next);
        let other = again || self.choice.borrow().what != old.what;
        if other {
            self.refused.set(None);
            self.release();
        } else if let (Some(w), Some((stage, _))) = (self.window.upgrade(), &*self.stage.borrow()) {
            self.dress(&w, stage);
        }
        self.refresh();
        self.publish();
        if other && let Some(w) = self.window.upgrade() {
            // Renueva los colores que se sacan del fondo.
            let g = w.global::<Backdrop>();
            g.set_stamp(g.get_stamp().wrapping_add(1));
        }
        Ok(())
    }

    fn list(&self) {
        let (Some(w), Some(dir)) = (self.window.upgrade(), &self.dir) else {
            return;
        };
        let names = import::list(dir);
        let titles: Vec<SharedString> = names.iter().map(|n| import::title(n).into()).collect();
        w.global::<Backdrop>()
            .set_loops(ModelRc::new(VecModel::from(titles)));
        self.listed.replace(names);
        self.publish();
    }

    /// Las acciones de Ajustes › Fondos.
    fn act(self: &Rc<Self>, action: &str, n: i32) -> io::Result<()> {
        let mut next = self.choice.borrow().clone();
        let level = |max: i32| n.clamp(0, max) as u8;
        match (action, usize::try_from(n).unwrap_or(usize::MAX)) {
            ("none", _) => next.pick(What::None),
            ("built", i) if i < catalog::all().len() => next.pick(What::Built(i)),
            ("loop", i) => match self.listed.borrow().get(i) {
                Some(name) => next.pick(What::Folder(name.clone())),
                None => return Ok(()),
            },
            ("own", _) => match own(self.dir.as_deref()) {
                Some(what) => next.pick(what),
                None => return self.ask(),
            },
            ("pick", _) => return self.ask(),
            ("strength", _) => next.strength = level(2),
            ("shade", _) => next.shade = level(2),
            ("rate", 0 | 15 | 30) => next.fps = n as u32,
            ("zoom", _) => next.framing.zoom = n.clamp(100, 200) as u8,
            ("x", _) => next.framing.x = level(2),
            ("y", _) => next.framing.y = level(2),
            ("blur", 0 | 4 | 12) => next.blur = n as u8,
            ("force", _) => next.force = n == 1,
            ("list", _) => {
                self.list();
                return Ok(());
            }
            _ => return Ok(()),
        }
        self.set(next)
    }

    fn ask(&self) -> io::Result<()> {
        let Some(w) = self.window.upgrade() else {
            return Ok(());
        };
        let opened = crate::files::ask(
            &w,
            |dialog| {
                let kinds = [
                    "mp4", "m4v", "mov", "gif", "jpg", "jpeg", "png", "webp", "bucle",
                ];
                dialog
                    .add_filter(t!("Vídeos e imágenes"), &kinds)
                    .pick_file()
            },
            |_, source| {
                if let Some(s) = state() {
                    s.report(s.picked(source));
                }
            },
        );
        if opened {
            Ok(())
        } else {
            Err(io::ErrorKind::Other.into())
        }
    }

    /// El archivo elegido: un vídeo se convierte aparte y lo demás se pone ya.
    fn picked(self: &Rc<Self>, source: PathBuf) -> io::Result<()> {
        let (Some(dir), Some(w)) = (self.dir.clone(), self.window.upgrade()) else {
            return Ok(());
        };
        if import::is_video(&source) {
            let g = w.global::<Backdrop>();
            if g.get_importing() {
                return Ok(());
            }
            let (weak, before) = (self.window.clone(), self.choice.borrow().what.clone());
            std::thread::Builder::new()
                .name("importar-fondo".into())
                .spawn(move || {
                    let result = import::clip(&source, &dir);
                    _ = weak.upgrade_in_event_loop(move |w| {
                        w.global::<Backdrop>().set_importing(false);
                        let Some(s) = state() else { return };
                        let done = result.and_then(|name| s.converted(name, &before));
                        s.refresh();
                        s.report(done);
                    });
                })?;
            g.set_importing(true);
            return Ok(());
        }
        let what = crate::images::catch_decode(|| import::still(&source, &dir))
            .unwrap_or_else(|_| Err(bucle::bad()))?
            .map_or(What::Image, What::Folder);
        self.own_changed(what)?;
        self.list();
        Ok(())
    }

    /// El vídeo recién convertido ocupa su sitio y se pone, salvo que mientras
    /// tanto se eligiera otro fondo: entonces solo queda guardado.
    fn converted(self: &Rc<Self>, name: &str, before: &What) -> io::Result<()> {
        let dir = self.dir.as_deref().ok_or(io::ErrorKind::NotFound)?;
        let now = self.choice.borrow().what.clone();
        // Windows no cambia un archivo que alguien está viendo.
        self.rest();
        if now == What::Clip {
            self.release();
        }
        import::install(dir, name)?;
        if now == *before || now == What::Clip {
            self.own_changed(What::Clip)
        } else {
            self.publish();
            Ok(())
        }
    }

    /// El archivo del usuario es otro, aunque la elección sea la misma. Si algo
    /// falla, sigue el fondo de antes.
    fn own_changed(self: &Rc<Self>, what: What) -> io::Result<()> {
        let mut next = self.choice.borrow().clone();
        next.pick(what);
        self.put(next, true)
    }

    fn report(&self, done: io::Result<()>) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let s = w.global::<Settings>();
        s.set_error(done.is_err());
        s.set_status(match done {
            Ok(()) => "".into(),
            Err(_) => t!("No se pudo usar ese archivo. Vale un vídeo MP4 o MOV de hasta 512 MB, un GIF de hasta 1280 × 720 o una imagen de hasta 20 MB.").into(),
        });
    }

    // ------------------------------------------------------ vista previa

    /// La miniatura del fondo `photo`; la del usuario se saca de su archivo.
    fn thumb(&self, photo: i32) -> Image {
        match usize::try_from(photo - 1)
            .ok()
            .and_then(|i| catalog::all().get(i))
        {
            Some(art) => {
                std::fs::read(&art.thumb).map_or_else(|_| Image::default(), |j| preview::packed(&j))
            }
            None => self
                .sample(own(self.dir.as_deref()))
                .map_or_else(Image::default, |p| p.image()),
        }
    }

    /// El primer fotograma de algo del usuario.
    fn sample(&self, what: Option<What>) -> Option<Preview> {
        let source = Choice {
            what: what?,
            ..Choice::default()
        }
        .source(self.dir.as_deref())
        .ok()?;
        let mut p = Preview::open(&source).ok()?;
        p.step().ok()?;
        Some(p)
    }

    /// Para la vista previa y suelta su memoria.
    fn rest(&self) {
        self.preview_timer.stop();
        self.preview.take();
        self.under.set(0);
        if let Some(w) = self.window.upgrade() {
            w.global::<Backdrop>().set_playing(0);
        }
    }

    /// El puntero entra o sale de una tarjeta: solo se mueve la suya.
    fn hover(self: &Rc<Self>, photo: i32, inside: bool) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        if !inside && self.under.get() != photo {
            return;
        }
        self.rest();
        if !inside || calm(&w) {
            return;
        }
        let source = match usize::try_from(photo - 1)
            .ok()
            .and_then(|i| catalog::all().get(i))
        {
            Some(art) => Ok(reel::Source::File(art.video.clone())),
            None => own(self.dir.as_deref())
                .ok_or(io::ErrorKind::NotFound.into())
                .and_then(|what| {
                    Choice {
                        what,
                        ..Choice::default()
                    }
                    .source(self.dir.as_deref())
                }),
        };
        let Some(p) = source
            .and_then(|s| Preview::open(&s))
            .ok()
            .filter(Preview::moves)
        else {
            return;
        };
        self.preview.replace(Some(p));
        self.under.set(photo);
        self.unseen.set(0);
        let me = Rc::downgrade(self);
        let every = Duration::from_millis(1000 / preview::FPS);
        self.preview_timer
            .start(TimerMode::Repeated, every, move || {
                let Some((s, w)) = me
                    .upgrade()
                    .and_then(|s| Some((s.clone(), s.window.upgrade()?)))
                else {
                    return;
                };
                let g = w.global::<Backdrop>();
                let seen = s.unseen.replace(s.unseen.get() + 1) < UNSEEN;
                if seen
                    && !calm(&w)
                    && s.preview
                        .borrow_mut()
                        .as_mut()
                        .is_some_and(|p| p.step().is_ok())
                {
                    g.set_step(g.get_step().wrapping_add(1));
                    g.set_playing(photo);
                } else {
                    s.rest();
                }
            });
    }
}

/// Las vistas previas no se mueven con el movimiento reducido ni ahorrando.
fn calm(w: &AppWindow) -> bool {
    w.global::<Theme>().get_reduce_motion() || w.global::<Theme>().get_low_power()
}

/// Lo último que puso el usuario de su parte: su vídeo o su imagen.
fn own(dir: Option<&Path>) -> Option<What> {
    let time = |name: &str| {
        std::fs::metadata(dir?.join(name))
            .and_then(|m| m.modified())
            .ok()
    };
    let clip = time(import::VIDEO).max(time(import::CLIP));
    let image = time(import::IMAGE);
    match (clip, image) {
        (None, None) => None,
        _ if clip >= image => Some(What::Clip),
        _ => Some(What::Image),
    }
}

/// Engancha el fondo a la ventana principal (una vez, tras crearla).
pub fn connect(w: &AppWindow) {
    connect_with(w, data_dir());
}

fn connect_with(w: &AppWindow, dir: Option<PathBuf>) {
    let s = Rc::new(State {
        window: w.as_weak(),
        choice: RefCell::new(dir.as_deref().map(Choice::load).unwrap_or_default()),
        stage: RefCell::default(),
        turn: Cell::default(),
        light: Cell::new(veil::ANY_LIGHT),
        retry: Timer::default(),
        tries: Cell::default(),
        listed: RefCell::default(),
        preview: RefCell::default(),
        preview_timer: Timer::default(),
        under: Cell::default(),
        unseen: Cell::default(),
        refused: Cell::default(),
        dir,
    });
    STATE.replace(Some(s.clone()));
    let g = w.global::<Backdrop>();
    names(w);
    g.on_wake(|| {
        if let Some(s) = state() {
            s.refresh();
        }
    });
    g.on_wallpaper_action(|action, n| {
        let Some(s) = state() else { return };
        let done = s.act(&action, n);
        if action != "list" {
            s.report(done);
        }
    });
    g.on_thumb(|photo, _| state().map_or_else(Image::default, |s| s.thumb(photo)));
    g.on_preview(|| state().and_then(|s| s.copy()).unwrap_or_default());
    g.on_moving(|_| {
        let Some(s) = state() else {
            return Image::default();
        };
        s.unseen.set(0);
        s.preview
            .borrow()
            .as_ref()
            .map_or_else(Image::default, Preview::image)
    });
    g.on_hover(|photo, inside| {
        if let Some(s) = state() {
            s.hover(photo, inside);
        }
    });
    s.publish();
}

/// Los nombres de los de la galería.
pub fn names(w: &AppWindow) {
    let rows: Vec<Scene> = catalog::all()
        .iter()
        .map(|a| Scene {
            name: a.name.as_str().into(),
            pale: a.pale,
        })
        .collect();
    w.global::<Backdrop>()
        .set_scenes(ModelRc::new(VecModel::from(rows)));
}

/// En la bandeja y en el modo ultraligero no queda nada en memoria.
pub fn hidden() {
    if let Some(s) = state() {
        s.rest();
        s.release();
        s.refused.set(None);
    }
}

/// Windows no dejó poner la interfaz encima del fondo: se quita, y se intenta
/// otra vez cuando la ventana cambie de tamaño o se elija otro. Llega a mitad
/// de un dibujo; se hace al terminar.
fn refused() {
    Timer::single_shot(Duration::ZERO, || {
        if let Some(s) = state()
            && let Some(w) = s.window.upgrade()
        {
            s.refused.set(Some(w.window().size()));
            s.release();
        }
    });
}

/// Lo que hay detrás de la ventana cambia solo: una copia suya caduca.
pub fn moving() -> bool {
    state().is_some_and(|s| {
        let stage = s.stage.borrow();
        stage.as_ref().is_some_and(|(stage, _)| stage.moves())
            && s.window.upgrade().is_some_and(|w| s.order(&w).fps > 0)
    })
}

/// La ventana ganó o perdió el foco. El fondo se mueve igual sin él; al
/// volver se comprueba que sigue todo en su sitio.
pub fn set_focused(focused: bool) {
    if focused && let Some(s) = state() {
        s.refresh();
    }
}

/// El color que pide el fondo elegido, para el acento automático.
pub fn accent() -> Option<Color> {
    let s = state()?;
    let what = s.choice.borrow().what.clone();
    match what {
        What::None => None,
        What::Built(i) => {
            let [r, g, b] = catalog::all()[i].accent;
            Some(Color::from_rgb_u8(r, g, b))
        }
        what => s.sample(Some(what))?.accent(),
    }
}

/// El fondo incluido que está puesto, para compartir un tema.
pub fn shared() -> String {
    match state().map(|s| s.choice.borrow().what.clone()) {
        Some(What::Built(i)) => catalog::all()[i].id.clone(),
        _ => String::new(),
    }
}

/// La posición de un fondo incluido por su nombre interno; también valen los
/// de los temas compartidos con versiones anteriores.
pub fn find(id: &str) -> Option<usize> {
    match choice::renamed(id) {
        What::Built(i) => Some(i),
        _ => None,
    }
}

/// Solo app_mock: el id de uno incluido o la ruta de un vídeo o un `.bucle`.
#[allow(dead_code)]
pub fn mock(key: &str) {
    let Some(s) = state() else { return };
    let mut next = Choice::default();
    next.pick(find(key).map_or_else(|| What::Path(key.into()), What::Built));
    if let Err(e) = s.set(next) {
        eprintln!("fondo: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;
    use std::fs;

    pub fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("discol-fondos-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Sin ventana de Windows no hay vídeo, pero la elección, los topes y los
    /// ajustes funcionan igual.
    #[test]
    fn settings_choose_and_limit() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        connect(&w);
        w.show().unwrap();
        let g = w.global::<Backdrop>();
        let s = state().unwrap();
        assert_eq!((g.get_chosen(), g.get_photo()), (0, 0));
        assert_eq!(g.get_scenes().row_count(), catalog::all().len());
        let act = |a: &str, n| g.invoke_wallpaper_action(a.into(), n);
        act("built", 3);
        assert_eq!((g.get_chosen(), g.get_anchor_x(), g.get_stamp()), (4, 2, 1));
        act("built", 999);
        act("loop", 0);
        assert_eq!(g.get_chosen(), 4);
        for (name, n, now) in [("strength", 9, 2), ("strength", 0, 0), ("shade", 2, 2)] {
            act(name, n);
            assert_eq!(
                if name == "shade" {
                    g.get_shade()
                } else {
                    g.get_strength()
                },
                now
            );
        }
        for (n, now) in [(15, 15), (60, 15), (0, 0), (30, 30)] {
            act("rate", n);
            assert_eq!(g.get_rate(), now);
        }
        act("zoom", 900);
        act("x", 0);
        act("blur", 5);
        assert_eq!(
            (g.get_enlarge(), g.get_anchor_x(), g.get_softness()),
            (200, 0, 0)
        );
        // Cambiar cómo se ve no renueva los colores; otro fondo, sí.
        assert_eq!(g.get_stamp(), 1);
        assert!(accent().is_some());
        act("built", 0);
        assert_eq!(
            (g.get_stamp(), g.get_anchor_x(), g.get_enlarge()),
            (2, 2, 100)
        );
        assert_eq!(
            (shared().as_str(), find("agujero-negro"), find("medusas")),
            ("agujero-negro", Some(0), Some(0))
        );
        assert_eq!(find("no-existe"), None);
        act("none", 0);
        assert_eq!((g.get_chosen(), accent(), shared().as_str()), (0, None, ""));
        // Lo que no se puede leer no cambia nada.
        act("built", 1);
        let mut next = s.choice.borrow().clone();
        next.pick(What::Path("no-existe.mp4".into()));
        assert!(s.set(next).is_err());
        assert_eq!(g.get_chosen(), 2);
        STATE.take();
    }

    #[test]
    fn motion_follows_the_settings() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        connect(&w);
        let s = state().unwrap();
        let prefs = w.global::<AppPrefs>();
        let order = || s.order(&w);
        assert_eq!(
            order(),
            Order {
                fps: 30,
                first: false
            }
        );
        // «Reducir movimiento» enseña el primer fotograma. El de Windows solo
        // manda si el usuario quiere.
        prefs.set_system_reduce_motion(true);
        assert_eq!(order().fps, 30);
        s.choice.borrow_mut().force = false;
        assert_eq!(
            order(),
            Order {
                fps: 0,
                first: true
            }
        );
        prefs.set_system_reduce_motion(false);
        prefs.set_reduce_motion(true);
        s.choice.borrow_mut().force = true;
        assert_eq!(
            order(),
            Order {
                fps: 0,
                first: true
            }
        );
        prefs.set_reduce_motion(false);
        // Un perfil de ajustes lo deja donde esté.
        w.global::<Backdrop>().set_still(true);
        assert_eq!(
            order(),
            Order {
                fps: 0,
                first: false
            }
        );
        w.global::<Backdrop>().set_still(false);
        s.choice.borrow_mut().fps = 15;
        assert_eq!(order().fps, 15);
        STATE.take();
    }

    #[test]
    fn a_failed_change_keeps_the_wallpaper() {
        i_slint_backend_testing::init_no_event_loop();
        let dir = temp("cambio");
        let w = AppWindow::new().unwrap();
        connect_with(&w, Some(dir.clone()));
        let (s, g) = (state().unwrap(), w.global::<Backdrop>());
        g.invoke_wallpaper_action("built".into(), 3);
        import::save_image(&dir, image::RgbImage::new(4, 4)).unwrap();
        // No se puede guardar la elección: sigue la de antes.
        let ini = dir.join("ventana.ini");
        fs::remove_file(&ini).unwrap();
        fs::create_dir(&ini).unwrap();
        assert!(s.own_changed(What::Image).is_err());
        assert_eq!(s.choice.borrow().what, What::Built(3));
        assert_eq!((g.get_chosen(), g.get_stamp()), (4, 1));
        fs::remove_dir(&ini).unwrap();
        // La misma elección con otro archivo también es un cambio.
        for stamp in [2, 3] {
            s.own_changed(What::Image).unwrap();
            assert_eq!((g.get_chosen(), g.get_stamp()), (choice::OWN, stamp));
        }
        STATE.take();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_converted_video_does_not_undo_a_later_choice() {
        i_slint_backend_testing::init_no_event_loop();
        let dir = temp("convertido");
        let w = AppWindow::new().unwrap();
        connect_with(&w, Some(dir.clone()));
        let (s, g) = (state().unwrap(), w.global::<Backdrop>());
        let ready = |i: usize| fs::copy(&catalog::all()[i].video, dir.join("clip.tmp")).unwrap();
        g.invoke_wallpaper_action("built".into(), 3);
        ready(0);
        s.converted(import::VIDEO, &What::Built(3)).unwrap();
        assert_eq!(s.choice.borrow().what, What::Clip);
        // Sin nada convertido no cambia nada.
        assert!(s.converted(import::VIDEO, &What::Clip).is_err());
        assert_eq!(s.choice.borrow().what, What::Clip);
        g.invoke_wallpaper_action("built".into(), 5);
        ready(1);
        s.converted(import::VIDEO, &What::Clip).unwrap();
        assert_eq!((g.get_chosen(), g.get_own()), (6, true));
        let now = fs::read(dir.join(import::VIDEO)).unwrap();
        assert!(now == fs::read(&catalog::all()[1].video).unwrap());
        STATE.take();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_refused_window_waits_for_a_change() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        connect(&w);
        w.show().unwrap();
        let (s, g) = (state().unwrap(), w.global::<Backdrop>());
        g.invoke_wallpaper_action("built".into(), 3);
        assert!(s.tries.get() > 0 && !moving());
        g.set_photo(4);
        refused();
        i_slint_backend_testing::testing_backend::mock_elapsed_time(10);
        assert_eq!((g.get_photo(), g.get_chosen()), (0, 4));
        s.tries.set(0);
        s.refresh();
        assert_eq!(s.tries.get(), 0);
        g.invoke_wallpaper_action("built".into(), 2);
        assert!(s.tries.get() > 0);
        STATE.take();
    }

    #[test]
    fn previews_only_move_under_the_pointer() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        connect(&w);
        w.show().unwrap();
        let g = w.global::<Backdrop>();
        assert_eq!(g.invoke_thumb(1, 0).size().width, 320);
        assert_eq!(g.invoke_thumb(choice::OWN, 0).size().width, 0);
        g.invoke_hover(1, true);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(100);
        assert_eq!((g.get_playing(), g.invoke_moving(0).size().width), (1, 320));
        // Entrar en otra antes de que esta avise de que sale.
        g.invoke_hover(2, true);
        g.invoke_hover(1, false);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(100);
        assert_eq!(g.get_playing(), 2);
        g.invoke_hover(2, false);
        let s = state().unwrap();
        assert!(!s.preview_timer.running() && s.preview.borrow().is_none());
        assert_eq!((g.get_playing(), g.invoke_moving(0).size().width), (0, 0));
        // Entrar y salir antes del primer fotograma.
        g.invoke_hover(1, true);
        g.invoke_hover(1, false);
        assert!(!s.preview_timer.running() && s.preview.borrow().is_none());
        // Reducir el movimiento la para en marcha.
        g.invoke_hover(1, true);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(100);
        assert_eq!(g.get_playing(), 1);
        w.global::<Theme>().set_reduce_motion(true);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(100);
        assert!(!s.preview_timer.running() && g.get_playing() == 0);
        w.global::<Theme>().set_reduce_motion(false);
        // La página se cierra sin que el puntero salga: nadie la pinta ya.
        g.invoke_hover(1, true);
        for _ in 0..=UNSEEN {
            i_slint_backend_testing::testing_backend::mock_elapsed_time(100);
        }
        assert!(!s.preview_timer.running() && s.preview.borrow().is_none());
        w.global::<Theme>().set_ultra(true);
        g.invoke_hover(1, true);
        assert!(!s.preview_timer.running());
        STATE.take();
    }

    #[test]
    fn own_media_is_the_last_one() {
        let dir = temp("propio");
        assert_eq!(own(Some(&dir)), None);
        fs::write(dir.join(import::IMAGE), "x").unwrap();
        assert_eq!(own(Some(&dir)), Some(What::Image));
        std::thread::sleep(Duration::from_millis(30));
        fs::write(dir.join(import::CLIP), "x").unwrap();
        assert_eq!(own(Some(&dir)), Some(What::Clip));
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(own(None), None);
    }
}
