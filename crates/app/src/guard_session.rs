use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::SystemTime;

pub static PANIC: AtomicBool = AtomicBool::new(false);
pub fn hidden() -> bool {
    PANIC.load(Ordering::Relaxed)
}
static REPORTS: AtomicBool = AtomicBool::new(true);
static RECORD: AtomicBool = AtomicBool::new(true);
const REPORT: &str = "ultimo-fallo.txt";
const LIMIT: usize = 48;
struct Service {
    domain: String,
    purpose: &'static str,
    last: SystemTime,
    count: u64,
}
static SERVICES: Mutex<Vec<Service>> = Mutex::new(Vec::new());

pub fn configure(p: &super::Prefs) {
    REPORTS.store(p.reports, Ordering::Relaxed);
    RECORD.store(p.connections, Ordering::Relaxed);
    if !p.connections {
        SERVICES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}
fn domain(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    if !matches!(url.scheme(), "https" | "wss") {
        return None;
    }
    let host = url.domain()?.trim_end_matches('.');
    (host.len() <= 253 && host.contains('.')).then(|| host.to_owned())
}
fn record(rows: &mut Vec<Service>, domain: String, purpose: &'static str) {
    let now = SystemTime::now();
    if let Some(s) = rows
        .iter_mut()
        .find(|s| s.domain == domain && s.purpose == purpose)
    {
        s.count = s.count.saturating_add(1);
        s.last = now;
    } else {
        if rows.len() >= LIMIT {
            rows.remove(0);
        }
        rows.push(Service {
            domain,
            purpose,
            last: now,
            count: 1,
        });
    }
}
pub fn contact(url: &str, purpose: &'static str) {
    if !RECORD.load(Ordering::Relaxed) {
        return;
    }
    if let Some(domain) = domain(url) {
        let mut rows = SERVICES.lock().unwrap_or_else(|e| e.into_inner());
        if RECORD.load(Ordering::Relaxed) {
            record(&mut rows, domain, purpose)
        }
    }
}
pub fn services() -> String {
    let rows = SERVICES.lock().unwrap_or_else(|e| e.into_inner());
    if rows.is_empty() {
        return t!("Sin conexiones registradas.").into();
    }
    rows.iter()
        .map(|s| {
            tf!(
                "{} · {} · hace {} s · ≈{} solicitudes",
                s.domain,
                t!(s.purpose),
                s.last.elapsed().unwrap_or_default().as_secs(),
                s.count
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Lista cerrada. Ni siquiera se recibe el texto del fallo, la pila o el hilo.
fn report_text(component: &str, line: u32) -> String {
    let area = match component {
        "net.rs" => "red",
        "ui.rs" => "interfaz",
        "images.rs" => t!("imágenes"),
        "updater.rs" => "actualizador",
        _ => t!("aplicación"),
    };
    tf!(
        "DisCol {}\nSistema: {}\nFallo interno de {}\nLínea de código: {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        area,
        line
    )
}
pub fn crash(info: &std::panic::PanicHookInfo<'_>) {
    if !REPORTS.load(Ordering::Relaxed) {
        return;
    }
    let (file, line) = info.location().map_or(("", 0), |l| {
        (l.file().rsplit(['/', '\\']).next().unwrap_or(""), l.line())
    });
    crate::prefs::save(REPORT, &report_text(file, line));
}
pub fn report() -> String {
    use std::io::Read;
    let mut s = String::new();
    if let Some(path) = crate::prefs::file(REPORT)
        && let Ok(f) = std::fs::File::open(path)
        && f.take(513).read_to_string(&mut s).is_ok()
        && s.len() <= 512
    {
        return s;
    }
    String::new()
}
pub fn erase() -> bool {
    crate::prefs::file(REPORT).is_some_and(|p| std::fs::remove_file(p).is_ok())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_private_fields() {
        for private in [
            "nombre@ejemplo.invalid",
            "C:\\Users\\usuario\\app",
            "token.valor.secreto",
            "123456789012345678",
            "mensaje privado",
            "nombre\nui.rs",
        ] {
            assert_eq!(report_text(private, 8), report_text("", 8));
        }
        assert!(report_text("net.rs", 9).contains("red"));
    }
    #[test]
    fn domain_only_and_bounded() {
        assert_eq!(
            domain("https://user:pass@EXAMPLE.org:443/private?token=x#secret").as_deref(),
            Some("example.org")
        );
        assert!(domain("file:///private").is_none());
        assert!(domain("https://127.0.0.1").is_none());
        let mut rows = vec![];
        for i in 0..100 {
            record(&mut rows, format!("{i}.example.org"), "Prueba");
        }
        record(&mut rows, "99.example.org".into(), "Prueba");
        assert_eq!(rows.len(), LIMIT);
        assert_eq!(rows.last().unwrap().count, 2);
    }
}
