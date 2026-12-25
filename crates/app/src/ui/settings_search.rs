//! El buscador de Ajustes: por nombre y por sinónimos, sin acentos.

use crate::switcher::fold;

/// Como mucho esto en la lista.
const MAX: usize = 30;

/// Índices de `entries` (nombre, sinónimos) que responden a `query`, los
/// mejores primero: cada palabra tiene que empezar alguna palabra del nombre
/// o de los sinónimos («ram» no está en «herramientas»). Manda el nombre
/// igual, luego el que empieza así, luego el que lo tiene en el nombre.
/// A igualdad, el orden del índice.
pub fn rank(query: &str, entries: &[(&str, &str)]) -> Vec<i32> {
    let query = fold(query.trim());
    let words: Vec<(&str, &str)> = parts(&query).map(|w| (w, singular(w))).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let has = |text: &str| {
        words
            .iter()
            .all(|(w, s)| parts(text).any(|p| p.starts_with(w) || p.starts_with(s)))
    };
    let mut found: Vec<(u8, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, (name, more))| {
            let name = fold(name);
            let score = if name == query {
                0
            } else if name.starts_with(&query) {
                1
            } else if has(&name) {
                2
            } else if has(&format!("{name} {}", fold(more))) {
                3
            } else {
                return None;
            };
            Some((score, i))
        })
        .collect();
    found.sort_unstable();
    found.into_iter().take(MAX).map(|(_, i)| i as i32).collect()
}

fn parts(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
}

/// «notificaciones» encuentra «notificación»; «colores», «color».
fn singular(word: &str) -> &str {
    if word.len() > 4 {
        word.strip_suffix("es")
            .or_else(|| word.strip_suffix('s'))
            .unwrap_or(word)
    } else {
        word
    }
}

#[cfg(test)]
mod tests {
    use super::rank;

    const INDEX: [(&str, &str); 6] = [
        (
            "Notificaciones de escritorio",
            "avisos de Windows menciones",
        ),
        ("Sonido de notificaciones", "silenciar avisos"),
        ("Micrófono", "entrada voz dispositivo"),
        ("Supresión de ruido", "ventilador teclado fondo"),
        (
            "Reducir movimiento",
            "animaciones quieto mareo accesibilidad",
        ),
        ("Daltonismo", "protanopia deuteranopia ceguera al color"),
    ];

    #[test]
    fn finds_by_name_and_synonym_without_accents() {
        assert_eq!(rank("microfono", &INDEX), [2]);
        assert_eq!(rank("MICRÓFONO", &INDEX), [2]);
        assert_eq!(rank("ventilador", &INDEX), [3]);
        assert_eq!(rank("mareo", &INDEX), [4]);
        assert_eq!(rank("supresion ventilador", &INDEX), [3]);
        assert!(rank("impresora", &INDEX).is_empty());
        // Por el principio de palabra, no en medio de ella.
        let inside = [("Herramientas de adjuntos", ""), ("Memoria", "RAM")];
        assert_eq!(rank("ram", &inside), [1]);
        assert_eq!(rank("ctrl+k", &[("Acciones en Ctrl+K", "")]), [0]);
    }

    #[test]
    fn plurals_and_order() {
        // El que empieza así va antes que el que solo lo contiene.
        assert_eq!(rank("notificacion", &INDEX), [0, 1]);
        assert_eq!(rank("notificaciones", &INDEX), [0, 1]);
        assert_eq!(rank("sonido", &INDEX), [1]);
        assert_eq!(rank("aviso", &INDEX), [0, 1]);
        // En el nombre antes que en los sinónimos.
        let order = [
            ("Fondo", "imagen"),
            ("Elegir imagen", ""),
            ("Imagen de perfil", ""),
        ];
        assert_eq!(rank("imagen", &order), [2, 1, 0]);
        assert_eq!(rank("colores", &INDEX), [5]);
        assert_eq!(rank("animación", &INDEX), [4]);
    }

    #[test]
    fn empty_query_and_cap() {
        assert!(rank("", &INDEX).is_empty());
        assert!(rank("   ", &INDEX).is_empty());
        let many = vec![("Opción", ""); 100];
        let found = rank("opcion", &many);
        assert_eq!(found.len(), 30);
        assert_eq!(found[..3], [0, 1, 2]);
    }
}
