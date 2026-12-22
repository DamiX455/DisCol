//! El ritmo del fondo: un hilo que duerme hasta cada composición de Windows
//! (`DwmFlush`) y avisa a la ventana cuando toca paso. Así los intervalos son
//! iguales, sin cambiar la precisión del reloj del sistema. Además, cuánto
//! puede correr: baja un escalón si pintar cuesta demasiado.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// ¿Toca paso en esta composición? Con la pantalla a `refresh`, el múltiplo
/// más cercano a `fps`: a 165 Hz sale uno de cada tres, siempre igual.
fn due(since: Duration, refresh: Duration, fps: u32) -> bool {
    since + refresh / 2 >= Duration::from_secs(1) / fps.max(1)
}

/// Lo que puede dormir antes de ponerse a contar composiciones: deja dos
/// enteras por medio, para seguir midiendo lo que duran.
fn nap(since: Duration, refresh: Duration, fps: u32) -> Duration {
    (Duration::from_secs(1) / fps.max(1)).saturating_sub(since + refresh * 5 / 2)
}

struct Shared {
    stop: AtomicBool,
    /// Hay un paso avisado que la ventana aún no atendió.
    pending: AtomicBool,
    fps: AtomicU32,
}

pub struct Pace(Arc<Shared>);

impl Pace {
    /// `notify` recibe el momento de cada paso, en el hilo del ritmo; quien
    /// lo atienda llama a `attended`. Si nadie lo atiende no se acumulan.
    pub fn start(fps: u32, notify: impl Fn(Instant) + Send + 'static) -> std::io::Result<Pace> {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            pending: AtomicBool::new(false),
            fps: AtomicU32::new(fps),
        });
        let mine = shared.clone();
        std::thread::Builder::new()
            .name("fondo".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let timer = Timer::new();
                let mut last = Instant::now();
                let mut refresh = Duration::from_millis(16);
                let mut glued = 0;
                while !mine.stop.load(Relaxed) {
                    let fps = mine.fps.load(Relaxed);
                    // Duerme casi todo el paso y se alinea con las últimas
                    // composiciones: a 500 Hz no despierta en cada una.
                    timer.sleep(nap(last.elapsed(), refresh, fps));
                    wait_for_composition();
                    let mut now = Instant::now();
                    while !due(now - last, refresh, fps) && !mine.stop.load(Relaxed) {
                        let before = now;
                        wait_for_composition();
                        now = Instant::now();
                        let gap = now - before;
                        if gap < Duration::from_micros(300) {
                            // Alguna composición llega pegada a otra. Muchas
                            // seguidas: no hay (pantalla apagada), y no es
                            // cosa de dar vueltas.
                            glued += 1;
                            if glued > 8 {
                                std::thread::sleep(Duration::from_millis(15));
                                now = Instant::now();
                            }
                        } else {
                            glued = 0;
                            refresh = (refresh * 7 + gap.min(Duration::from_millis(17))) / 8;
                        }
                    }
                    last = now;
                    if !mine.pending.swap(true, Relaxed) {
                        notify(now);
                    }
                }
            })?;
        Ok(Pace(shared))
    }

    pub fn set_fps(&self, fps: u32) {
        self.0.fps.store(fps, Relaxed);
    }

    pub fn attended(&self) {
        self.0.pending.store(false, Relaxed);
    }
}

impl Drop for Pace {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
    }
}

/// Un reloj fino solo para este hilo: el del sistema (15,6 ms) no cambia.
#[cfg(windows)]
struct Timer(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Timer {
    fn new() -> Timer {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        // SAFETY: sin nombre ni atributos; un fallo es un asa nula.
        Timer(unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        })
    }

    fn sleep(&self, time: Duration) {
        use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForSingleObject};
        if self.0.is_null() || time < Duration::from_millis(1) {
            return;
        }
        // Negativo: desde ahora, en unidades de 100 ns.
        let due = -((time.as_nanos() / 100) as i64);
        // SAFETY: `self.0` es un temporizador nuestro y `due` vive toda la
        // llamada. La espera tiene tope aunque el reloj no avisara.
        unsafe {
            if SetWaitableTimer(self.0, &due, 0, None, std::ptr::null(), 0) != 0 {
                WaitForSingleObject(self.0, 200);
            }
        }
    }
}

#[cfg(windows)]
impl Drop for Timer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: el asa es nuestra y nadie más la tiene.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

#[cfg(not(windows))]
struct Timer;

#[cfg(not(windows))]
impl Timer {
    fn new() -> Timer {
        Timer
    }

    fn sleep(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

#[cfg(windows)]
fn wait_for_composition() {
    // SAFETY: sin argumentos; solo espera. Si falla vuelve enseguida.
    unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
}

#[cfg(not(windows))]
fn wait_for_composition() {
    std::thread::sleep(Duration::from_millis(16));
}

/// Los escalones de «Fluidez del fondo».
pub const STEPS: [u32; 3] = [15, 30, 60];
/// Parte de un núcleo con la que baja un escalón, y la que tendría que
/// costar el siguiente para volver a subir.
const TOO_MUCH: f32 = 0.45;
const CHEAP: f32 = 0.3;

/// Elige la cadencia según lo que cuesta cada paso.
pub struct Governor {
    pub(super) top: u32,
    pub fps: u32,
    /// Media de milisegundos por paso.
    cost: f32,
    steps: u32,
    /// Segundos de calma que pide antes de subir; crece si recae.
    patience: u32,
}

impl Governor {
    pub fn new(top: u32) -> Governor {
        Governor {
            top,
            fps: top,
            cost: 0.,
            steps: 0,
            patience: 8,
        }
    }

    /// Un paso que costó `ms`. `true` si cambia `fps`.
    pub fn feed(&mut self, ms: f32) -> bool {
        self.cost = if self.steps == 0 {
            ms
        } else {
            self.cost + (ms - self.cost) * 0.06
        };
        self.steps += 1;
        let load = |fps: u32| self.cost * fps as f32 / 1000.;
        let at = STEPS.iter().position(|s| *s >= self.fps).unwrap_or(2);
        let next = if self.steps > self.fps && load(self.fps) > TOO_MUCH && at > 0 {
            if self.fps < self.top || self.steps < self.fps * 20 {
                self.patience = (self.patience * 2).min(300);
            }
            STEPS[at - 1]
        } else if self.fps < self.top
            && self.steps > self.fps * self.patience
            && load(STEPS[at + 1]) < CHEAP
        {
            STEPS[at + 1].min(self.top)
        } else {
            return false;
        };
        self.fps = next;
        self.steps = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_fall_on_compositions_evenly() {
        for (hz, fps, every) in [
            (60, 60, 1),
            (60, 30, 2),
            (60, 15, 4),
            (75, 60, 1),
            (120, 60, 2),
            (144, 60, 2),
            (165, 60, 3),
            (240, 60, 4),
            (144, 30, 5),
            (499, 60, 8),
        ] {
            let refresh = Duration::from_secs(1) / hz;
            let first = (1..20).find(|n| due(refresh * *n, refresh, fps));
            assert_eq!(first, Some(every), "{hz} Hz a {fps}");
            // La siesta acaba dos composiciones antes, o no la hay.
            let nap = nap(Duration::ZERO, refresh, fps);
            assert!(
                nap.is_zero() || nap + refresh * 2 <= refresh * every,
                "{hz} Hz a {fps}"
            );
            assert!(every < 4 || nap > refresh, "{hz} Hz a {fps}");
        }
    }

    #[test]
    fn slows_down_when_it_costs_too_much_and_comes_back() {
        let mut g = Governor::new(60);
        // 2,5 ms por paso: cabe de sobra.
        assert!((0..5000).all(|_| !g.feed(2.5)) && g.fps == 60);
        let after = |g: &mut Governor, ms: f32, fps: u32| {
            let n = (1..200_000).find(|_| g.feed(ms)).unwrap();
            assert_eq!(g.fps, fps);
            n as u32
        };
        after(&mut g, 9., 30);
        // 18 ms tampoco caben a 30.
        after(&mut g, 18., 15);
        assert!((0..9000).all(|_| !g.feed(60.)) && g.fps == 15);
        let quick = after(&mut g, 2., 30);
        after(&mut g, 2., 60);
        // Si recae enseguida, la próxima vez espera más.
        after(&mut g, 9., 30);
        assert!(after(&mut g, 2., 60) > quick * 2);
        // Nunca pasa de lo elegido.
        let mut slow = Governor::new(15);
        assert!((0..9000).all(|_| !slow.feed(0.1)) && slow.fps == 15);
    }

    #[cfg(windows)]
    #[test]
    fn the_thread_waits_for_whoever_attends() {
        let (tx, rx) = std::sync::mpsc::channel();
        let pace = Pace::start(60, move |t| _ = tx.send(t)).unwrap();
        let wait = Duration::from_secs(5);
        let first = rx.recv_timeout(wait).unwrap();
        // Sin atender el primero no llega otro.
        assert!(rx.recv_timeout(Duration::from_millis(120)).is_err());
        pace.attended();
        assert!(rx.recv_timeout(wait).unwrap() > first);
        drop(pace);
        // El hilo termina y suelta su extremo.
        while rx.recv_timeout(wait).is_ok() {}
    }
}
