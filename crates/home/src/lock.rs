//! PIN de la pantalla de bloqueo. Se guarda una huella lenta y con sal
//! (PBKDF2-HMAC-SHA256), nunca el PIN. La pantalla solo oculta la app: no
//! cifra nada, y así se dice en la interfaz.

use std::num::NonZeroU32;

use ring::rand::SecureRandom;
use ring::{pbkdf2, rand};

/// Vueltas de PBKDF2 (OWASP, 2023). Tarda unas décimas: se hace fuera del
/// hilo de la interfaz.
const ROUNDS: u32 = 600_000;
const SALT: usize = 16;
const HASH: usize = 32;
pub const MIN: usize = 4;
pub const MAX: usize = 12;

/// Solo cifras, de 4 a 12.
pub fn valid(pin: &str) -> bool {
    (MIN..=MAX).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// «1$vueltas$sal$huella». `None` si el PIN no vale o Windows no da azar.
pub fn hash(pin: &str) -> Option<String> {
    hash_with(pin, ROUNDS)
}

fn hash_with(pin: &str, rounds: u32) -> Option<String> {
    if !valid(pin) {
        return None;
    }
    let mut salt = [0; SALT];
    rand::SystemRandom::new().fill(&mut salt).ok()?;
    let mut out = [0; HASH];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(rounds)?,
        &salt,
        pin.as_bytes(),
        &mut out,
    );
    Some(format!("1${rounds}${}${}", hex(&salt), hex(&out)))
}

/// Una huella rota no abre: `false`.
pub fn verify(pin: &str, stored: &str) -> bool {
    let check = || {
        let mut p = stored.trim().split('$');
        let version = p.next()?;
        let rounds: u32 = p.next()?.parse().ok()?;
        let salt: [u8; SALT] = unhex(p.next()?)?;
        let hash: [u8; HASH] = unhex(p.next()?)?;
        // Un número disparatado de vueltas colgaría el desbloqueo.
        if version != "1" || p.next().is_some() || rounds > 10 * ROUNDS {
            return None;
        }
        pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(rounds)?,
            &salt,
            pin.as_bytes(),
            &hash,
        )
        .ok()
    };
    valid(pin) && check().is_some()
}

/// Intentos fallidos: los cuatro primeros no esperan; después, 30 s que se
/// doblan hasta 15 minutos.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tries {
    pub failed: u32,
    /// Hasta cuándo no se admite otro (ms de época).
    pub until: u64,
}

/// La espera más larga entre dos intentos.
const LONGEST: u64 = 15 * 60_000;

impl Tries {
    pub fn wait_ms(&self, now: u64) -> u64 {
        // Nunca más de 15 minutos, aunque el reloj haya retrocedido.
        self.until.saturating_sub(now).min(LONGEST)
    }

    /// Recién leídos: si el reloj retrocedió, la espera acaba dentro de 15
    /// minutos y no cuando vuelva a llegar a aquella hora.
    pub fn settle(self, now: u64) -> Tries {
        Tries {
            until: self.until.min(now + LONGEST),
            ..self
        }
    }

    pub fn fail(&mut self, now: u64) {
        self.failed = self.failed.saturating_add(1);
        if self.failed >= 5 {
            let wait = 30_000u64 << (self.failed - 5).min(5);
            self.until = now + wait.min(LONGEST);
        }
    }
}

/// Lo que guarda el Administrador de credenciales, en una línea:
/// «huella;bloqueada=0;fallos=0;hasta=0». La marca y los fallos van con la
/// huella para que no dependan de un archivo que se puede borrar o que no se
/// dejó escribir. Sin `Debug`: nada de esto va a un registro.
#[derive(Clone, PartialEq, Eq)]
pub struct Saved {
    pub hash: String,
    /// DisCol se cerró con la pantalla puesta.
    pub locked: bool,
    pub tries: Tries,
}

impl Saved {
    pub fn new(hash: String) -> Saved {
        Saved {
            hash,
            locked: false,
            tries: Tries::default(),
        }
    }

    /// Una marca que no se entiende cuenta como bloqueada.
    pub fn parse(s: &str) -> Saved {
        let mut parts = s.trim().split(';');
        let mut saved = Saved::new(parts.next().unwrap_or_default().to_owned());
        for (k, v) in parts.filter_map(|p| p.split_once('=')) {
            match k {
                "bloqueada" => saved.locked = v != "0",
                "fallos" => saved.tries.failed = v.parse().unwrap_or(u32::MAX),
                "hasta" => saved.tries.until = v.parse().unwrap_or(u64::MAX),
                _ => {}
            }
        }
        saved
    }

    pub fn to_text(&self) -> String {
        [
            self.hash.clone(),
            format!("bloqueada={}", u8::from(self.locked)),
            format!("fallos={}", self.tries.failed),
            format!("hasta={}", self.tries.until),
        ]
        .join(";")
    }
}

/// Lo que se le puede pedir a DisCol desde fuera de la pantalla de bloqueo:
/// la bandeja, los atajos globales, un aviso, el timbre u otra copia que se
/// abre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Unlock,
    /// «¿Olvidaste el PIN?»: cierra la sesión.
    Forgot,
    /// Silenciar y hablar pulsando.
    Mic,
    HangUp,
    /// Solo la voz, con la cámara apagada.
    Answer,
    Decline,
    Panic,
    Music,
    /// Traer la ventana, que enseña la pantalla, o esconderla.
    Show,
    /// Cerrar DisCol: al volver sigue bloqueado.
    Quit,
    /// Todo lo demás.
    Other,
}

/// Bloqueado se niega todo salvo esta lista.
pub fn allows(locked: bool, act: Act) -> bool {
    !locked
        || matches!(
            act,
            Act::Unlock
                | Act::Forgot
                | Act::Mic
                | Act::HangUp
                | Act::Answer
                | Act::Decline
                | Act::Panic
                | Act::Music
                | Act::Show
                | Act::Quit
        )
}

/// Lo que se enseña de un aviso con la pantalla puesta: ni texto ni autor
/// salvo que se haya activado.
pub fn notice<'a>(
    locked: bool,
    show_text: bool,
    title: &'a str,
    body: &'a str,
) -> Option<(&'a str, &'a str)> {
    (!locked || show_text).then_some((title, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_digits() {
        for pin in ["", "123", "12a4", "1234567890123", "１２３４", " 1234"] {
            assert!(!valid(pin), "{pin}");
            assert!(hash_with(pin, 10).is_none());
        }
        assert!(valid("0000") && valid("123456789012"));
    }

    #[test]
    fn the_pin_is_not_in_the_hash_and_opens_only_itself() {
        let (a, b) = (
            hash_with("4821", 1000).unwrap(),
            hash_with("4821", 1000).unwrap(),
        );
        assert_ne!(a, b, "cada huella lleva su sal");
        assert!(verify("4821", &a) && verify("4821", &b));
        assert!(!verify("4822", &a) && !verify("", &a));
        assert!(a.starts_with("1$1000$") && a.len() == 7 + 32 + 1 + 64);
    }

    #[test]
    fn broken_hashes_never_open() {
        let good = hash_with("4821", 10).unwrap();
        for s in [
            String::new(),
            "1$10$00$00".into(),
            good.replace("1$10", "2$10"),
            good.replace("1$10", "1$0"),
            good.replace("1$10", "1$4000000000"),
            format!("{good}$x"),
            good[..good.len() - 1].to_owned(),
            good[..good.len() - 2].to_owned() + "ñ",
        ] {
            assert!(!verify("4821", &s), "{s}");
        }
    }

    #[test]
    fn repeated_failures_wait_longer() {
        let mut t = Tries::default();
        for _ in 0..4 {
            t.fail(1000);
        }
        assert_eq!(t.wait_ms(1000), 0);
        t.fail(1000);
        assert_eq!(t.wait_ms(1000), 30_000);
        t.fail(1000);
        assert_eq!(t.wait_ms(1000), 60_000);
        for _ in 0..50 {
            t.fail(1000);
        }
        assert_eq!(t.wait_ms(1000), 900_000);
        assert_eq!(t.wait_ms(2_000_000), 0);
        assert_eq!(t.wait_ms(0), 900_000);
    }

    #[test]
    fn the_lock_and_the_failures_travel_with_the_hash() {
        let mut s = Saved::new(hash_with("4821", 10).unwrap());
        assert!(!s.locked && s.tries == Tries::default());
        for _ in 0..5 {
            s.tries.fail(1000);
        }
        s.locked = true;
        let back = Saved::parse(&s.to_text());
        assert!(back == s && verify("4821", &back.hash));
        assert_eq!(back.tries.wait_ms(1000), 30_000);
        // Solo la huella, como se guardaba antes.
        assert!(Saved::parse(&s.hash) == Saved::new(s.hash.clone()));
    }

    #[test]
    fn a_broken_record_stays_shut() {
        let s = Saved::parse("1$x;bloqueada=quizá;fallos=muchos;hasta=nunca;otra;=");
        assert!(s.locked && !verify("4821", &s.hash));
        let mut t = s.tries.settle(1000);
        assert_eq!(t.wait_ms(1000), LONGEST);
        assert_eq!(t.wait_ms(1000 + LONGEST), 0, "se acaba");
        t.fail(5);
        assert_eq!(t.wait_ms(5), LONGEST);
    }

    #[test]
    fn locked_only_the_short_list_passes() {
        use Act::*;
        let short = [
            Unlock, Forgot, Mic, HangUp, Answer, Decline, Panic, Music, Show, Quit,
        ];
        for act in short {
            assert!(allows(true, act) && allows(false, act), "{act:?}");
        }
        assert!(!allows(true, Other) && allows(false, Other));
    }

    #[test]
    fn locked_notices_say_nothing_by_default() {
        assert_eq!(notice(true, false, "Ana", "hola"), None);
        assert_eq!(notice(true, true, "Ana", "hola"), Some(("Ana", "hola")));
        assert_eq!(notice(false, false, "Ana", "hola"), Some(("Ana", "hola")));
    }
}
