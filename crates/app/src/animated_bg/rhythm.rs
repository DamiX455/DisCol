//! El ritmo del fondo: dormir casi todo el paso y alinearse con las
//! composiciones de Windows (`DwmFlush`), para que los intervalos sean
//! iguales sin cambiar la precisión del reloj del sistema.

use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};

/// ¿Toca paso en esta composición? Con la pantalla a `refresh`, el múltiplo
/// más cercano a `step`: a 165 Hz y 30 fps sale una de cada cinco o seis.
fn due(since: Duration, refresh: Duration, step: Duration) -> bool {
    since + refresh / 2 >= step
}

/// Lo que puede dormir antes de ponerse a contar composiciones: deja dos
/// enteras por medio, para seguir midiendo lo que duran.
fn nap(since: Duration, refresh: Duration, step: Duration) -> Duration {
    step.saturating_sub(since + refresh * 5 / 2)
}

/// Cuándo fue el último paso y cuánto vídeo se debe.
pub struct Rhythm {
    last: Instant,
    refresh: Duration,
    /// Microsegundos de vídeo por enseñar; negativo si va adelantado.
    owed: i64,
    glued: u32,
}

impl Rhythm {
    pub fn new() -> Rhythm {
        Rhythm {
            last: Instant::now(),
            refresh: Duration::from_millis(16),
            owed: 0,
            glued: 0,
        }
    }

    pub fn since(&self) -> Duration {
        self.last.elapsed()
    }

    /// Tras una pausa sigue desde donde estaba, sin dar un salto.
    pub fn restart(&mut self) {
        self.last = Instant::now();
        self.owed = 0;
    }

    fn step(&mut self, now: Instant) {
        // Un tirón largo tampoco se recupera.
        self.owed += (now - self.last).as_micros().min(150_000) as i64;
        self.last = now;
    }

    /// Los fotogramas que tocan en este paso, de `every` cada uno.
    pub fn frames(&mut self, every: Duration) -> usize {
        let every = every.as_micros().max(1) as i64;
        // Un cuarto de holgura: el reloj no cae justo. Lo que se adelante
        // queda apuntado, o el vídeo acabaría yendo más deprisa.
        let n = (self.owed + every / 4) / every;
        self.owed -= every * n;
        n as usize
    }
}

/// Un reloj fino solo para este hilo: el del sistema (15,6 ms) no cambia.
pub struct Clock(Option<HANDLE>);

impl Clock {
    pub fn new() -> Clock {
        // SAFETY: sin nombre ni atributos.
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        };
        Clock(timer.ok())
    }

    fn sleep(&self, time: Duration) {
        let Some(timer) = self.0.filter(|_| time >= Duration::from_millis(1)) else {
            return;
        };
        // Negativo: desde ahora, en unidades de 100 ns.
        let due = -((time.as_nanos() / 100) as i64);
        // SAFETY: el temporizador es nuestro y `due` vive toda la llamada. La
        // espera tiene tope aunque el reloj no avisara.
        unsafe {
            if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                WaitForSingleObject(timer, 200);
            }
        }
    }

    /// Hasta la composición en que toca el paso siguiente.
    pub fn wait(&self, rhythm: &mut Rhythm, step: Duration) {
        self.sleep(nap(rhythm.last.elapsed(), rhythm.refresh, step));
        // SAFETY: sin argumentos; solo espera. Si falla vuelve enseguida.
        let compose = || unsafe { _ = DwmFlush() };
        compose();
        let mut now = Instant::now();
        while !due(now - rhythm.last, rhythm.refresh, step) {
            let before = now;
            compose();
            now = Instant::now();
            let gap = now - before;
            if gap < Duration::from_micros(300) {
                // Alguna composición llega pegada a otra. Muchas seguidas: no
                // hay (pantalla apagada), y no es cosa de dar vueltas.
                rhythm.glued += 1;
                if rhythm.glued > 8 {
                    std::thread::sleep(Duration::from_millis(15));
                    now = Instant::now();
                }
            } else {
                rhythm.glued = 0;
                rhythm.refresh = (rhythm.refresh * 7 + gap.min(Duration::from_millis(17))) / 8;
            }
        }
        rhythm.step(now);
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        if let Some(timer) = self.0 {
            // SAFETY: el asa es nuestra y nadie más la tiene.
            unsafe { _ = CloseHandle(timer) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_fall_on_compositions_evenly() {
        for (hz, fps, every) in [
            (60, 30, 2),
            (60, 15, 4),
            (75, 30, 3),
            (120, 30, 4),
            (144, 30, 5),
            (165, 15, 11),
            (240, 30, 8),
        ] {
            let (refresh, step) = (Duration::from_secs(1) / hz, Duration::from_secs(1) / fps);
            let first = (1..40).find(|n| due(refresh * *n, refresh, step));
            assert_eq!(first, Some(every), "{hz} Hz a {fps}");
            // La siesta acaba dos composiciones antes, o no la hay.
            let nap = nap(Duration::ZERO, refresh, step);
            assert!(
                nap.is_zero() || nap + refresh * 2 <= refresh * every,
                "{hz} Hz a {fps}"
            );
        }
    }

    #[test]
    fn the_video_keeps_its_speed_on_any_screen() {
        let every = Duration::from_micros(33_333);
        // A 75 Hz un paso dura 40 ms: de vez en cuando toca pasar dos.
        for (step, seconds) in [(40_000, 60), (33_333, 60), (66_666, 60), (34_700, 60)] {
            let mut r = Rhythm::new();
            let mut now = r.last;
            let mut frames = 0;
            for _ in 0..seconds * 1_000_000 / step {
                now += Duration::from_micros(step);
                r.step(now);
                let n = r.frames(every);
                assert!(n <= 3);
                frames += n;
            }
            assert!(frames.abs_diff(60 * 30) <= 3, "{step}: {frames}");
        }
        // Un tirón de diez segundos no salta diez segundos.
        let mut r = Rhythm::new();
        r.step(r.last + Duration::from_secs(10));
        assert!(r.frames(every) <= 5);
    }
}
