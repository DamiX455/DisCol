//! Tu espacio: cristal, barra flotante, inicio con widgets, pantalla de
//! bloqueo, vista previa y clima. Aquí están sus preferencias
//! (`espacio.ini`, sin secretos) y los pocos sitios por donde el resto de la
//! ventana les avisa; cada cosa vive en su módulo.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use dl_home::lock;
pub(super) use dl_home::lock::Act;
use dl_home::prefs::Prefs;
use slint::winit_030::winit::event::{ElementState, WindowEvent};
use slint::{ComponentHandle, Timer, TimerMode};

use super::{Controller, civil, current, extras, messages, now_ms};
use crate::bridge::{SocialReply, UiUpdate};
use crate::{HomeOps, LockOps, Theme};

#[path = "home.rs"]
mod home;
#[path = "liquid.rs"]
mod liquid;
#[path = "lock_screen.rs"]
mod lock_screen;
#[path = "peek.rs"]
mod peek;
#[path = "weather.rs"]
mod weather;

const FILE: &str = "espacio.ini";
/// Las vistas previas que pide este módulo llevan este bit; las de la
/// bandeja cuentan desde cero.
const OWN: u32 = 1 << 31;

thread_local! {
    static PREFS: RefCell<Option<Prefs>> = const { RefCell::new(None) };
    static MINUTE: Timer = Timer::default();
    static SEQ: Cell<u32> = const { Cell::new(0) };
}

// ------------------------------------------------------------ preferencias

fn prefs<T>(f: impl FnOnce(&mut Prefs) -> T) -> T {
    PREFS.with_borrow_mut(|p| f(p.get_or_insert_with(Prefs::default)))
}

fn save() {
    crate::prefs::save(FILE, &prefs(|p| p.to_text()));
}

/// Cambia algo y lo guarda.
fn change<T>(f: impl FnOnce(&mut Prefs) -> T) -> T {
    let r = prefs(f);
    save();
    r
}

pub(super) fn connect(c: &Rc<Controller>) {
    let saved = crate::prefs::try_read(FILE);
    let readable = saved.is_ok();
    // Un archivo que está y no se deja leer no se pisa con lo de fábrica.
    let first = matches!(saved, Ok(None));
    let saved = saved.ok().flatten();
    PREFS.set(Some(saved.map(|s| Prefs::parse(&s)).unwrap_or_default()));
    MINUTE.with(Timer::stop);
    liquid::connect(c, first);
    weather::connect(c);
    lock_screen::connect(c, readable);
    home::connect(c);
    peek::connect(c);
    if first {
        save();
    }
    tick(c);
}

// ------------------------------------------------------------------ avisos

/// Algo tapa los chats: no se leen mensajes que nadie está viendo.
pub(super) fn covering(c: &Controller) -> bool {
    c.window.global::<HomeOps>().get_open() || locked(c)
}

/// La pantalla de bloqueo está puesta.
pub(super) fn locked(c: &Controller) -> bool {
    c.window.global::<LockOps>().get_shown()
}

/// La única puerta con la pantalla puesta: todo lo que llega de fuera de ella
/// (bandeja, atajos globales, avisos, timbre, otra copia que se abre) pregunta
/// aquí, y se niega lo que no esté en la lista corta de `dl_home::lock`.
pub(super) fn allows(c: &Controller, act: Act) -> bool {
    lock::allows(locked(c), act)
}

/// Ni nombres ni caras en las otras ventanas (el timbre y la flotante de la
/// llamada): en modo streamer, o bloqueada sin permiso para enseñarlos.
pub(super) fn private(c: &Controller) -> bool {
    hides_names(
        extras::streamer_on(c),
        locked(c),
        c.window.global::<LockOps>().get_show_text(),
    )
}

fn hides_names(streamer: bool, locked: bool, show_text: bool) -> bool {
    streamer || (locked && !show_text)
}

/// La sesión se cerró y su token ya no está en este PC.
pub(super) fn signed_out() {
    lock_screen::signed_out();
}

/// El usuario va a una conversación: el inicio y la vista previa se quitan.
pub(super) fn leave(c: &Controller) {
    peek::close(c);
    home::leave(c);
}

/// La ventana vuelve a verse o a tener el foco.
fn wake(c: &Controller) {
    tick(c);
    liquid::wake(c);
    weather::check(c);
}

pub(super) fn shown(c: &Controller) {
    wake(c);
    home::shown(c);
}

pub(super) fn hidden(c: &Controller) {
    MINUTE.with(Timer::stop);
    peek::close(c);
    liquid::sleep();
    weather::sleep();
    home::hidden(c);
}

pub(super) fn focus(c: &Controller, focused: bool) {
    if focused {
        wake(c);
    } else {
        liquid::sleep();
    }
}

/// `true` con la pantalla de bloqueo puesta y algo pulsado: solo lo recibe
/// ella, ni los atajos de la app ni los archivos que se suelten.
pub(super) fn input(c: &Controller, event: &WindowEvent) -> bool {
    let pressed = match event {
        // Soltar pasa siempre: nadie se queda con una tecla hundida.
        WindowEvent::KeyboardInput { event, .. } => event.state == ElementState::Pressed,
        WindowEvent::MouseInput { state, .. } => *state == ElementState::Pressed,
        WindowEvent::MouseWheel { .. }
        | WindowEvent::PinchGesture { .. }
        | WindowEvent::HoveredFile(_)
        | WindowEvent::DroppedFile(_) => true,
        _ => return false,
    };
    pressed && locked(c)
}

/// Lo que cambia en la cuenta; nunca se queda con la actualización.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) {
    home::on_update(c, u);
}

/// La respuesta a una vista previa pedida desde aquí.
pub(super) fn reply(c: &Controller, r: &SocialReply) -> bool {
    let SocialReply::Preview {
        seq,
        channel,
        messages,
    } = r
    else {
        return false;
    };
    if seq & OWN == 0 {
        return false;
    }
    peek::reply(c, *seq, *channel, messages);
    home::reply(c, *seq, *channel, messages);
    true
}

fn next_seq() -> u32 {
    let n = SEQ.get().wrapping_add(1);
    SEQ.set(n);
    OWN | n
}

pub(super) fn refresh_images(c: &Controller) {
    home::refresh_images(c);
    peek::refresh_images(c);
}

/// Título y texto de una notificación de Windows. Con la pantalla de bloqueo
/// puesta no dice de quién es ni qué pone, y queda apuntada en ella.
pub(super) fn balloon<'a>(c: &Controller, title: &'a str, body: &'a str) -> (&'a str, &'a str) {
    lock_screen::balloon(c, title, body)
}

// ------------------------------------------------------------------- hora

struct Now {
    ms: u64,
    offset: i32,
    hour: u32,
    minute: u32,
}

/// La hora de este PC. La diferencia con UTC se pregunta cada vez: puede
/// cambiar (horario de verano, un viaje) con DisCol abierto.
fn now() -> Now {
    let (ms, offset) = (now_ms(), crate::system::utc_offset_minutes());
    let (hour, minute) = hour_of(ms, offset);
    Now {
        ms,
        offset,
        hour,
        minute,
    }
}

fn hour_of(ms: u64, offset: i32) -> (u32, u32) {
    let minutes = (ms / 60_000) as i64 + i64::from(offset);
    let day = minutes.rem_euclid(24 * 60) as u32;
    (day / 60, day % 60)
}

/// «Miércoles, 23 de diciembre».
fn long_date(ms: u64, offset: i32) -> String {
    let day = (ms as i64 + i64::from(offset) * 60_000).div_euclid(86_400_000);
    let (_, month, d) = civil(day);
    let weekday = t!(messages::DAYS[day.rem_euclid(7) as usize]);
    let month = t!(messages::MONTHS[(month as usize).saturating_sub(1).min(11)]);
    let text = tf!("{}, {} de {}", weekday, d, month);
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Reloj, fecha, saludo y luz al día. Solo se repite, al cambiar el minuto,
/// si hay algo de eso a la vista.
fn tick(c: &Controller) {
    MINUTE.with(Timer::stop);
    if !c.visible.get() {
        return;
    }
    let n = now();
    let (g, t) = (c.window.global::<HomeOps>(), c.window.global::<Theme>());
    let mode = t.get_clock_format();
    let (h, m) = (n.hour as u16, n.minute as u16);
    // Grande, la hora va sin «AM» ni «PM».
    let clock = crate::season::titlebar::clock(h, m, if mode == 0 { 0 } else { 2 });
    g.set_clock(clock.into());
    g.set_date(long_date(n.ms, n.offset).into());
    g.set_greeting(crate::season::titlebar::greeting(h).into());
    g.set_hour(n.hour as i32);
    g.set_minute(n.minute as i32);
    liquid::light(c, &n);
    weather::tick(c, &n);
    lock_screen::tick(c);
    if !(covering(c) || liquid::follows_sun(c) || weather::showing(c)) {
        return;
    }
    let generation = c.generation;
    MINUTE.with(|timer| {
        timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(60_050 - n.ms % 60_000),
            move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    tick(&c);
                }
            },
        );
    });
}

// --------------------------------------------------------------- app falsa

/// `DL_MOCK_A="3|weather|demo|5|Quito;4|home|show||;6|lock|lock||"`: las mismas
/// órdenes que da la interfaz, sin pulsaciones. `glass` lleva el valor en el
/// número (`3|glass|level|2|`) y `peek|show` el canal al final.
#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn space_script(module: &str, what: &str, arg: &str, n: i32) {
    use crate::{Liquid, PeekOps, Weather};
    let Some(c) = current() else { return };
    let (what, arg): (slint::SharedString, slint::SharedString) = (what.into(), arg.into());
    match module {
        "home" => c.window.global::<HomeOps>().invoke_act(what, arg),
        "lock" => c.window.global::<LockOps>().invoke_act(what, arg),
        "weather" if what == "demo" => weather::demo(&c, &arg, n),
        "weather" => c.window.global::<Weather>().invoke_act(what, arg),
        "peek" => {
            let g = c.window.global::<PeekOps>();
            if what == "show" {
                g.set_from_x(92.);
                g.set_from_y(230.);
                g.set_from_width(224.);
                g.set_from_height(34.);
            }
            g.invoke_act(what, arg);
        }
        "settings" => c
            .window
            .global::<crate::Settings>()
            .invoke_action(what, arg, "".into()),
        "glass" => {
            let (g, t) = (c.window.global::<Liquid>(), c.window.global::<Theme>());
            match what.as_str() {
                "enabled" => t.set_glass(n != 0),
                "level" => g.set_level(n.clamp(0, 2)),
                "sun" => g.set_sun(n != 0),
                "ambient" => g.set_ambient(n != 0),
                "floating" => c.window.global::<crate::Sidebar>().set_floating(n != 0),
                _ => return,
            }
            g.invoke_act(what, n.to_string().into());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-23 21:47:12 UTC, miércoles.
    const MS: u64 = 1_798_062_432_000;

    #[test]
    fn local_time_crosses_midnight() {
        assert_eq!(hour_of(MS, 0), (21, 47));
        assert_eq!(hour_of(MS, -300), (16, 47));
        assert_eq!(hour_of(MS, 330), (3, 17));
        assert_eq!(hour_of(0, -60), (23, 0));
    }

    #[test]
    fn dates_are_local_and_start_with_a_capital() {
        assert_eq!(long_date(MS, 0), "Miércoles, 23 de diciembre");
        assert_eq!(long_date(MS, 330), "Jueves, 24 de diciembre");
    }

    #[test]
    fn names_hide_for_the_stream_and_for_the_lock() {
        // En directo, aunque no esté bloqueada ni se pida esconder el texto.
        assert!(hides_names(true, false, true) && hides_names(true, true, true));
        assert!(hides_names(false, true, false));
        assert!(!hides_names(false, true, true) && !hides_names(false, false, false));
    }

    /// Un diálogo nuevo que se olvide de `layered` se vería a través de la
    /// pantalla de bloqueo con un fondo de pantalla puesto.
    #[test]
    fn every_layer_of_the_window_counts_for_the_lock() {
        let app = include_str!("../../ui/app.slint");
        let body = app
            .split_once("export component AppWindow")
            .expect("la ventana")
            .1;
        let from = |mark: &str| body.split_once(mark).expect("sigue ahí").1;
        let layered = from("property <bool> layered:").split_once(';').unwrap().0;
        let clear = from("        clear: ").split_once(';').unwrap().0;
        let mut seen = 0;
        for line in body.lines() {
            // Solo lo que cuelga directamente de la ventana.
            let Some(rule) = line.strip_prefix("    if ") else {
                continue;
            };
            let when = rule.split_once(": ").expect("una condición").0;
            seen += 1;
            // `covered` incluye el bloqueo.
            if when.contains("LockOps.shown") || when.contains("!root.covered") {
                continue;
            }
            let what = when.split_whitespace().next().unwrap();
            assert!(
                layered.contains(what)
                    || clear.contains(what)
                    // Estas dos ya miran `covered`, que incluye el bloqueo.
                    || matches!(what, "root.idle-visible" | "root.greeting-visible")
                    // La intro es opaca y va encima de todo: al irse deja ver
                    // la pantalla de bloqueo, no lo que hay detrás.
                    || what == "!root.intro-done",
                "«{when}» no está en `layered`"
            );
        }
        assert!(seen > 30, "{seen}");
    }

    #[test]
    fn own_previews_never_match_the_inbox() {
        let (a, b) = (next_seq(), next_seq());
        assert!(a & OWN != 0 && b & OWN != 0 && a != b);
    }
}
