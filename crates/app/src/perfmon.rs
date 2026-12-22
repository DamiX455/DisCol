//! Memoria privada y CPU de DisCol y de su auxiliar de vídeo, para la barra
//! de estado. Solo consulta handles propios: nunca abre otro proceso.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

/// Uso de un proceso (o la suma de varios).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Memoria privada en bytes.
    pub private: u64,
    /// Tiempo de CPU acumulado, en unidades de 100 ns.
    pub cpu: u64,
}

/// «6,2 MB» (con un decimal y coma).
fn megabytes(bytes: u64) -> String {
    let tenths = (bytes * 10 + (1 << 19)) >> 20;
    format!("{},{} MB", tenths / 10, tenths % 10)
}

/// % de toda la máquina entre dos medidas, en décimas.
fn cpu_tenths(before: u64, after: u64, elapsed_100ns: u64, cores: u64) -> u64 {
    let total = elapsed_100ns.saturating_mul(cores.max(1));
    if total == 0 {
        return 0;
    }
    (after.saturating_sub(before).saturating_mul(1000) / total).min(1000)
}

fn line(usage: Usage, before: Option<(u64, u64)>, cores: u64) -> String {
    let ram = megabytes(usage.private);
    match before {
        Some((cpu, elapsed)) => {
            let t = cpu_tenths(cpu, usage.cpu, elapsed, cores);
            {
                let coma = dl_core::idioma::separadores().1;
                format!("RAM {ram}   ·   CPU {}{coma}{} %", t / 10, t % 10)
            }
        }
        None => format!("RAM {ram}"),
    }
}

/// Medidor: guarda la medida anterior para sacar el % de CPU.
#[derive(Default)]
pub struct Meter {
    own: Option<(Instant, u64)>,
    helper: Option<(Instant, u64)>,
}

pub(crate) fn connect(w: &crate::AppWindow, cache: impl Fn(Option<i32>) -> usize + 'static) {
    use slint::ComponentHandle;
    use std::{cell::RefCell, rc::Rc};
    let r = w.global::<crate::Resources>();
    let cache = Rc::new(cache);
    let mb = crate::prefs::read("cache-mb.ini")
        .and_then(|n| n.parse::<i32>().ok())
        .unwrap_or(4)
        .clamp(1, 4);
    cache(Some(mb));
    r.set_limit(mb);
    r.set_battery(crate::prefs::read("bateria.ini").as_deref() == Some("1"));
    let weak = w.as_weak();
    r.on_set_battery(move |on| {
        if let Some(w) = weak.upgrade() {
            w.global::<crate::Resources>().set_battery(on);
            crate::prefs::save("bateria.ini", if on { "1" } else { "0" });
        }
    });
    let weak = w.as_weak();
    let resize = cache.clone();
    r.on_set_limit(move |n| {
        if let Some(w) = weak.upgrade() {
            let r = w.global::<crate::Resources>();
            let mb = n.clamp(1, 4);
            if mb != r.get_limit() {
                resize(Some(mb));
                r.set_limit(mb);
                crate::prefs::save("cache-mb.ini", &mb.to_string());
            }
        }
    });
    let weak = w.as_weak();
    let meter = RefCell::new(Meter::default());
    r.on_measure(move |active| {
        if let Some(w) = weak.upgrade() {
            let r = w.global::<crate::Resources>();
            if active {
                r.set_usage(meter.borrow_mut().panel(cache(None)).into());
            } else {
                meter.replace(Meter::default());
                r.set_usage("".into());
            }
        }
    });
}

impl Meter {
    fn panel(&mut self, cache: usize) -> String {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
        let own = imp::own()
            .map(|u| line(u, step(&mut self.own, u.cpu), cores))
            .unwrap_or_else(|| t!("Sin datos").into());
        let video = if let Some(u) = helpers() {
            line(u, step(&mut self.helper, u.cpu), cores)
        } else {
            self.helper = None;
            t!("Inactivo").to_owned()
        };
        format!(
            "DisCol   {own}\n{}   {video}\n{}   {}",
            t!("Auxiliares de vídeo"),
            t!("Caché incluida en DisCol"),
            megabytes(cache as u64)
        )
    }

    /// Texto de la barra: DisCol y, si hay, el auxiliar de vídeo.
    pub fn read(&mut self) -> String {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
        let mut text = imp::own()
            .map(|u| line(u, step(&mut self.own, u.cpu), cores))
            .unwrap_or_default();
        match helpers() {
            Some(u) => {
                text.push_str(t!("      Vídeo: "));
                text.push_str(&line(u, step(&mut self.helper, u.cpu), cores));
            }
            None => self.helper = None,
        }
        text
    }
}

/// (CPU anterior, 100 ns transcurridos) y guarda la nueva medida.
fn step(last: &mut Option<(Instant, u64)>, cpu: u64) -> Option<(u64, u64)> {
    let now = Instant::now();
    let before = last.replace((now, cpu))?;
    let elapsed = u64::try_from(now.duration_since(before.0).as_nanos() / 100).ok()?;
    Some((before.1, elapsed))
}

#[cfg(windows)]
mod imp {
    use super::{Mutex, PoisonError, Usage};
    use std::os::windows::io::{AsRawHandle, OwnedHandle, RawHandle};
    use windows_sys::Win32::Foundation::{FILETIME, WAIT_TIMEOUT};
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, WaitForSingleObject,
    };

    /// Copias de los handles de los auxiliares que creó `share`. Pocos: al
    /// añadir uno se sueltan los que ya terminaron.
    static HELPERS: Mutex<Vec<OwnedHandle>> = Mutex::new(Vec::new());
    const MAX_HELPERS: usize = 4;

    fn alive(h: &OwnedHandle) -> bool {
        // SAFETY: handle propio y abierto; no espera.
        unsafe { WaitForSingleObject(h.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }

    pub fn watch(process: &OwnedHandle) {
        let mut l = HELPERS.lock().unwrap_or_else(PoisonError::into_inner);
        l.retain(alive);
        if l.len() < MAX_HELPERS
            && let Ok(h) = process.try_clone()
        {
            l.push(h);
        }
    }

    fn usage(process: RawHandle) -> Option<Usage> {
        let mut m = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let (mut made, mut ended) = (FILETIME::default(), FILETIME::default());
        let (mut kernel, mut user) = (FILETIME::default(), FILETIME::default());
        // SAFETY: handle de un proceso nuestro; las salidas tienen el tamaño
        // que se declara (EX empieza igual que la versión corta).
        let ok = unsafe {
            K32GetProcessMemoryInfo(
                process,
                (&raw mut m).cast::<PROCESS_MEMORY_COUNTERS>(),
                m.cb,
            ) != 0
                && GetProcessTimes(process, &mut made, &mut ended, &mut kernel, &mut user) != 0
        };
        let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        ok.then(|| Usage {
            private: m.PrivateUsage as u64,
            cpu: t(kernel) + t(user),
        })
    }

    pub fn own() -> Option<Usage> {
        // SAFETY: pseudohandle del proceso actual; no hay que cerrarlo.
        usage(unsafe { GetCurrentProcess() })
    }

    pub fn helpers() -> Option<Usage> {
        let mut l = HELPERS.lock().unwrap_or_else(PoisonError::into_inner);
        l.retain(alive);
        l.iter()
            .filter_map(|h| usage(h.as_raw_handle()))
            .reduce(|a, b| Usage {
                private: a.private + b.private,
                cpu: a.cpu + b.cpu,
            })
    }
}

#[cfg(windows)]
use imp::helpers;

/// Un auxiliar recién creado por `share`: cuenta hasta que termina.
#[cfg(windows)]
pub fn watch_helper(process: &std::os::windows::io::OwnedHandle) {
    imp::watch(process);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_written_in_spanish() {
        assert_eq!(megabytes(0), "0,0 MB");
        assert_eq!(megabytes(6 * 1024 * 1024 + 210_000), "6,2 MB");
        assert_eq!(megabytes(u64::from(u32::MAX)), "4096,0 MB");
        let u = Usage {
            private: 1 << 20,
            cpu: 150,
        };
        assert_eq!(line(u, None, 4), "RAM 1,0 MB");
        assert_eq!(line(u, Some((50, 1000)), 4), "RAM 1,0 MB   ·   CPU 2,5 %");
    }

    #[test]
    fn cpu_is_a_share_of_the_whole_machine() {
        assert_eq!(cpu_tenths(0, 1000, 1000, 1), 1000);
        assert_eq!(cpu_tenths(0, 1000, 1000, 8), 125);
        // Sin tiempo entre medidas, o un auxiliar que se fue.
        assert_eq!(cpu_tenths(0, 1000, 0, 8), 0);
        assert_eq!(cpu_tenths(500, 100, 1000, 8), 0);
    }

    #[cfg(windows)]
    #[test]
    fn own_and_helper_usage() {
        let mut m = Meter::default();
        let first = m.read();
        assert!(
            first.starts_with("RAM ") && !first.contains("CPU"),
            "{first}"
        );
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let h = std::os::windows::io::AsHandle::as_handle(&child)
            .try_clone_to_owned()
            .unwrap();
        watch_helper(&h);
        let second = m.read();
        assert!(
            second.contains("CPU") && second.contains("Vídeo: RAM"),
            "{second}"
        );
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
