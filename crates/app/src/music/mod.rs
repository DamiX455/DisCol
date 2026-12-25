//! LilyMusic, el reproductor de DisCol. El sonido, las fuentes y la
//! biblioteca viven en `lily-engine.exe`, un proceso aparte que solo existe
//! mientras se usa la música; aquí están el trato con él y lo que se ve.
//!
//! Todo corre en el hilo de la interfaz: los avisos del motor llegan por el
//! bucle de eventos y las órdenes salen por una cola que no espera.

pub(crate) mod library;
mod palette;
mod prefs;
mod share;
mod stage;
mod verse_fx;
mod words;

use std::{
    cell::RefCell,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use dl_music::{
    client::{self, Client, Incoming, Pending, Restarts, Unsent},
    friends::{self, Mode},
    proto::{Answer, Cmd, Code, Event, Fault, Message, Repeat, Source, Status, Track},
};
use slint::{ComponentHandle, Timer, TimerMode, Weak};

use crate::{AppWindow, Lily, LilyMini, LilyPrefs, Theme};
use library::Library;
use prefs::{Prefs, Saved};
use stage::Stage;
use words::Words;
#[allow(unused_imports)] // los usa quien tiene el micrófono
pub(crate) use words::{on_mic, voice};

/// Con alguien hablando, la música baja hasta aquí.
const DUCK: f32 = 0.25;
/// Margen tras la última voz antes de volver a subir.
const HOLD: u64 = 700;
/// Parado este rato, el motor se cierra.
const REST: u64 = 5 * 60_000;
const NOTICE: u64 = 4_000;
/// Conectando más que esto, se avisa de que tarda.
const SLOW: u64 = 7_000;
/// Un salto mayor que esto entre lo que se calcula y lo que dice el motor es
/// que alguien adelantó la canción.
const JUMP: u64 = 2_000;
/// Con la velocidad cambiada, cada cuánto se corrige lo que ven los amigos.
const DRIFT: u64 = 5_000;
/// Cada cuánto se miran los plazos, solo mientras se espera algo.
const CHECK: u64 = 5_000;
/// Lo que puede tardar en dar señales un motor recién abierto.
const BOOT: Duration = Duration::from_secs(45);

type Wait = Box<dyn FnOnce(&mut Music, Result<Answer, Fault>)>;

/// Lo que se ve de `Lily.engine`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Off,
    Opening,
    Ready,
    /// No está el archivo junto a DisCol.
    Missing,
    /// Se cierra una y otra vez.
    Broken,
    /// Se cayó y volverá solo, a su hora: hasta entonces nadie abre otro.
    Recovering,
}

#[derive(Default)]
struct Timers {
    /// Todo el tiempo parado.
    rest: Timer,
    /// Tras la última voz.
    hold: Timer,
    notice: Timer,
    restart: Timer,
    /// Guardar la cola, sin hacerlo a cada cambio.
    save: Timer,
    /// Guardar los ajustes: un deslizador los cambia muchas veces seguidas.
    keep: Timer,
    verse: Timer,
    frame: Timer,
    peek: Timer,
    visit: Timer,
    /// Cuánto lleva conectando.
    slow: Timer,
    /// Los plazos de lo que se le pidió al motor.
    late: Timer,
}

/// Qué avisos del motor se están pidiendo: ritmo, bandas y memoria.
type Heard = (bool, bool, bool);

pub(crate) struct Music {
    w: Weak<AppWindow>,
    mini: Option<LilyMini>,
    prefs: Prefs,
    /// La app falsa: datos de muestra y ningún proceso.
    fake: bool,
    visible: bool,
    focused: bool,

    engine: Option<Client>,
    /// Cómo se abre; las pruebas ponen aquí uno sin proceso.
    launch: fn(u64) -> Result<Client, Phase>,
    /// Cuándo se abrió, y cuándo dijo algo por última vez.
    opened_at: Instant,
    heard_at: Instant,
    /// Cuenta los motores abiertos: los avisos de uno anterior se ignoran.
    epoch: u64,
    phase: Phase,
    restarts: Restarts,
    next: u64,
    waiting: Pending<Wait>,
    heard: Heard,
    /// Recién abierto y sin su cola todavía: aún no sabe qué sonaba.
    settling: bool,

    now: Option<Track>,
    playing: bool,
    status: Status,
    pos_ms: u64,
    dur_ms: u64,
    speed: f32,
    /// Cuándo llegó `pos_ms`.
    since: Instant,
    on_air: String,
    liked: bool,
    /// Hora Unix (ms) a la que habría empezado la canción.
    started: u64,
    /// Con el motor cerrado o recién abierto, por dónde seguir.
    resume_at: Option<u64>,
    queue: Vec<Track>,
    index: Option<usize>,
    /// Alguien habla en la llamada.
    low: bool,
    /// Tecla del pánico: ni suena ni se ve nada.
    panicked: bool,
    /// Sonaba, o iba a sonar, al pulsarla.
    hushed: bool,
    /// DisCol está bloqueado: suena, pero no se ve ni a Lily ni al mini.
    veiled: bool,
    pub(crate) mode: Mode,
    /// La cola propia, mientras se oye la de otra persona.
    stash: Option<Saved>,

    pages: Library,
    words: Words,
    stage: Stage,
    timers: Timers,
}

thread_local! {
    static MUSIC: RefCell<Option<Music>> = const { RefCell::new(None) };
}

/// Lo que se publica en la actividad; se lee desde el hilo de la red.
static ACT: Mutex<Option<serde_json::Value>> = Mutex::new(None);

pub fn listening() -> Option<serde_json::Value> {
    ACT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn publish(value: Option<serde_json::Value>) {
    let mut old = ACT.lock().unwrap_or_else(|e| e.into_inner());
    if *old != value {
        *old = value;
        drop(old);
        crate::activity::changed();
    }
}

/// Hace algo con la música, si está. Si ya hay alguien dentro (una orden que
/// acaba llamando a otra), espera a la vuelta siguiente del bucle.
pub(crate) fn with(f: impl FnOnce(&mut Music) + 'static) {
    let late = MUSIC.with(|slot| match slot.try_borrow_mut() {
        Ok(mut slot) => {
            if let Some(m) = slot.as_mut() {
                f(m);
            }
            None
        }
        Err(_) => Some(f),
    });
    if let Some(f) = late {
        Timer::single_shot(Duration::ZERO, move || with(f));
    }
}

/// Lee algo de la música ahora mismo; `None` si no está o está ocupada.
pub(crate) fn peek<R>(f: impl FnOnce(&Music) -> R) -> Option<R> {
    MUSIC.with(|slot| slot.try_borrow().ok()?.as_ref().map(f))
}

fn later(timer: &Timer, ms: u64, f: fn(&mut Music)) {
    timer.start(
        TimerMode::SingleShot,
        Duration::from_millis(ms),
        move || with(f),
    );
}

fn unix_ms() -> u64 {
    crate::net::now_unix_ms()
}

/// `lily-engine.exe`, siempre junto a DisCol.exe: nunca se busca en otro sitio.
fn engine_path() -> Option<PathBuf> {
    let path = std::env::current_exe()
        .ok()?
        .with_file_name("lily-engine.exe");
    path.is_file().then_some(path)
}

/// Abre el motor número `epoch`, o dice por qué no se puede.
fn launch(epoch: u64) -> Result<Client, Phase> {
    let exe = engine_path().ok_or(Phase::Missing)?;
    // Las pruebas con el motor de verdad lo abren mudo.
    let args = if cfg!(feature = "mock") {
        std::env::var("DL_LILY_ARGS").unwrap_or_default()
    } else {
        String::new()
    };
    let args: Vec<&str> = args.split_whitespace().collect();
    Client::start(&exe, &args, move |incoming| {
        let _ = slint::invoke_from_event_loop(move || arrive(epoch, incoming));
    })
    .map_err(|e| {
        eprintln!("lily: no se pudo abrir el motor: {e}");
        Phase::Broken
    })
}

/// Lo que cuenta un fallo, en el idioma de la app.
fn explain(fault: &Fault) -> String {
    if fault.message.is_empty() {
        return String::new();
    }
    let what = match fault.code {
        Code::Network => t!("Sin conexión con el servicio."),
        Code::Timeout => t!("El servicio tardó demasiado."),
        Code::RateLimited => t!("El servicio pide esperar un momento."),
        Code::NotFound => t!("No se encontró."),
        Code::Unsupported => t!("Ese formato no se puede reproducir."),
        Code::Invalid => t!("Datos no válidos."),
        Code::Disabled => t!("Esa fuente está desactivada."),
        Code::Disk => t!("No se pudo leer o guardar en el disco."),
        Code::Audio => t!("No hay salida de sonido."),
        Code::Internal => t!("Algo falló en el motor."),
    };
    match fault.source {
        Some(source) => format!("{}: {what}", source_name(source)),
        None => what.to_owned(),
    }
}

pub(crate) fn source_name(source: Source) -> &'static str {
    match source {
        Source::Audius => "Audius",
        Source::Jamendo => "Jamendo",
        Source::Archive => "Internet Archive",
        Source::Radio => t!("Radios"),
        Source::Local => t!("Tu música"),
        Source::Ccmixter => "ccMixter",
        Source::Commons => t!("Wikimedia Commons"),
        Source::Funkwhale => t!("Funkwhale"),
        Source::Preview => t!("Apple Music"),
    }
}

/// Aviso del motor número `epoch`.
fn arrive(epoch: u64, incoming: Incoming) {
    with(move |m| {
        if m.epoch != epoch {
            return;
        }
        match incoming {
            Incoming::Message(message) => m.receive(*message),
            Incoming::Closed => m.fell(),
        }
    });
}

// ------------------------------------------------------------- lo de fuera

/// Une los globales de la ventana nueva. No abre el motor.
pub fn bind(w: &AppWindow) {
    let fake = crate::prefs::is_volatile();
    let mut m = Music::new(w.as_weak(), fake);
    m.restore();
    m.fill();
    MUSIC.with(|slot| *slot.borrow_mut() = Some(m));
    connect(&w.global::<Lily>(), false);
    let g = w.global::<LilyPrefs>();
    g.on_toggle(|key| {
        with(move |m| {
            if !m.now_pref(&key) {
                m.toggle_pref(&key);
            }
        });
    });
    g.on_set(|name, n, text| {
        let text = text.chars().take(200).collect::<String>();
        with(move |m| m.set_pref(&name, n, &text));
    });
    // Con la ventana ya en pantalla: la visita y el mini reproductor.
    Timer::single_shot(Duration::from_millis(1_200), || with(Music::settle_in));
}

/// Las órdenes de un `Lily`: el de la ventana o el del mini reproductor.
fn connect(g: &Lily<'_>, mini: bool) {
    g.on_command(move |name| {
        with(move |m| m.command(&name, mini));
    });
    g.on_seek(|part| with(move |m| m.seek_part(part)));
    g.on_size_lily(move |dots| with(move |m| m.resize_lily(dots, mini)));
    g.on_poke(|| with(Music::poke));
    if mini {
        return;
    }
    g.on_act(|name, n, text| {
        // Al editor se le puede pegar una letra entera.
        let most = if name == "draft-read" { 60_000 } else { 2_000 };
        let text = text.chars().take(most).collect::<String>();
        with(move |m| {
            if !m.now_act(&name, n, &text) {
                m.act(&name, n, &text);
            }
        });
    });
    g.on_song(|list, i, action| {
        let i = usize::try_from(i).unwrap_or(usize::MAX);
        with(move |m| m.song(&list, i, &action));
    });
    g.on_need_art(|list, i| {
        let i = usize::try_from(i).unwrap_or(usize::MAX);
        with(move |m| m.need_art(&list, i));
    });
    g.on_move_queue(|from, to| {
        with(move |m| {
            if let (Ok(from), Ok(to)) = (u32::try_from(from), u32::try_from(to)) {
                m.order(Cmd::QueueMove { from, to });
            }
        });
    });
}

/// El atajo del buscador flotante: lo abre o lo cierra.
pub fn find_window() {
    with(Music::toggle_finder);
}

/// Se cierra la sesión o la app: guarda la cola y despide al motor.
pub fn shutdown() {
    if let Some(mut m) = MUSIC.with(|slot| slot.try_borrow_mut().ok()?.take()) {
        m.close_finder();
        m.save_queue();
        m.prefs.save();
        if let Some(mini) = &m.mini {
            let _ = mini.hide();
        }
    }
    publish(None);
}

/// Alguien habla en nuestra llamada: la música baja mientras tanto.
pub fn duck(on: bool) {
    with(move |m| {
        if on {
            m.timers.hold.stop();
            m.lower(true);
        } else if m.low && !m.timers.hold.running() {
            later(&m.timers.hold, HOLD, |m| m.lower(false));
        }
    });
}

/// La ventana principal va a la bandeja (`None`) o vuelve.
pub fn window(hwnd: Option<isize>) {
    with(move |m| m.set_visible(hwnd.is_some()));
}

pub fn focus(focused: bool) {
    with(move |m| {
        m.focused = focused;
        m.look();
        m.wake_lily();
    });
}

/// El ratón se movió sobre la ventana, en unidades de Slint.
pub fn cursor(x: f32, y: f32) {
    with(move |m| m.gaze(x, y));
}

/// Cambiaron los colores de la ventana.
pub fn recolor() {
    with(|m| {
        m.recolor_mini();
        m.wake_lily();
    });
}

/// La tecla del pánico: ni suena ni se ve nada hasta volver.
pub fn panic(on: bool) {
    with(move |m| m.hide_all(on));
}

/// La pantalla de bloqueo tapa a Lily y al mini; la canción sigue.
pub fn veil(on: bool) {
    with(move |m| {
        m.veiled = on;
        if on {
            m.close_mini();
            m.close_finder();
        } else {
            m.open_mini();
        }
        m.look();
        m.listen();
        m.verse(true);
        m.wake_lily();
    });
}

/// La app falsa enseña una pantalla con datos inventados.
#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn demo(_: &AppWindow, mode: &str) {
    let mode = mode.to_owned();
    with(move |m| m.demo(&mode));
}

/// ¿Está el motor? No abre nada.
pub fn available() -> bool {
    engine_path().is_some()
}

// ------------------------------------------------------------------- motor

impl Music {
    fn new(w: Weak<AppWindow>, fake: bool) -> Self {
        let prefs = Prefs::load();
        let now = Instant::now();
        Self {
            w,
            mini: None,
            fake,
            visible: true,
            focused: true,
            engine: None,
            launch,
            opened_at: now,
            heard_at: now,
            epoch: 0,
            phase: Phase::Off,
            restarts: Restarts::default(),
            next: 0,
            waiting: Pending::default(),
            heard: (false, false, false),
            settling: false,
            now: None,
            playing: false,
            status: Status::Stopped,
            pos_ms: 0,
            dur_ms: 0,
            speed: f32::from(prefs.speed) / 100.,
            since: now,
            on_air: String::new(),
            liked: false,
            started: 0,
            resume_at: None,
            queue: Vec::new(),
            index: None,
            low: false,
            panicked: false,
            hushed: false,
            veiled: false,
            mode: Mode::Listen,
            stash: None,
            pages: Library::default(),
            words: Words::default(),
            stage: Stage::new(),
            timers: Timers::default(),
            prefs,
        }
    }

    /// Pide algo al motor, que se abre si hace falta. `then` se llama
    /// siempre: con la respuesta, o con un fallo si el motor no está.
    /// Devuelve el número de la orden; 0 si no salió.
    fn ask(
        &mut self,
        cmd: Cmd,
        then: impl FnOnce(&mut Self, Result<Answer, Fault>) + 'static,
    ) -> u64 {
        if !self.ensure() {
            // Sin mensaje: la propia ventana ya dice qué pasa con el motor.
            then(self, Err(Fault::new(Code::Internal, "")));
            return 0;
        }
        self.next += 1;
        let id = self.next;
        let patience = client::patience(&cmd);
        let sent = match &self.engine {
            Some(engine) if !self.waiting.is_full() => engine.send(id, cmd),
            _ => Err(Unsent::Stuck),
        };
        if let Err(why) = sent {
            let code = match why {
                Unsent::TooLong => Code::Invalid,
                Unsent::Stuck => Code::Timeout,
            };
            then(self, Err(Fault::new(code, "orden")));
            return 0;
        }
        self.waiting
            .add(id, patience, Instant::now(), Box::new(then));
        self.watch_late();
        id
    }

    /// Mientras se espere algo, se miran los plazos de vez en cuando.
    fn watch_late(&self) {
        let waits = !self.waiting.is_empty() || self.phase == Phase::Opening;
        if self.engine.is_some() && waits && !self.timers.late.running() {
            later(&self.timers.late, CHECK, |m| m.overdue(Instant::now()));
        }
    }

    /// Lo que ya no va a llegar se da por fallido. Si el motor no ha dicho ni
    /// una palabra desde que se le pidió, está atascado: se abre otro.
    fn overdue(&mut self, now: Instant) {
        self.timers.late.stop();
        if self.engine.is_none() {
            return;
        }
        let late = self.waiting.late(now);
        let mute = self.phase == Phase::Opening && now.duration_since(self.opened_at) > BOOT;
        let stuck = mute || late.iter().any(|(sent, _)| self.heard_at < *sent);
        for (_, then) in late {
            then(self, Err(Fault::new(Code::Timeout, "plazo")));
        }
        if stuck {
            self.fell();
        }
        self.watch_late();
    }

    fn receive(&mut self, message: Message) {
        self.heard_at = Instant::now();
        match message {
            Message::Reply(reply) => {
                if let Some(then) = self.waiting.take(reply.id) {
                    then(self, reply.into_result());
                }
            }
            Message::Event(event) => self.hear(event),
        }
    }

    /// Una orden de la que solo interesa si falla.
    fn order(&mut self, cmd: Cmd) {
        self.ask(cmd, |m, answer| {
            if let Err(fault) = answer {
                m.complain(&fault);
            }
        });
    }

    /// Un ajuste: si el motor no está, ya se lo contará [`Self::brief`].
    fn tell(&mut self, cmd: Cmd) {
        if let Some(engine) = &self.engine {
            self.next += 1;
            // Si no cabe es que está atascado; al abrir otro se le cuenta todo.
            let _ = engine.send(self.next, cmd);
        }
    }

    fn ensure(&mut self) -> bool {
        if self.engine.is_some() {
            return true;
        }
        if self.fake || matches!(self.phase, Phase::Broken | Phase::Recovering) {
            return false;
        }
        self.epoch += 1;
        match (self.launch)(self.epoch) {
            Ok(client) => self.engine = Some(client),
            Err(phase) => {
                self.set_phase(phase);
                return false;
            }
        }
        self.opened_at = Instant::now();
        self.heard_at = self.opened_at;
        self.set_phase(Phase::Opening);
        self.brief();
        self.rest();
        self.watch_late();
        true
    }

    /// Le cuenta al motor nuevo todos los ajustes y la cola.
    fn brief(&mut self) {
        let p = self.prefs.clone();
        self.tell(Cmd::Config {
            sources: Some(p.sources()),
            jamendo_client_id: prefs::jamendo(),
            history: Some(p.history),
        });
        self.tell(self.catalog_config());
        self.send_volume();
        self.tell(Cmd::Eq { bands: p.eq });
        self.send_effect();
        self.tell(Cmd::Crossfade {
            ms: u32::from(p.crossfade) * 1000,
        });
        self.tell(Cmd::Normalize { on: p.normalize });
        if p.device.is_some() {
            self.tell(Cmd::Output { device: p.device });
        }
        self.tell(Cmd::Repeat {
            mode: repeat_mode(p.repeat),
        });
        self.tell(Cmd::Shuffle { on: p.shuffle });
        self.heard = (false, false, false);
        self.listen();
        if !self.queue.is_empty() {
            self.settling = true;
            let cmd = Cmd::Queue {
                tracks: self.queue.clone(),
                index: self.index.unwrap_or(0) as u32,
                play: false,
            };
            self.ask(cmd, |m, _| m.settling = false);
        }
    }

    fn send_volume(&mut self) {
        let part = if self.low && self.prefs.duck {
            DUCK
        } else {
            1.
        };
        self.tell(Cmd::Volume {
            value: f32::from(self.prefs.volume) / 100. * part,
        });
    }

    fn send_effect(&mut self) {
        let p = &self.prefs;
        let speed = if self.stash.is_some() { 100 } else { p.speed };
        let cmd = Cmd::Effect {
            speed: f32::from(speed) / 100.,
            reverb: f32::from(p.reverb) / 100.,
            bass: f32::from(p.bass) / 100.,
        };
        self.tell(cmd);
    }

    fn lower(&mut self, on: bool) {
        if self.low != on {
            self.low = on;
            if self.prefs.duck {
                self.send_volume();
            }
        }
    }

    /// Pide solo los avisos que alguien está viendo.
    fn listen(&mut self) {
        let lily = self.lily_seen() && self.prefs.dances && !self.calm();
        let bars = self.on_screen() && !self.calm() && self.in_view();
        let ram = self.visible && self.prefs_tab() == Some(0);
        let want = (lily && self.playing, bars && self.playing, ram);
        if self.engine.is_some() && want != self.heard {
            self.heard = want;
            self.tell(Cmd::Subscribe {
                beat: want.0,
                bands: want.1,
                ram: want.2,
            });
        }
    }

    fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        self.main(|g| {
            g.set_engine(match phase {
                Phase::Off | Phase::Recovering => 0,
                Phase::Opening => 1,
                Phase::Ready => 2,
                Phase::Missing => 3,
                Phase::Broken => 4,
            });
        });
    }

    /// El motor se cerró sin que se le pidiera.
    fn fell(&mut self) {
        if self.engine.take().is_none() {
            return;
        }
        // Si solo estaba atascado, lo que aún diga ya no cuenta.
        self.epoch += 1;
        // Antes de avisar a nadie: lo que se cancela no puede abrir otro.
        self.set_phase(Phase::Recovering);
        let was_playing = self.playing || self.status == Status::Loading;
        if self.now.is_some() && self.resume_at.is_none() {
            self.resume_at = Some(self.position());
        }
        self.settling = false;
        self.quiet();
        self.cancel();
        let Some(wait) = self.restarts.fell(Instant::now()) else {
            self.set_phase(Phase::Broken);
            self.say(t!("El motor de música se cierra una y otra vez."));
            return;
        };
        if !was_playing || self.silent() {
            // Se volverá a abrir cuando haga falta, o al volver del pánico.
            self.hushed |= was_playing;
            return self.set_phase(Phase::Off);
        }
        // Dos caídas seguidas con la misma canción: la culpa es de ella.
        if self.restarts.recent() > 1
            && let Some(i) = self.index
        {
            let next = (i + 1) % self.queue.len().max(1);
            if next == i || self.queue.len() < 2 {
                return self.set_phase(Phase::Off);
            }
            self.index = Some(next);
            self.now = self.queue.get(next).cloned();
            self.resume_at = Some(0);
            self.new_song();
        }
        self.say(t!("El motor de música se cerró. Vuelve en un momento."));
        let wait = wait.as_millis() as u64;
        later(&self.timers.restart, wait, |m| m.play());
    }

    /// Lo pedido a un motor que ya no está.
    fn cancel(&mut self) {
        for then in self.waiting.drain() {
            then(self, Err(Fault::new(Code::Internal, "")));
        }
    }

    /// Se va a poner algo: no hay que esperar más al que se cayó.
    fn recovered(&mut self) {
        if self.phase == Phase::Recovering {
            self.timers.restart.stop();
            self.set_phase(Phase::Off);
        }
    }

    /// La tecla del pánico está puesta: aquí no puede sonar nada.
    pub(crate) fn silent(&self) -> bool {
        self.panicked || crate::guard::hidden()
    }

    fn hide_all(&mut self, on: bool) {
        self.panicked = on;
        if on {
            // Tampoco vuelve la que estaba esperando al motor caído.
            self.hushed =
                self.playing || self.status == Status::Loading || self.timers.restart.running();
            self.timers.restart.stop();
            if self.hushed && self.engine.is_some() {
                self.order(Cmd::Pause);
            }
            self.close_mini();
            self.close_finder();
        } else {
            if std::mem::take(&mut self.hushed) {
                self.play();
            }
            self.open_mini();
        }
        // Mira si alguien la ve, y quita la letra del escritorio.
        self.verse(true);
    }

    /// Nadie escucha: cierra el motor pasado un rato.
    fn rest(&mut self) {
        let busy = self.playing || self.status == Status::Loading;
        if self.engine.is_none() || busy || !self.prefs.idle {
            self.timers.rest.stop();
        } else if !self.timers.rest.running() {
            later(&self.timers.rest, REST, Self::sleep);
        }
    }

    fn sleep(&mut self) {
        // Importar o leer una carpeta puede tardar más que eso.
        if self.playing || !self.waiting.is_empty() {
            return self.rest();
        }
        self.close_engine();
    }

    fn close_engine(&mut self) {
        if self.now.is_some() && self.resume_at.is_none() {
            self.resume_at = Some(self.position());
        }
        self.save_queue();
        // Los avisos que quedaran en camino ya no cuentan.
        self.epoch += 1;
        self.engine = None;
        self.set_phase(Phase::Recovering);
        self.settling = false;
        self.timers.rest.stop();
        self.timers.restart.stop();
        self.quiet();
        self.cancel();
        self.set_phase(Phase::Off);
    }

    fn quiet(&mut self) {
        self.playing = false;
        self.status = Status::Stopped;
        if let Some(at) = self.resume_at {
            self.pos_ms = at;
        }
        self.since = Instant::now();
        self.waits();
        self.show();
        self.changed();
    }
}

fn repeat_mode(n: u8) -> Repeat {
    match n {
        1 => Repeat::All,
        2 => Repeat::One,
        _ => Repeat::Off,
    }
}

// ----------------------------------------------------------------- sonando

impl Music {
    fn hear(&mut self, event: Event) {
        match event {
            Event::Ready { .. } => {
                self.set_phase(Phase::Ready);
                self.awake();
            }
            Event::State {
                track,
                pos_ms,
                dur_ms,
                playing,
                status,
                speed,
                now,
            } => self.state(track, (pos_ms, dur_ms), playing, status, speed, now),
            Event::Beat { bpm, phase, energy } => self.beat(bpm, phase, energy),
            Event::Bands { bands } => self.bands(&bands),
            Event::Queue(queue) => {
                self.queue_changed(queue);
                self.wake_lily();
            }
            Event::Results {
                search,
                tracks,
                found,
                ..
            } => match found {
                Some(found) => self.some_found(search, *found),
                None => self.some_results(search, tracks),
            },
            Event::Progress { order, done, total } => {
                self.waiting.renew(order, Instant::now());
                self.progress(order, done, total);
            }
            Event::Error { fault, track } => {
                let mut text = explain(&fault);
                // Adivinando, el título sería la respuesta.
                let title = track.filter(|_| !self.veiled()).map(|t| t.title);
                if let Some(title) = title.filter(|t| !t.is_empty()) {
                    text = format!("{title}: {text}");
                }
                self.say(&text);
            }
            Event::Ram { private_kb } => {
                let mb = f64::from(private_kb) / 1024.;
                let text = tf!("El motor usa {} MB ahora.", format!("{mb:.1}"));
                self.prefs_ui(|g| g.set_ram(text.into()));
            }
            Event::Contact { host } => self.contact(&host),
            Event::Unknown => {}
        }
    }

    fn state(
        &mut self,
        track: Option<Track>,
        (pos_ms, dur_ms): (u64, u64),
        playing: bool,
        status: Status,
        speed: f32,
        on_air: String,
    ) {
        let track = track.and_then(Track::clean);
        let idle = !playing && status != Status::Loading;
        // Un motor recién abierto no sabe aún lo que se estaba oyendo.
        if self.settling && (track.is_none() || idle) {
            return;
        }
        let same = match (&self.now, &track) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        if same && idle && self.resume_at.is_some() {
            // Sigue esperando donde se dejó.
            return;
        }
        let expected = self.position();
        let was_playing = self.playing;
        if !idle {
            self.resume_at = None;
        }
        self.playing = playing;
        self.status = status;
        self.pos_ms = pos_ms;
        self.dur_ms = dur_ms;
        self.speed = if speed.is_finite() { speed } else { 1. };
        self.since = Instant::now();
        self.on_air = dl_music::proto::plain(&on_air, 120);
        if !same {
            self.now = track;
            self.new_song();
        }
        // A otra velocidad, la hora de inicio se va quedando vieja.
        let begun = unix_ms().saturating_sub(pos_ms);
        let drifted = self.speed != 1. && begun.abs_diff(self.started) > DRIFT;
        let jumped = expected.abs_diff(pos_ms) > JUMP || (same && playing && drifted);
        if !same || (playing && !was_playing) || (playing && jumped) {
            self.started = begun;
        }
        self.waits();
        self.show();
        if !same || was_playing != playing || jumped {
            self.changed();
        }
    }

    /// Abrir una canción tarda de uno a diez segundos según la fuente. Si se
    /// alarga, se dice.
    fn waits(&self) {
        let waiting = self.status == Status::Loading;
        if !waiting {
            self.timers.slow.stop();
            self.both(|g| g.set_slow(false));
        } else if !self.timers.slow.running() && !self.lily(false, |g| g.get_slow()) {
            later(&self.timers.slow, SLOW, |m| m.both(|g| g.set_slow(true)));
        }
    }

    /// Dónde va la canción ahora mismo.
    pub(crate) fn position(&self) -> u64 {
        dl_music::position(
            self.pos_ms,
            self.dur_ms,
            self.playing,
            self.speed,
            self.since.elapsed().as_millis() as u64,
        )
    }

    /// Sonando, en pausa o parada: lo que depende de ello.
    fn changed(&mut self) {
        let act = self
            .now
            .as_ref()
            .filter(|_| self.playing)
            .map(|track| friends::activity(track, self.mode, self.started));
        publish(act);
        if !self.playing {
            self.save_soon();
        }
        self.rest();
        self.listen();
        self.verse(true);
        self.wake_lily();
        self.mark_current();
    }

    fn new_song(&mut self) {
        self.liked = false;
        self.stage.new_song();
        self.words_reset();
        self.dress();
        self.cover();
        self.mark_current();
        if let Some(track) = self.now.clone()
            && self.engine.is_some()
        {
            let asked = track.clone();
            let tracks = vec![track];
            self.ask(Cmd::IsFavorite { tracks }, move |m, answer| {
                if let Ok(Answer::Flags { flags }) = answer
                    && m.now.as_ref().is_some_and(|now| now.same(&asked))
                {
                    m.liked = flags.first() == Some(&true);
                    m.show();
                }
            });
            self.peek_out();
            self.recent_soon();
            library::social(library::Social::Song);
        }
    }

    /// Lo que se ve de la canción, en la ventana y en el mini reproductor.
    fn show(&self) {
        let track = self.now.as_ref();
        let veiled = self.veiled();
        let text = |f: fn(&Track) -> &str| {
            track
                .filter(|_| !veiled)
                .map(f)
                .unwrap_or_default()
                .to_owned()
        };
        let title = match track {
            Some(_) if veiled => t!("Adivina la canción").to_owned(),
            Some(t) if t.title.is_empty() => t!("Canción sin título").to_owned(),
            _ => text(|t| &t.title),
        };
        let artist = text(|t| &t.artist);
        let at = self.position();
        let live = track.is_some_and(|t| t.source == Source::Radio);
        let part = if self.dur_ms > 0 && !live {
            at as f32 / self.dur_ms as f32
        } else {
            0.
        };
        let source = track.map_or("", |t| source_name(t.source));
        let elapsed = dl_music::clock(at);
        let total = dl_music::clock(self.dur_ms);
        self.both(|g| {
            g.set_active(track.is_some());
            g.set_playing(self.playing);
            g.set_loading(self.status == Status::Loading);
            g.set_source(if veiled { "" } else { source }.into());
            g.set_live(live);
            g.set_on_air(if veiled { "" } else { &self.on_air }.into());
            g.set_title(title.as_str().into());
            g.set_artist(artist.as_str().into());
            g.set_progress(part);
            g.set_elapsed(elapsed.as_str().into());
            g.set_total(total.as_str().into());
            g.set_length_ms(self.dur_ms.min(i32::MAX as u64) as i32);
            g.set_liked(self.liked);
        });
        self.main(|g| {
            g.set_album(text(|t| &t.album).into());
            g.set_genre(text(|t| &t.genre).into());
            g.set_online(!veiled && track.is_some_and(friends::online));
            g.set_shuffle(self.prefs.shuffle);
            g.set_repeat(i32::from(self.prefs.repeat));
            g.set_volume(f32::from(self.prefs.volume));
            g.set_speed(self.speed);
        });
    }

    fn command(&mut self, name: &str, mini: bool) {
        match name {
            "toggle" if self.playing || self.status == Status::Loading => {
                self.resume_at = None;
                self.order(Cmd::Pause);
            }
            "toggle" => self.play(),
            "next" => self.step(Cmd::Next),
            "previous" => self.step(Cmd::Prev),
            "shuffle" => {
                self.prefs.shuffle = !self.prefs.shuffle;
                self.keep();
                let on = self.prefs.shuffle;
                self.tell(Cmd::Shuffle { on });
                self.show();
            }
            "repeat" => {
                self.prefs.repeat = (self.prefs.repeat + 1) % 3;
                self.keep();
                let mode = repeat_mode(self.prefs.repeat);
                self.tell(Cmd::Repeat { mode });
                self.show();
            }
            "like" => {
                if let Some(track) = self.now.clone() {
                    self.like(track, !self.liked);
                }
            }
            "open" if mini => {
                Timer::single_shot(Duration::ZERO, crate::ui::show_main);
                self.main(|g| {
                    g.set_opened(true);
                    g.set_page(6);
                });
                self.opened();
            }
            "open" => self.opened(),
            "close" => self.closed(),
            "mini" => {
                self.prefs.mini = !self.prefs.mini && !mini;
                self.keep();
                if self.prefs.mini {
                    self.open_mini();
                } else {
                    self.close_mini();
                }
            }
            "settings" => {
                if let Some(w) = self.w.upgrade() {
                    let s = w.global::<crate::Settings>();
                    s.set_shown(true);
                    // «go» avisa a otros módulos: fuera de aquí dentro.
                    Timer::single_shot(Duration::ZERO, move || {
                        w.global::<crate::Settings>().invoke_go(20);
                    });
                }
            }
            "retry" => {
                self.restarts.forget();
                self.set_phase(Phase::Off);
                self.opened();
            }
            _ => {}
        }
    }

    /// Reproducir lo que hay, donde se dejó.
    pub(crate) fn play(&mut self) {
        if self.silent() {
            return;
        }
        self.recovered();
        match (self.resume_at, self.now.clone()) {
            (Some(at_ms), Some(track)) => self.begin(Cmd::Play { track, at_ms }, None),
            (_, Some(_)) => self.order(Cmd::Resume),
            _ => {
                // Nada puesto: a elegir algo.
                self.main(|g| g.set_opened(true));
                self.opened();
            }
        }
    }

    /// Una orden que acaba sonando: desde el clic se ve qué canción se está
    /// abriendo, aunque el motor tarde en decirlo.
    fn begin(&mut self, cmd: Cmd, track: Option<Track>) {
        if self.silent() {
            return;
        }
        self.recovered();
        if !self.ensure() {
            // La ventana ya dice qué pasa con el motor. La canción se queda
            // esperando donde estaba.
            return;
        }
        self.resume_at = None;
        if !self.playing {
            self.status = Status::Loading;
            let new = |t: &Track| !self.now.as_ref().is_some_and(|now| now.same(t));
            if let Some(track) = track.filter(new) {
                self.pos_ms = 0;
                self.dur_ms = track.dur_ms;
                self.on_air.clear();
                self.now = Some(track);
                self.new_song();
            }
            self.waits();
            self.show();
        }
        self.ask(cmd, |m, answer| {
            let Err(fault) = answer else { return };
            if !m.playing && m.status == Status::Loading {
                m.status = Status::Stopped;
                // Al volver a darle, se pide otra vez esta.
                m.resume_at = Some(m.pos_ms);
                m.waits();
                m.show();
            }
            m.complain(&fault);
        });
    }

    fn step(&mut self, cmd: Cmd) {
        if self.now.is_some() {
            self.resume_at = None;
            self.order(cmd);
        }
    }

    fn seek_part(&mut self, part: f32) {
        if part.is_finite() && self.dur_ms > 0 {
            self.seek((f64::from(part.clamp(0., 1.)) * self.dur_ms as f64) as u64);
        }
    }

    pub(crate) fn seek(&mut self, ms: u64) {
        if self.dur_ms == 0 {
            return;
        }
        let ms = ms.min(self.dur_ms.saturating_sub(500));
        self.pos_ms = ms;
        self.since = Instant::now();
        if self.engine.is_none() || self.resume_at.is_some() {
            self.resume_at = Some(ms);
        } else {
            self.started = unix_ms().saturating_sub(ms);
            self.order(Cmd::Seek { ms });
        }
        self.show();
        self.changed();
    }

    /// Reproduce `track` ya, sin perder la cola.
    pub(crate) fn play_track(&mut self, track: Track, at_ms: u64) {
        let shown = track.clone();
        self.begin(Cmd::Play { track, at_ms }, Some(shown));
    }

    /// Cambia la cola entera y suena.
    pub(crate) fn play_queue(&mut self, tracks: Vec<Track>, index: usize) {
        if tracks.is_empty() {
            return;
        }
        let index = index.min(tracks.len() - 1);
        let shown = tracks[index].clone();
        let cmd = Cmd::Queue {
            index: index as u32,
            tracks,
            play: true,
        };
        self.begin(cmd, Some(shown));
    }

    pub(crate) fn enqueue(&mut self, tracks: Vec<Track>, next: bool) {
        let count = tracks.len();
        if count == 0 {
            return;
        }
        self.ask(
            Cmd::QueueAdd { tracks, next },
            move |m, answer| match answer {
                Ok(_) if count > 1 => m.say(&tf!("{} canciones a la cola.", count)),
                Ok(_) if next => m.say(t!("Suena a continuación.")),
                Ok(_) => m.say(t!("Añadida a la cola.")),
                Err(fault) => m.complain(&fault),
            },
        );
    }

    pub(crate) fn like(&mut self, track: Track, on: bool) {
        let cmd = Cmd::Favorite {
            track: track.clone(),
            on,
        };
        self.ask(cmd, move |m, answer| match answer {
            Ok(_) => {
                if m.now.as_ref().is_some_and(|now| now.same(&track)) {
                    m.liked = on;
                    m.show();
                }
                m.mark_liked(&track, on);
                m.say(if on {
                    t!("Guardada en favoritas.")
                } else {
                    t!("Quitada de favoritas.")
                });
            }
            Err(fault) => m.complain(&fault),
        });
    }

    pub(crate) fn now(&self) -> Option<&Track> {
        self.now.as_ref()
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.playing
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.status == Status::Loading
    }

    /// Cómo se comparte lo que suena. Adivinando no se dice cuál es, tampoco
    /// en la ventana propia.
    pub(crate) fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            let veiled = self.veiled();
            self.mode = mode;
            self.main(|g| g.set_dj(mode == Mode::Dj));
            if veiled != self.veiled() {
                self.pages.forget_cover();
                self.words_reset();
                self.cover();
                self.show();
                self.show_queue();
                if self.engine.is_some() {
                    self.recent_soon();
                }
            }
            self.changed();
        }
    }

    /// Un descanso pedido por quien se sigue, o por el juego.
    pub(crate) fn pause(&mut self) {
        if self.playing || self.status == Status::Loading {
            self.order(Cmd::Pause);
        }
    }
}

// ------------------------------------------------------------ ventana

impl Music {
    pub(crate) fn main(&self, f: impl FnOnce(&Lily<'_>)) {
        if let Some(w) = self.w.upgrade() {
            f(&w.global::<Lily>());
        }
    }

    fn both(&self, f: impl Fn(&Lily<'_>)) {
        self.main(&f);
        if let Some(mini) = &self.mini {
            f(&mini.global::<Lily>());
        }
        self.finder_lily(&f);
    }

    /// Lee algo de la ventana; `or`, si ya no está.
    pub(crate) fn lily<T>(&self, or: T, f: impl FnOnce(&Lily<'_>) -> T) -> T {
        match self.w.upgrade() {
            Some(w) => f(&w.global::<Lily>()),
            None => or,
        }
    }

    fn prefs_ui(&self, f: impl FnOnce(&LilyPrefs<'_>)) {
        if let Some(w) = self.w.upgrade() {
            f(&w.global::<LilyPrefs>());
        }
    }

    /// Un aviso corto dentro de LilyMusic.
    pub(crate) fn say(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.main(|g| g.set_notice(text.into()));
        later(&self.timers.notice, NOTICE, |m| {
            m.main(|g| g.set_notice(Default::default()));
        });
    }

    pub(crate) fn complain(&self, fault: &Fault) {
        self.say(&explain(fault));
    }

    /// Movimiento reducido o ahorro: Lily se queda quieta y no hay barras.
    fn calm(&self) -> bool {
        self.w.upgrade().is_none_or(|w| {
            let theme = w.global::<Theme>();
            theme.get_reduce_motion() || theme.get_low_power()
        })
    }

    /// El reproductor, grande o en modo cine, está en pantalla.
    fn in_view(&self) -> bool {
        self.visible && self.lily(false, |g| g.get_opened() || g.get_cinema())
    }

    /// La ventana está en pantalla y nada de DisCol la tapa.
    fn on_screen(&self) -> bool {
        self.visible && !self.veiled && !self.silent()
    }

    /// Le dice a la ventana si alguien la ve: sin nadie delante, sus relojes
    /// se paran.
    fn look(&self) {
        if let Some(w) = self.w.upgrade() {
            let seen = self.on_screen() && !w.window().is_minimized();
            w.global::<Lily>().set_seen(seen);
        }
    }

    /// El apartado abierto en Ajustes › LilyMusic.
    fn prefs_tab(&self) -> Option<i32> {
        let w = self.w.upgrade()?;
        let s = w.global::<crate::Settings>();
        (s.get_shown() && s.get_page() == 20).then(|| w.global::<LilyPrefs>().get_tab())
    }

    fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.look();
        if visible {
            self.show();
            self.cover();
            self.verse(true);
        } else {
            self.drop_covers();
        }
        self.listen();
        self.wake_lily();
    }

    /// Lo de la vez anterior, en pausa y sin abrir el motor.
    fn restore(&mut self) {
        let Some(saved) = Some(self.prefs.resume)
            .filter(|on| *on)
            .and_then(|_| Saved::load())
        else {
            return;
        };
        self.now = saved.tracks.get(saved.index).cloned();
        self.dur_ms = self.now.as_ref().map_or(0, |t| t.dur_ms);
        self.pos_ms = saved.at_ms;
        self.resume_at = Some(saved.at_ms);
        self.index = Some(saved.index);
        self.queue = saved.tracks;
    }

    fn save_soon(&self) {
        later(&self.timers.save, 2_000, |m| m.save_queue());
    }

    fn save_queue(&self) {
        // Lo de otra persona no se guarda como propio.
        if self.fake || self.stash.is_some() {
            return;
        }
        if !self.prefs.resume || self.queue.is_empty() {
            return Saved::forget();
        }
        Saved {
            tracks: self.queue.clone(),
            index: self.index.unwrap_or(0),
            at_ms: self.resume_at.unwrap_or_else(|| self.position()),
        }
        .save();
    }

    /// Guarda los ajustes.
    fn keep(&self) {
        later(&self.timers.keep, 400, |m| m.prefs.save());
    }

    /// Fuera lo que dejó el reproductor anterior: una sola vez, y sin que la
    /// ventana espere por el disco. Si algo no se deja borrar, al abrir otra
    /// vez se vuelve a intentar.
    fn sweep_old_player(&self) {
        let Some(base) = prefs::old_home().filter(|_| !self.prefs.swept) else {
            return;
        };
        let work = move || {
            if let Err(e) = prefs::sweep(&base) {
                return eprintln!("lily: no se pudo borrar el reproductor anterior: {e}");
            }
            let _ = slint::invoke_from_event_loop(|| {
                with(|m| {
                    m.prefs.swept = true;
                    m.keep();
                });
            });
        };
        let _ = std::thread::Builder::new()
            .name("lily-limpieza".into())
            .stack_size(256 * 1024)
            .spawn(work);
    }

    /// La primera vez que la ventana está en pantalla.
    fn settle_in(&mut self) {
        self.sweep_old_player();
        self.show();
        self.show_queue();
        if self.prefs.mini {
            self.open_mini();
        }
        self.welcome();
    }
}
