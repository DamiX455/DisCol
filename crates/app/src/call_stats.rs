//! Calidad de la llamada en curso: ping y pérdida de paquetes. La sesión de
//! voz escribe dos atómicos y el reloj de un segundo de la ventana los lee;
//! sin llamada nadie escribe ni lee. También el volumen de cada persona
//! (diez veces por segundo), solo mientras la ventana lo pide.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

const UNKNOWN: u32 = u32::MAX;
static VIDEO_OPEN: AtomicBool = AtomicBool::new(false);
static VIDEO: Mutex<[Option<String>; 2]> = Mutex::new([None, None]);
pub fn watch_video(open: bool) {
    VIDEO_OPEN.store(open, Ordering::Relaxed);
    if !open {
        *VIDEO.lock().unwrap_or_else(|p| p.into_inner()) = [None, None];
    }
}
pub fn watching_video() -> bool {
    VIDEO_OPEN.load(Ordering::Relaxed)
}
pub fn video_line(screen: bool, line: Option<String>) {
    let mut v = VIDEO.lock().unwrap_or_else(|p| p.into_inner());
    if watching_video() {
        v[screen as usize] = line;
    }
}
pub fn video_text() -> String {
    let lines = VIDEO.lock().unwrap_or_else(|p| p.into_inner());
    match (&lines[0], &lines[1]) {
        (Some(a), Some(b)) => format!("{a}\n{b}"),
        (Some(a), _) | (_, Some(a)) => a.clone(),
        _ => String::new(),
    }
}

static PING: AtomicU32 = AtomicU32::new(UNKNOWN);
static LOSS: AtomicU32 = AtomicU32::new(UNKNOWN);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub ping_ms: Option<u32>,
    /// Pérdida de lo que recibimos en los últimos 10 s, en tanto por mil.
    pub loss_permille: Option<u32>,
}

pub fn publish(s: Stats) {
    PING.store(s.ping_ms.unwrap_or(UNKNOWN), Ordering::Relaxed);
    LOSS.store(s.loss_permille.unwrap_or(UNKNOWN), Ordering::Relaxed);
}

pub fn get() -> Stats {
    let read = |a: &AtomicU32| Some(a.load(Ordering::Relaxed)).filter(|&v| v != UNKNOWN);
    Stats {
        ping_ms: read(&PING),
        loss_permille: read(&LOSS),
    }
}

/// Escalones de volumen del aro de quien habla, además del 0.
pub const LEVELS: u8 = 4;
/// Alguien mira los aros: sin eso la sesión no publica volúmenes.
static WATCHED: AtomicBool = AtomicBool::new(false);
/// (persona, 0–[`LEVELS`]); como mucho las personas de la llamada.
static VOICES: Mutex<Vec<(u64, u8)>> = Mutex::new(Vec::new());

/// La ventana empieza o deja de mirar los volúmenes.
pub fn watch_levels(on: bool) {
    WATCHED.store(on, Ordering::Relaxed);
}

pub fn levels_watched() -> bool {
    WATCHED.load(Ordering::Relaxed)
}

/// Escribe los volúmenes con `fill` sobre la misma lista, sin reservar.
pub fn publish_levels(fill: impl FnOnce(&mut Vec<(u64, u8)>)) {
    let mut v = VOICES.lock().unwrap_or_else(|e| e.into_inner());
    v.clear();
    fill(&mut v);
}

/// El volumen de una persona (0 si no suena).
pub fn voice_levels(out: &mut Vec<(u64, u8)>) {
    out.clear();
    out.extend_from_slice(&VOICES.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Escalón de una potencia media (1 = a tope): en decibelios, como se oye.
pub fn step(power: f32) -> u8 {
    match 10. * power.max(1e-12).log10() {
        ..-48. => 0,
        ..-36. => 1,
        ..-27. => 2,
        ..-18. => 3,
        _ => LEVELS,
    }
}

/// Color de una cifra: 0 sin datos, 1 buena, 2 regular, 3 mala.
pub fn ping_level(ms: Option<u32>) -> i32 {
    match ms {
        None => 0,
        Some(..100) => 1,
        Some(..250) => 2,
        Some(_) => 3,
    }
}

pub fn loss_level(permille: Option<u32>) -> i32 {
    match permille {
        None => 0,
        Some(..20) => 1,
        Some(..80) => 2,
        Some(_) => 3,
    }
}

pub fn ping_text(ms: Option<u32>) -> String {
    ms.map_or_else(|| "— ms".into(), |ms| format!("{ms} ms"))
}

/// «0 %», «1,5 %», «12 %»; nada mientras no se sepa.
pub fn loss_text(permille: Option<u32>) -> String {
    match permille {
        None => String::new(),
        Some(p) if p >= 100 || p % 10 == 0 => format!("{} %", p / 10),
        Some(p) => format!("{},{} %", p / 10, p % 10),
    }
}

/// Ping por UDP: Discord devuelve tal cual los 8 bytes del keepalive (cada
/// 5 s). Es el camino del audio; el del heartbeat (WebSocket, cada ~14 s)
/// solo se usa mientras no haya ecos recientes.
#[derive(Debug, Default)]
pub struct UdpPing {
    sent: Option<([u8; 8], Instant)>,
    last_echo: Option<Instant>,
}

impl UdpPing {
    /// Tres keepalives sin eco: el dato del UDP ya no vale.
    const STALE: Duration = Duration::from_secs(16);

    pub fn sent(&mut self, packet: [u8; 8], now: Instant) {
        self.sent = Some((packet, now));
    }

    /// Los ms de ida y vuelta si `packet` es el eco del último enviado.
    pub fn echo(&mut self, packet: &[u8], now: Instant) -> Option<u32> {
        let (_, at) = self.sent.take_if(|(p, _)| p == packet)?;
        self.last_echo = Some(now);
        let ms = now.saturating_duration_since(at).as_micros().div_ceil(1000);
        u32::try_from(ms).ok()
    }

    /// Hay un eco reciente: el heartbeat no lo pisa.
    pub fn fresh(&self, now: Instant) -> bool {
        self.last_echo
            .is_some_and(|t| now.saturating_duration_since(t) < Self::STALE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_video_panel_retains_nothing() {
        watch_video(true);
        video_line(false, Some("A".into()));
        video_line(true, Some("B".into()));
        assert_eq!(video_text(), "A\nB");
        watch_video(false);
        video_line(true, Some("C".into()));
        assert!(video_text().is_empty());
    }

    #[test]
    fn texts_and_levels() {
        assert_eq!(ping_text(None), "— ms");
        assert_eq!(ping_text(Some(38)), "38 ms");
        assert_eq!(loss_text(None), "");
        assert_eq!(loss_text(Some(0)), "0 %");
        assert_eq!(loss_text(Some(15)), "1,5 %");
        assert_eq!(loss_text(Some(123)), "12 %");
        assert_eq!(
            [None, Some(99), Some(100), Some(250)].map(ping_level),
            [0, 1, 2, 3]
        );
        assert_eq!(
            [None, Some(19), Some(20), Some(80)].map(loss_level),
            [0, 1, 2, 3]
        );
    }

    #[test]
    fn only_the_echo_of_the_last_keepalive_measures() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut p = UdpPing::default();
        assert_eq!(p.echo(&[1; 8], t), None);
        p.sent([1; 8], t);
        assert_eq!(p.echo(&[2; 8], t + ms(10)), None);
        assert!(!p.fresh(t + ms(10)));
        assert_eq!(p.echo(&[1; 8], t + ms(42)), Some(42));
        // Repetido: ya no cuenta.
        assert_eq!(p.echo(&[1; 8], t + ms(90)), None);
        assert!(p.fresh(t + ms(5_000)));
        assert!(!p.fresh(t + ms(20_000)));
    }

    #[test]
    fn five_volume_steps_in_decibels() {
        let db = |d: f32| 10f32.powf(d / 10.);
        assert_eq!(
            [-90., -40., -30., -20., -10.].map(|d| step(db(d))),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(step(0.), 0);
        assert_eq!(step(f32::NAN), 0);
    }

    #[test]
    fn publish_round_trip() {
        let s = Stats {
            ping_ms: Some(40),
            loss_permille: None,
        };
        publish(s);
        assert_eq!(get(), s);
        publish(Stats::default());
        assert_eq!(get(), Stats::default());
    }
}
