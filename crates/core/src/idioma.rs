//! Idioma de los textos que salen de Rust: español (el original), inglés y
//! portugués de Brasil. `t!("texto")` devuelve la traducción y
//! `tf!("hola, {}", nombre)` la traduce y rellena los huecos.
//!
//! La tabla (`idioma_tabla.rs`) la genera `tools/idiomas/idiomas.py`: una
//! sola cadena ordenada por el texto español y dónde empieza cada entrada.
//! No usa montón ni arranque: vive en el ejecutable. Lo que no está en la
//! tabla sale tal cual, en español.
//!
//! Los textos de los `.slint` no pasan por aquí: van con `@tr(…)`.

use std::fmt::{Display, Write};
use std::sync::atomic::{AtomicU8, Ordering};

use crate::idioma_tabla::{INICIOS, TEXTOS};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Idioma {
    #[default]
    Es,
    En,
    Pt,
}

impl Idioma {
    pub const TODOS: [Idioma; 3] = [Idioma::Es, Idioma::En, Idioma::Pt];

    /// El nombre de su carpeta en `crates/app/lang`; vacío para el original.
    pub fn carpeta(self) -> &'static str {
        match self {
            Idioma::Es => "",
            Idioma::En => "en",
            Idioma::Pt => "pt-BR",
        }
    }
}

static ACTUAL: AtomicU8 = AtomicU8::new(0);

pub fn actual() -> Idioma {
    Idioma::TODOS[usize::from(ACTUAL.load(Ordering::Relaxed)).min(2)]
}

/// Cambia el idioma de lo que se escriba desde ahora, en todos los hilos.
pub fn pon(i: Idioma) {
    ACTUAL.store(i as u8, Ordering::Relaxed);
}

/// Los tres textos de una entrada, en el orden de [`Idioma::TODOS`].
fn entrada(n: usize) -> [&'static str; 3] {
    let ini = INICIOS[n] as usize;
    let fin = INICIOS.get(n + 1).map_or(TEXTOS.len(), |i| *i as usize);
    let mut partes = TEXTOS[ini..fin].split('\0');
    [(); 3].map(|()| partes.next().unwrap_or(""))
}

/// `es` en `idioma`; el mismo texto si no está en la tabla.
pub fn en(idioma: Idioma, es: &str) -> &str {
    if idioma == Idioma::Es || es.is_empty() {
        return es;
    }
    let (mut a, mut b) = (0, INICIOS.len());
    while a < b {
        let m = (a + b) / 2;
        let e = entrada(m);
        match e[0].cmp(es) {
            std::cmp::Ordering::Equal => return e[idioma as usize],
            std::cmp::Ordering::Less => a = m + 1,
            std::cmp::Ordering::Greater => b = m,
        }
    }
    es
}

/// `es` en el idioma actual. Mejor por la macro [`t!`](crate::t).
pub fn t(es: &str) -> &str {
    en(actual(), es)
}

/// Un texto que ya se enseñó, en el idioma de ahora: sirve para los avisos
/// fijos que Rust dejó puestos en la ventana. `None` si no es de la tabla
/// (nombres, textos con huecos rellenos).
pub fn otra_vez(visto: &str) -> Option<&'static str> {
    if visto.is_empty() {
        return None;
    }
    (0..INICIOS.len())
        .map(entrada)
        .find(|e| e.contains(&visto))
        .map(|e| e[actual() as usize])
}

/// Rellena `{}` (por orden), `{0}`, `{1}`… y deja `{{` y `}}` como llaves.
pub fn formato(plantilla: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(plantilla.len() + 16 * args.len());
    let mut resto = plantilla;
    let mut turno = 0;
    while let Some(i) = resto.find(['{', '}']) {
        out.push_str(&resto[..i]);
        let llave = &resto[i..=i];
        resto = &resto[i + 1..];
        if let Some(r) = resto.strip_prefix(llave) {
            out.push_str(llave);
            resto = r;
        } else if llave == "{"
            && let Some((que, r)) = resto.split_once('}')
        {
            let n = que.parse().unwrap_or_else(|_| {
                turno += 1;
                turno - 1
            });
            if let Some(a) = args.get(n) {
                let _ = write!(out, "{a}");
            }
            resto = r;
        }
    }
    out.push_str(resto);
    out
}

/// El texto en el idioma actual.
#[macro_export]
macro_rules! t {
    ($es:expr) => {
        $crate::idioma::t($es)
    };
}

/// Como `format!`, con la plantilla en el idioma actual. Solo huecos `{}`:
/// un formato especial va como `format_args!("{:02}", x)`.
#[macro_export]
macro_rules! tf {
    ($es:expr $(, $arg:expr)* $(,)?) => {
        $crate::idioma::formato(
            $crate::idioma::t($es),
            &[$(&$arg as &dyn ::core::fmt::Display),*],
        )
    };
}

/// Fecha corta: `20/12/2026`, o `12/20/2026` en inglés.
pub fn fecha(y: i64, m: i64, d: i64) -> String {
    match actual() {
        Idioma::En => format!("{m:02}/{d:02}/{y}"),
        _ => format!("{d:02}/{m:02}/{y}"),
    }
}

/// Separador de miles y de decimales.
pub fn separadores() -> (char, char) {
    match actual() {
        Idioma::En => (',', '.'),
        _ => ('.', ','),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_complete() {
        let mut antes = "";
        for n in 0..INICIOS.len() {
            let e = entrada(n);
            assert!(n == 0 || antes < e[0], "desorden en «{}»", e[0]);
            assert!(e.iter().all(|x| !x.is_empty()), "falta algo en «{}»", e[0]);
            antes = e[0];
        }
    }

    #[test]
    fn looks_up_every_language_and_falls_back_to_spanish() {
        assert_eq!(en(Idioma::Es, "Colgar"), "Colgar");
        assert_eq!(en(Idioma::En, "Colgar"), "Disconnect");
        assert_eq!(en(Idioma::Pt, "Colgar"), "Desconectar");
        assert_eq!(en(Idioma::En, "esto no está"), "esto no está");
        // El idioma de partida es el español: las demás pruebas lo esperan.
        assert_eq!(actual(), Idioma::Es);
        assert_eq!(t!("Colgar"), "Colgar");
        assert_eq!(otra_vez("Disconnect"), Some("Colgar"));
        assert_eq!(otra_vez("Ana"), None);
    }

    #[test]
    fn fills_the_gaps_in_any_order() {
        assert_eq!(tf!("{} de {}", 1, "dos"), "1 de dos");
        let a: [&dyn Display; 2] = [&"a", &2];
        assert_eq!(formato("{1} y {0}", &a), "2 y a");
        assert_eq!(formato("{{{}}} {", &a), "{a} ");
        assert_eq!(formato("á}} {} fin", &a), "á} a fin");
    }
}
