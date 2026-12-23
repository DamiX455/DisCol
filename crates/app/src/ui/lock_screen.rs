//! Pantalla de bloqueo: a mano o tras un rato sin usar el equipo, con PIN
//! opcional.
//!
//! Tapa la ventana; no cifra nada, y la interfaz lo dice. Del PIN solo se
//! guarda su huella con sal (PBKDF2, `dl_home::lock`) en el Administrador de
//! credenciales de Windows; nunca se escribe en un archivo ni en un registro.
//! Con ella van la marca de «bloqueada» y los intentos fallidos: ni cerrar
//! DisCol ni borrar `espacio.ini` los quita. Comprobar el PIN cuesta adrede,
//! así que se hace fuera del hilo de la interfaz.
//!
//! Lo que no se puede leer o guardar cuenta en contra: ante la duda, sigue
//! bloqueada.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use dl_home::lock::{self, Act, Saved, Tries};
use dl_home::prefs::IDLES;
use i_slint_core::window::WindowInner;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use zeroize::Zeroizing;

use super::super::{
    Controller, auto_camera, call_popout, call_view, current, inbox, now_ms, panes,
};
use super::{change, prefs};
use crate::{LockNotice, LockOps, LockPin, Settings};

/// Avisos que se recuerdan: los que caben en la pantalla.
const NOTICES: usize = 4;
/// Con un vídeo de la llamada a la vista se vuelve a mirar al rato.
const WATCHING: Duration = Duration::from_secs(60);

thread_local! {
    static TRIES: RefCell<Tries> = RefCell::default();
    static NOTES: RefCell<Vec<LockNotice>> = const { RefCell::new(Vec::new()) };
    static IDLE: Timer = Timer::default();
    static COUNTDOWN: Timer = Timer::default();
    /// El vídeo de la llamada estaba en su ventana al bloquear.
    static POPPED: Cell<bool> = const { Cell::new(false) };
    /// Windows no dejó leer si hay PIN: se supone que sí.
    static UNREAD: Cell<bool> = const { Cell::new(false) };
    /// Windows no dejó apuntar que está puesta: se vuelve a intentar.
    static UNMARKED: Cell<bool> = const { Cell::new(false) };
    /// «¿Olvidaste el PIN?»: se quita cuando la cuenta ya no está.
    static LEAVING: Cell<bool> = const { Cell::new(false) };
}

fn ops(c: &Controller) -> LockOps<'_> {
    c.window.global::<LockOps>()
}

// ------------------------------------------------------------------ huella

/// La huella del PIN y lo que va con ella. Las pruebas y la app falsa no
/// tocan las credenciales de Windows.
mod vault {
    use dl_home::lock::Saved;
    use keyring::Entry;
    use std::sync::Mutex;

    const SERVICE: &str = "discord-ligero";
    const USER: &str = "pin-bloqueo";

    static FAKE: Mutex<Option<String>> = Mutex::new(None);
    /// Leer, cambiar y guardar va de una vez: la pantalla se puede poner
    /// mientras otro hilo apunta un intento.
    static TURN: Mutex<()> = Mutex::new(());
    /// Las pruebas simulan aquí que Windows no deja leer o guardar.
    #[cfg(test)]
    pub static BROKEN: (std::sync::atomic::AtomicBool, std::sync::atomic::AtomicBool) = (
        std::sync::atomic::AtomicBool::new(false),
        std::sync::atomic::AtomicBool::new(false),
    );

    #[cfg(test)]
    fn broken(writing: bool) -> bool {
        let which = if writing { &BROKEN.1 } else { &BROKEN.0 };
        which.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(not(test))]
    fn broken(_writing: bool) -> bool {
        false
    }

    /// Sin detalles: el error original podría llevar lo guardado.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Failed;

    fn fake() -> Option<std::sync::MutexGuard<'static, Option<String>>> {
        crate::prefs::is_volatile().then(|| FAKE.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn entry() -> Result<Entry, Failed> {
        Entry::new(SERVICE, USER).map_err(|_| Failed)
    }

    fn read() -> Result<Option<String>, Failed> {
        if let Some(f) = fake() {
            return if broken(false) {
                Err(Failed)
            } else {
                Ok(f.clone())
            };
        }
        match entry()?.get_password() {
            Ok(text) => Ok(Some(text)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(Failed),
        }
    }

    fn write(text: &str) -> Result<(), Failed> {
        if let Some(mut f) = fake() {
            if broken(true) {
                return Err(Failed);
            }
            *f = Some(text.to_owned());
            return Ok(());
        }
        entry()?.set_password(text).map_err(|_| Failed)
    }

    fn turn() -> std::sync::MutexGuard<'static, ()> {
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load() -> Result<Option<Saved>, Failed> {
        Ok(read()?.map(|text| Saved::parse(&text)))
    }

    pub fn save(saved: &Saved) -> Result<(), Failed> {
        let _turn = turn();
        write(&saved.to_text())
    }

    /// Lo guardado, ya con el cambio. `None`: no hay PIN, nada que cambiar.
    pub fn update(change: impl FnOnce(&mut Saved)) -> Result<Option<Saved>, Failed> {
        let _turn = turn();
        let Some(mut saved) = load()? else {
            return Ok(None);
        };
        change(&mut saved);
        write(&saved.to_text())?;
        Ok(Some(saved))
    }

    pub fn forget() -> Result<(), Failed> {
        let _turn = turn();
        if let Some(mut f) = fake() {
            *f = None;
            return Ok(());
        }
        match entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(Failed),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Right,
    Wrong(Tries),
    /// No hay ninguna huella guardada.
    NoPin,
}

/// Comprueba el PIN. El intento se apunta como fallido antes de mirar:
/// cerrar DisCol a media comprobación no regala otro. `known` son los que
/// recuerda esta sesión, por si alguno no se dejó guardar.
fn attempt(pin: &str, known: Tries, now: u64) -> Result<Answer, vault::Failed> {
    let mut tries = known;
    let noted = vault::update(|s| {
        if s.tries.failed > tries.failed {
            tries = s.tries;
        }
        tries.fail(now);
        s.tries = tries;
    });
    // Aunque no se deje guardar, si se puede leer el PIN bueno sigue abriendo.
    let saved = match noted {
        Ok(saved) => saved,
        Err(_) => vault::load()?,
    };
    Ok(match saved {
        None => Answer::NoPin,
        Some(s) if lock::verify(pin, &s.hash) => Answer::Right,
        Some(_) => Answer::Wrong(tries),
    })
}

/// El PIN era bueno: ni marca ni fallos. Si Windows no deja apuntarlo, la
/// próxima vez vuelve a pedirlo.
fn clean() {
    let _ = vault::update(|s| *s = Saved::new(std::mem::take(&mut s.hash)));
}

/// Apunta junto a la huella que la pantalla está puesta.
fn mark() -> bool {
    vault::update(|s| s.locked = true).is_ok()
}

/// Al abrir DisCol: si hay PIN y si la pantalla sigue puesta. `marked` es lo
/// que dice la huella; `readable`, si se pudo leer `espacio.ini`.
fn on_start(
    marked: Result<Option<bool>, vault::Failed>,
    readable: bool,
    enabled: bool,
    locked: bool,
) -> (bool, bool) {
    match marked {
        Ok(Some(marked)) => (true, marked || !readable || (enabled && locked)),
        Ok(None) => (false, enabled && locked),
        Err(_) => (true, enabled),
    }
}

/// Hace `work` con el PIN en otro hilo y vuelve con el resultado.
fn aside<T: Send + 'static>(
    c: &Controller,
    pin: &str,
    work: impl FnOnce(&str) -> T + Send + 'static,
    done: impl FnOnce(&Controller, T) + Send + 'static,
) {
    let g = ops(c);
    g.set_checking(true);
    let pin = Zeroizing::new(pin.to_owned());
    let generation = c.generation;
    let started = std::thread::Builder::new()
        .name("pin".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let r = work(&pin);
            drop(pin);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    ops(&c).set_checking(false);
                    done(&c, r);
                }
            });
        });
    if started.is_err() {
        g.set_checking(false);
        g.set_error(t!("No se pudo comprobar el PIN. Inténtalo otra vez.").into());
    }
}

// ---------------------------------------------------------------- conexión

/// `readable`: `espacio.ini` se pudo leer (o todavía no existe).
pub(super) fn connect(c: &Rc<Controller>, readable: bool) {
    COUNTDOWN.with(Timer::stop);
    NOTES.take();
    POPPED.set(false);
    UNMARKED.set(false);
    LEAVING.set(false);
    let g = ops(c);
    let saved = vault::load();
    UNREAD.set(saved.is_err());
    let marked = match &saved {
        Ok(saved) => Ok(saved.as_ref().map(|s| s.locked)),
        Err(e) => Err(*e),
    };
    let (enabled, locked) = prefs(|p| (p.lock, p.locked));
    let (has_pin, shown) = on_start(marked, readable, enabled, locked);
    remember(c, saved.ok().flatten().map(|s| s.tries).unwrap_or_default());
    g.set_has_pin(has_pin);
    settings(c);
    g.set_shown(shown);
    crate::music::veil(shown);
    let weak = Rc::downgrade(c);
    g.on_act(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            act(&c, &what, &arg);
        }
    });
    c.window.global::<LockPin>().on_drop_last(|typed| {
        let mut s = typed.to_string();
        s.pop();
        s.into()
    });
    if shown {
        countdown(c);
    }
    arm(c);
}

/// Los fallos de antes de cerrar DisCol siguen contando.
fn remember(c: &Controller, tries: Tries) {
    let tries = tries.settle(now_ms());
    ops(c).set_tries(tries.failed.min(1000) as i32);
    TRIES.set(tries);
}

/// Cada minuto y al volver a la ventana: lo que Windows no dejó hacer antes.
pub(super) fn tick(c: &Controller) {
    if UNMARKED.get() {
        UNMARKED.set(!mark());
    }
    if UNREAD.get()
        && !ops(c).get_checking()
        && let Ok(saved) = vault::load()
    {
        UNREAD.set(false);
        ops(c).set_has_pin(saved.is_some());
        remember(c, saved.map(|s| s.tries).unwrap_or_default());
    }
}

fn settings(c: &Controller) {
    let g = ops(c);
    prefs(|p| {
        g.set_enabled(p.lock);
        let i = IDLES.iter().position(|&m| m == p.lock_idle).unwrap_or(0);
        g.set_idle_index(i as i32);
        g.set_show_text(p.lock_text);
        g.set_show_music(p.lock_music);
    });
}

fn act(c: &Controller, what: &str, arg: &str) {
    // Con la pantalla puesta, desde Ajustes no se cambia nada.
    let asks = match what {
        "unlock" => Act::Unlock,
        "forgot" => Act::Forgot,
        _ => Act::Other,
    };
    if !super::allows(c, asks) {
        return;
    }
    match what {
        "lock" => return put(c),
        "unlock" => return unlock(c, arg),
        "set-pin" => return set_pin(c, arg),
        "clear-pin" => return clear_pin(c, arg),
        "forgot" => return forgot(c),
        "enabled" => change(|p| p.lock = !p.lock),
        "idle" => {
            let Some(&minutes) = arg.parse().ok().and_then(|i: usize| IDLES.get(i)) else {
                return;
            };
            change(|p| p.lock_idle = minutes);
        }
        "text" => change(|p| p.lock_text = !p.lock_text),
        "music" => change(|p| p.lock_music = !p.lock_music),
        _ => return,
    }
    settings(c);
    arm(c);
}

// ---------------------------------------------------------- poner y quitar

fn put(c: &Controller) {
    let g = ops(c);
    if !prefs(|p| p.lock) || g.get_shown() {
        return;
    }
    // Nada abierto por encima ni en otra ventana: un desplegable se pintaría
    // sobre la pantalla y se quedaría con el teclado.
    WindowInner::from_pub(c.window.window()).close_all_popups();
    super::peek::close(c);
    inbox::close(c);
    c.close_picker();
    panes::hide_float(c);
    let s = c.window.global::<Settings>();
    if s.get_shown() {
        s.set_shown(false);
        s.invoke_action("dismiss".into(), "".into(), "".into());
    }
    NOTES.take();
    g.set_notices(ModelRc::default());
    g.set_notice_count(0);
    g.set_error("".into());
    change(|p| p.locked = true);
    UNMARKED.set(g.get_has_pin() && !mark());
    IDLE.with(Timer::stop);
    // El vídeo aparte vuelve a la principal, que queda tapada.
    POPPED.set(call_popout::open());
    call_view::attach(c);
    g.set_shown(true);
    outside(c);
    super::tick(c);
    countdown(c);
}

/// Lo que dicen de la llamada las otras ventanas, al día.
fn outside(c: &Controller) {
    crate::music::veil(ops(c).get_shown());
    c.refresh_ring_window();
    call_view::refresh(c);
}

/// El vídeo vuelve a su ventana si estaba en ella, sin quedarse el teclado.
fn pop_again(c: &Controller) {
    if !POPPED.take() {
        return;
    }
    call_view::detach(c);
    if let Some(h) = crate::system::native_hwnd(c.window.window()) {
        crate::system::bring_to_front(h);
    }
}

fn open(c: &Controller) {
    let g = ops(c);
    COUNTDOWN.with(Timer::stop);
    remember(c, Tries::default());
    UNMARKED.set(false);
    NOTES.take();
    g.set_waiting(false);
    g.set_error("".into());
    g.set_notices(ModelRc::default());
    g.set_notice_count(0);
    change(|p| p.locked = false);
    g.set_shown(false);
    outside(c);
    // El reloj de reposo pudo saltar por debajo.
    crate::season::titlebar::configure(&c.window);
    arm(c);
    let generation = c.generation;
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            pop_again(&c);
            // Con ella puesta no se empieza a ver a nadie.
            auto_camera::check(&c);
            c.window.invoke_focus_composer();
            c.focus_gained();
        }
    });
}

fn unlock(c: &Controller, pin: &str) {
    let g = ops(c);
    if !g.get_shown() || g.get_checking() {
        return;
    }
    if !g.get_has_pin() {
        return open(c);
    }
    if waiting() > 0 {
        return countdown(c);
    }
    g.set_error("".into());
    let (known, now) = (TRIES.with_borrow(|t| *t), now_ms());
    let work = move |pin: &str| {
        let r = attempt(pin, known, now);
        if r == Ok(Answer::Right) {
            clean();
        }
        r
    };
    aside(c, pin, work, move |c, r| match r {
        Ok(Answer::Right) => open(c),
        // Al abrir no se pudo leer, y resulta que no había PIN.
        Ok(Answer::NoPin) if UNREAD.take() => {
            ops(c).set_has_pin(false);
            open(c);
        }
        Ok(Answer::NoPin) => {
            let mut tries = known;
            tries.fail(now);
            refused(c, tries);
        }
        Ok(Answer::Wrong(tries)) => refused(c, tries),
        Err(_) => {
            wipe(c, 0);
            ops(c)
                .set_error(t!("Windows no deja leer el PIN guardado. Inténtalo otra vez.").into());
        }
    });
}

/// Borra lo escrito: la interfaz lo hace cada vez que cambia `tries`.
fn wipe(c: &Controller, failed: u32) {
    let g = ops(c);
    g.set_tries((g.get_tries().saturating_add(1)).max(failed.min(1000) as i32));
}

fn refused(c: &Controller, tries: Tries) {
    TRIES.set(tries);
    wipe(c, tries.failed);
    ops(c).set_error(t!("Ese no es el PIN.").into());
    countdown(c);
}

fn waiting() -> u64 {
    TRIES.with_borrow(|t| t.wait_ms(now_ms())).div_ceil(1000)
}

/// Demasiados fallos: cuenta los segundos que faltan.
fn countdown(c: &Controller) {
    let (g, left) = (ops(c), waiting());
    if left == 0 {
        COUNTDOWN.with(Timer::stop);
        if g.get_waiting() {
            g.set_waiting(false);
            g.set_error("".into());
        }
        return;
    }
    g.set_waiting(true);
    g.set_error(tf!("Demasiados intentos. Espera {} s.", left).into());
    let generation = c.generation;
    COUNTDOWN.with(|timer| {
        timer.start(TimerMode::SingleShot, Duration::from_secs(1), move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                countdown(&c);
            }
        });
    });
}

/// Sin el PIN solo se entra con la cuenta: se cierra la sesión y, cuando ya
/// no queda nada que proteger, se quita (`signed_out`). Hasta entonces todo
/// sigue igual: cerrar DisCol a medias no abre nada.
fn forgot(c: &Controller) {
    if !ops(c).get_shown() {
        return;
    }
    LEAVING.set(true);
    c.logout();
}

/// La sesión se cerró y su token ya está borrado.
pub(super) fn signed_out() {
    if LEAVING.take() && vault::forget().is_ok() {
        change(|p| p.locked = false);
    }
}

// --------------------------------------------------------------------- PIN

fn told(c: &Controller, ok: bool, text: &str) {
    let g = ops(c);
    g.set_pin_ok(ok);
    g.set_pin_note(text.into());
}

fn set_pin(c: &Controller, pin: &str) {
    // Con uno puesto, primero hay que quitarlo (y saberlo).
    if ops(c).get_checking() || ops(c).get_has_pin() {
        return;
    }
    if !lock::valid(pin) {
        told(c, false, t!("El PIN lleva entre 4 y 12 números."));
        return;
    }
    told(c, true, "");
    let work = |pin: &str| {
        lock::hash(pin)
            .ok_or(vault::Failed)
            .and_then(|hash| vault::save(&Saved::new(hash)))
    };
    aside(c, pin, work, |c, r| {
        ops(c).set_has_pin(r.is_ok());
        match r {
            Ok(()) => {
                remember(c, Tries::default());
                told(c, true, t!("PIN guardado en este equipo."));
            }
            Err(_) => told(c, false, t!("Windows no dejó guardar el PIN.")),
        }
    });
}

fn clear_pin(c: &Controller, pin: &str) {
    if ops(c).get_checking() {
        return;
    }
    let left = waiting();
    if left > 0 {
        told(c, false, &tf!("Demasiados intentos. Espera {} s.", left));
        return;
    }
    let (known, now) = (TRIES.with_borrow(|t| *t), now_ms());
    let work = move |pin: &str| match attempt(pin, known, now) {
        Ok(Answer::Right) => vault::forget().map(|()| Answer::Right),
        r => r,
    };
    aside(c, pin, work, |c, r| match r {
        Ok(Answer::Right | Answer::NoPin) => {
            remember(c, Tries::default());
            ops(c).set_has_pin(false);
            told(c, true, t!("PIN quitado."));
        }
        Ok(Answer::Wrong(tries)) => {
            remember(c, tries);
            told(c, false, t!("Ese no es el PIN."));
        }
        Err(_) => told(c, false, t!("Windows no dejó quitar el PIN.")),
    });
}

// ------------------------------------------------------------------ reposo

/// Lo que lleva el equipo sin teclado ni ratón. Solo se lee: ni se escucha
/// ni se simula nada.
#[cfg(windows)]
fn idle() -> Duration {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut last = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: estructura local con su tamaño puesto.
    if unsafe { GetLastInputInfo(&mut last) } == 0 {
        return Duration::ZERO;
    }
    // SAFETY: sin argumentos.
    let now = unsafe { GetTickCount() };
    Duration::from_millis(now.wrapping_sub(last.dwTime).into())
}

#[cfg(not(windows))]
fn idle() -> Duration {
    Duration::ZERO
}

/// Lo que falta para bloquear, o `None` si ya toca.
fn left(limit: Duration, idle: Duration) -> Option<Duration> {
    limit
        .checked_sub(idle)
        .filter(|d| !d.is_zero())
        // Un segundo de margen: no se despierta varias veces por milisegundos.
        .map(|d| d + Duration::from_secs(1))
}

fn arm(c: &Controller) {
    IDLE.with(Timer::stop);
    let minutes = prefs(|p| if p.lock { p.lock_idle } else { 0 });
    if minutes == 0 || ops(c).get_shown() {
        return;
    }
    let limit = Duration::from_secs(u64::from(minutes) * 60);
    let watching = c.video.borrow().focus.is_some();
    let wait = match left(limit, idle()) {
        Some(d) => d,
        // Quien mira un directo no toca nada durante un buen rato.
        None if watching => WATCHING,
        None => return put(c),
    };
    let generation = c.generation;
    IDLE.with(|timer| {
        timer.start(TimerMode::SingleShot, wait, move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                arm(&c);
            }
        });
    });
}

// ------------------------------------------------------------------ avisos

pub(super) fn balloon<'a>(c: &Controller, title: &'a str, body: &'a str) -> (&'a str, &'a str) {
    let g = ops(c);
    if !g.get_shown() {
        return (title, body);
    }
    let shown = lock::notice(true, g.get_show_text(), title, body).unwrap_or(
        if title == t!("Llamada entrante") {
            (title, t!("Tienes una llamada"))
        } else {
            ("DisCol", t!("Mensaje nuevo"))
        },
    );
    let hidden = !g.get_show_text();
    let now = super::now();
    let notice = LockNotice {
        // Sin texto, una sola línea: qué clase de aviso es.
        title: if hidden { shown.1 } else { shown.0 }.into(),
        body: if hidden { "" } else { shown.1 }.into(),
        time: SharedString::from(format!("{:02}:{:02}", now.hour, now.minute)),
    };
    let rows = NOTES.with_borrow_mut(|n| {
        n.insert(0, notice);
        n.truncate(NOTICES);
        n.clone()
    });
    g.set_notices(ModelRc::new(VecModel::from(rows)));
    g.set_notice_count(g.get_notice_count().saturating_add(1));
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_for_what_is_left() {
        let min = |n: u64| Duration::from_secs(n * 60);
        assert_eq!(left(min(5), min(2)), Some(min(3) + Duration::from_secs(1)));
        assert_eq!(left(min(5), min(5)), None);
        assert_eq!(left(min(5), min(9)), None);
    }

    /// La huella vive en memoria, no en Windows, y es una para todas las
    /// pruebas: van de una en una.
    fn alone(pin: Option<&str>) -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        assert!(crate::prefs::is_volatile());
        broken(false, false);
        vault::forget().unwrap();
        if let Some(pin) = pin {
            vault::save(&Saved::new(lock::hash(pin).unwrap())).unwrap();
        }
        one
    }

    fn broken(read: bool, write: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        vault::BROKEN.0.store(read, Relaxed);
        vault::BROKEN.1.store(write, Relaxed);
    }

    fn saved() -> Saved {
        vault::load().ok().flatten().unwrap()
    }

    #[test]
    fn without_a_saved_pin_nothing_matches() {
        let _one = alone(None);
        let none = Tries::default();
        assert_eq!(attempt("1234", none, 0), Ok(Answer::NoPin));
        vault::save(&Saved::new(lock::hash("1234").unwrap())).unwrap();
        assert_eq!(attempt("1234", none, 0), Ok(Answer::Right));
        clean();
        assert!(matches!(attempt("1235", none, 0), Ok(Answer::Wrong(t)) if t.failed == 1));
        vault::forget().unwrap();
        assert!(matches!(vault::load(), Ok(None)));
    }

    #[test]
    fn closing_discol_forgives_no_failure() {
        let _one = alone(Some("4821"));
        for n in 1..=5 {
            // Cada vez como recién abierto: solo cuenta lo guardado.
            let r = attempt("0000", Tries::default(), 1000);
            assert!(matches!(r, Ok(Answer::Wrong(t)) if t.failed == n));
        }
        assert_eq!(saved().tries.wait_ms(1000), 30_000);
        // El bueno los borra, pero se apuntó antes de mirarlo.
        assert_eq!(attempt("4821", Tries::default(), 90_000), Ok(Answer::Right));
        assert_eq!(saved().tries.failed, 6);
        clean();
        assert_eq!(saved().tries, Tries::default());
    }

    #[test]
    fn a_failure_that_was_not_saved_still_counts() {
        let _one = alone(Some("4821"));
        broken(false, true);
        let mut known = Tries::default();
        for n in 1..=6 {
            let Ok(Answer::Wrong(t)) = attempt("0000", known, 1000) else {
                panic!("el PIN es otro");
            };
            assert_eq!(t.failed, n);
            known = t;
        }
        assert_eq!(known.wait_ms(1000), 60_000);
        // Sin poder escribir, el bueno abre; sin poder leer, no abre nada.
        assert_eq!(attempt("4821", known, 90_000), Ok(Answer::Right));
        broken(true, false);
        assert_eq!(attempt("4821", known, 90_000), Err(vault::Failed));
        broken(false, false);
    }

    #[test]
    fn the_mark_survives_without_the_file() {
        let _one = alone(Some("4821"));
        assert!(mark() && saved().locked);
        // `espacio.ini` borrado, sin guardar o con el bloqueo apagado a mano.
        let marked = || Ok(Some(saved().locked));
        assert_eq!(on_start(marked(), true, true, false), (true, true));
        assert_eq!(on_start(marked(), true, false, false), (true, true));
        clean();
        assert_eq!(on_start(marked(), true, true, false), (true, false));
        // Está, pero no se deja leer.
        assert_eq!(on_start(marked(), false, true, false), (true, true));
        // Sin PIN manda el archivo; si Windows no contesta, bloqueada.
        assert_eq!(on_start(Ok(None), true, true, true), (false, true));
        assert_eq!(on_start(Ok(None), true, true, false), (false, false));
        assert_eq!(
            on_start(Err(vault::Failed), true, true, false),
            (true, true)
        );
        broken(false, true);
        assert!(!mark(), "se sabe que no se apuntó");
        broken(false, false);
    }

    #[test]
    fn a_forgotten_pin_goes_only_after_the_account() {
        let _one = alone(Some("4821"));
        assert!(mark());
        // Cerrar sesión por otro motivo no lo quita.
        LEAVING.set(false);
        signed_out();
        assert!(saved().locked);
        LEAVING.set(true);
        assert!(saved().locked, "pedirlo no cambia nada todavía");
        signed_out();
        assert!(matches!(vault::load(), Ok(None)));
        assert!(!prefs(|p| p.locked));
    }
}
