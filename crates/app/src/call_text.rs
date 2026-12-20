//! Texto de los mensajes de sistema de llamada (tipo 3) de un MD o grupo,
//! como los escribe Discord: «Llamada perdida de Ana.», «Ana inició una
//! llamada que duró 5 min.». Función pura, sin Slint ni Store: quien pinta
//! los mensajes de sistema le pasa lo que trae el campo `call` del mensaje.

use std::time::Duration;

/// Lo que dice el campo `call` de un mensaje de tipo 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallInfo {
    /// Escribimos nosotros el mensaje (iniciamos la llamada).
    pub mine: bool,
    /// Estamos en `call.participants` (entramos en algún momento).
    pub joined: bool,
    /// `ended_timestamp` menos la hora del mensaje; `None` si sigue en curso.
    pub lasted: Option<Duration>,
}

/// Texto de una línea para el mensaje de sistema. `author`: el nombre a
/// mostrar de quien inició la llamada.
pub fn call_message(author: &str, info: CallInfo) -> String {
    let author = author.trim();
    let author = if author.is_empty() {
        t!("Alguien")
    } else {
        author
    };
    match (info.mine, info.lasted) {
        (true, None) => t!("Iniciaste una llamada.").into(),
        (true, Some(d)) => tf!("Iniciaste una llamada que duró {}.", lasted(d)),
        // Terminó sin que entráramos: perdida.
        (false, Some(_)) if !info.joined => tf!("Llamada perdida de {}.", author),
        (false, None) => tf!("{} inició una llamada.", author),
        (false, Some(d)) => tf!("{} inició una llamada que duró {}.", author, lasted(d)),
    }
}

/// «unos segundos», «1 min», «5 min», «1 h», «2 h 5 min».
pub fn lasted(d: Duration) -> String {
    let mins = d.as_secs() / 60;
    if mins == 0 {
        return t!("unos segundos").into();
    }
    let (h, m) = (mins / 60, mins % 60);
    match (h, m) {
        (0, m) => tf!("{} min", m),
        (h, 0) => format!("{h} h"),
        (h, m) => tf!("{} h {} min", h, m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(mine: bool, joined: bool, secs: Option<u64>) -> CallInfo {
        CallInfo {
            mine,
            joined,
            lasted: secs.map(Duration::from_secs),
        }
    }

    #[test]
    fn call_messages_read_like_discord() {
        assert_eq!(
            call_message("Ana", info(false, false, Some(300))),
            "Llamada perdida de Ana."
        );
        assert_eq!(
            call_message("Ana", info(false, true, Some(300))),
            "Ana inició una llamada que duró 5 min."
        );
        assert_eq!(
            call_message("Ana", info(false, false, None)),
            "Ana inició una llamada."
        );
        assert_eq!(
            call_message("Yo", info(true, true, None)),
            "Iniciaste una llamada."
        );
        // Una llamada nuestra que nadie cogió no es «perdida» para nosotros.
        assert_eq!(
            call_message("Yo", info(true, true, Some(20))),
            "Iniciaste una llamada que duró unos segundos."
        );
        assert_eq!(
            call_message("  ", info(false, false, Some(1))),
            "Llamada perdida de Alguien."
        );
    }

    #[test]
    fn durations_are_short() {
        let s = |secs| lasted(Duration::from_secs(secs));
        assert_eq!(s(0), "unos segundos");
        assert_eq!(s(59), "unos segundos");
        assert_eq!(s(60), "1 min");
        assert_eq!(s(59 * 60 + 59), "59 min");
        assert_eq!(s(3600), "1 h");
        assert_eq!(s(2 * 3600 + 5 * 60), "2 h 5 min");
    }
}
