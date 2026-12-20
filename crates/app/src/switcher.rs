//! Buscador rápido (Ctrl+K): puntuación difusa y orden de resultados.
//!
//! Lógica pura, sin Slint ni Store: la interfaz construye las entradas al
//! abrir el diálogo y llama a `search` en cada pulsación.

use std::collections::VecDeque;

/// Resultados mostrados como máximo.
pub const MAX_RESULTS: usize = 50;
/// Conversaciones recientes recordadas.
pub const MAX_RECENT: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Server,
    Text,
    Voice,
    Thread,
    Dm,
    Group,
    User,
}

impl Kind {
    /// Nombre que entiende la vista (`SuggestItem.kind`).
    pub fn name(self) -> &'static str {
        match self {
            Kind::Server => "server",
            Kind::Text => "text",
            Kind::Voice => "voice",
            Kind::Thread => "thread",
            Kind::Dm => "dm",
            Kind::Group => "group",
            Kind::User => "user",
        }
    }

    /// Conversaciones que se pueden abrir y recordar como recientes.
    pub fn is_conversation(self) -> bool {
        matches!(self, Kind::Text | Kind::Thread | Kind::Dm | Kind::Group)
    }
}

/// Prefijo opcional de la búsqueda.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// `#`: canales de texto, de voz e hilos.
    Channels,
    /// `@`: personas (MD y usuarios conocidos).
    People,
    /// `*`: servidores.
    Servers,
}

impl Filter {
    pub fn accepts(self, kind: Kind) -> bool {
        match self {
            Filter::Channels => matches!(kind, Kind::Text | Kind::Voice | Kind::Thread),
            Filter::People => matches!(kind, Kind::Dm | Kind::User),
            Filter::Servers => kind == Kind::Server,
        }
    }
}

/// Algo que el buscador puede abrir.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    /// Servidor, canal o usuario según `kind`.
    pub id: u64,
    pub name: String,
    /// Servidor del canal (vacío en MD y servidores).
    pub context: String,
}

/// Separa el prefijo (`#`, `@`, `*`) del texto buscado.
pub fn split_query(query: &str) -> (Option<Filter>, &str) {
    let q = query.trim_start();
    let filter = match q.chars().next() {
        Some('#') => Filter::Channels,
        Some('@') => Filter::People,
        Some('*') => Filter::Servers,
        _ => return (None, q.trim_end()),
    };
    (Some(filter), q[1..].trim())
}

/// Minúsculas y sin tildes.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

fn is_separator(c: char) -> bool {
    !c.is_alphanumeric()
}

/// Cuánto se parece `name` a `query` (ya plegada con `fold`); mayor es
/// mejor, `None` si no coincide. Orden: igual, prefijo, prefijo de una
/// palabra, contiene, y por último las letras en orden (subsecuencia),
/// donde puntúan más las que siguen juntas o empiezan palabra.
pub fn score(query: &str, name: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    let n = fold(name);
    // Los nombres cortos ganan a igualdad de tipo de coincidencia.
    let short = 50u32.saturating_sub(u32::try_from(n.chars().count()).unwrap_or(u32::MAX));
    if n == query {
        return Some(1000);
    }
    if n.starts_with(query) {
        return Some(800 + short);
    }
    let word_start = n
        .char_indices()
        .filter(|&(i, _)| i > 0 && n[..i].chars().next_back().is_some_and(is_separator))
        .any(|(i, _)| n[i..].starts_with(query));
    if word_start {
        return Some(600 + short);
    }
    if n.contains(query) {
        return Some(400 + short);
    }
    subsequence(query, &n).map(|s| 100 + s.min(250))
}

/// Letras de `query` en orden dentro de `name` (ambas plegadas): +3 si
/// la letra empieza palabra, +3 si sigue a la anterior; −1 por letra
/// saltada (como mucho −3 por hueco).
fn subsequence(query: &str, name: &str) -> Option<u32> {
    let mut bonus: i64 = 0;
    let mut prev: Option<usize> = None;
    let mut chars = name.chars();
    let mut before: Option<char> = None;
    let mut pos = 0usize;
    for q in query.chars() {
        loop {
            let c = chars.next()?;
            let start = before.is_none_or(is_separator);
            before = Some(c);
            pos += 1;
            if c == q {
                if start {
                    bonus += 5;
                }
                match prev {
                    Some(p) if p + 1 == pos => bonus += 3,
                    Some(p) => bonus -= i64::try_from(pos - p - 1).unwrap_or(0).min(3),
                    None => {}
                }
                prev = Some(pos);
                break;
            }
        }
    }
    Some(u32::try_from(bonus.max(0)).unwrap_or(0))
}

/// Índices de `entries` que mostrar, como mucho `limit`. Sin texto: las
/// conversaciones recientes (más reciente primero) y, detrás, las demás
/// conversaciones en su orden; con prefijo y sin texto, las de ese tipo.
/// Con texto: por puntuación; un reciente gana a igualdad.
pub fn search(entries: &[Entry], query: &str, recent: &[u64], limit: usize) -> Vec<usize> {
    let (filter, text) = split_query(query);
    let accepts = |e: &Entry| filter.is_none_or(|f| f.accepts(e.kind));
    let recency = |e: &Entry| {
        if !e.kind.is_conversation() {
            return None;
        }
        recent.iter().position(|&r| r == e.id)
    };
    let q = fold(text);
    if q.is_empty() {
        let mut out: Vec<(usize, usize)> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| accepts(e) && (filter.is_some() || e.kind.is_conversation()))
            .map(|(i, e)| (recency(e).unwrap_or(usize::MAX), i))
            .collect();
        out.sort_unstable();
        return out.into_iter().take(limit).map(|(_, i)| i).collect();
    }
    let mut out: Vec<(u32, usize, usize)> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| accepts(e))
        .filter_map(|(i, e)| {
            let s = score(&q, &e.name)?;
            let rec = recency(e);
            // Un reciente sube un poco, sin pasar a una coincidencia mejor.
            let s = s + rec.map_or(0, |r| 40u32.saturating_sub(u32::try_from(r).unwrap_or(40)));
            Some((s, rec.unwrap_or(usize::MAX), i))
        })
        .collect();
    out.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    out.into_iter().take(limit).map(|(_, _, i)| i).collect()
}

/// Conversaciones abiertas hace poco, la más reciente primero.
#[derive(Debug, Default, Clone)]
pub struct Recent(VecDeque<u64>);

impl Recent {
    pub fn visit(&mut self, id: u64) {
        self.0.retain(|&x| x != id);
        self.0.push_front(id);
        self.0.truncate(MAX_RECENT);
    }

    pub fn ids(&self) -> Vec<u64> {
        self.0.iter().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(kind: Kind, id: u64, name: &str) -> Entry {
        Entry {
            kind,
            id,
            name: name.into(),
            context: String::new(),
        }
    }

    #[test]
    fn prefixes_pick_a_kind() {
        assert_eq!(split_query("#gen"), (Some(Filter::Channels), "gen"));
        assert_eq!(split_query(" @ ana "), (Some(Filter::People), "ana"));
        assert_eq!(split_query("*rust"), (Some(Filter::Servers), "rust"));
        assert_eq!(split_query(" hola "), (None, "hola"));
        assert_eq!(split_query("#"), (Some(Filter::Channels), ""));
    }

    #[test]
    fn accents_and_case_are_ignored() {
        assert!(score(&fold("ANDRES"), "Andrés").is_some());
        assert!(score(&fold("canción"), "cancion-del-dia").is_some());
        assert_eq!(fold("ÑANDÚ"), "nandu");
    }

    #[test]
    fn match_kinds_rank_in_order() {
        let exact = score("rust", "rust").unwrap();
        let prefix = score("rust", "rust-es").unwrap();
        let word = score("rust", "aprende-rust").unwrap();
        let inside = score("rust", "trusty").unwrap();
        let fuzzy = score("rst", "rust").unwrap();
        assert!(exact > prefix && prefix > word && word > inside && inside > fuzzy);
        assert_eq!(score("xyz", "rust"), None);
        assert_eq!(score("tsur", "rust"), None);
    }

    #[test]
    fn fuzzy_prefers_word_starts_and_runs() {
        // «gd» → «general-dudas» (dos inicios de palabra) antes que «grado».
        assert!(score("gd", "general-dudas").unwrap() > score("gd", "grado").unwrap());
        assert!(score("gen", "general").unwrap() > score("gen", "g-e-n").unwrap());
    }

    #[test]
    fn shorter_names_win_ties() {
        assert!(score("gen", "general").unwrap() > score("gen", "general-largo").unwrap());
    }

    #[test]
    fn filters_and_order() {
        let entries = vec![
            e(Kind::Server, 1, "Rustaceos"),
            e(Kind::Text, 2, "rust"),
            e(Kind::Voice, 3, "Rust en voz"),
            e(Kind::Dm, 4, "Rusty"),
            e(Kind::User, 5, "Ana"),
            e(Kind::Thread, 6, "dudas de rust"),
        ];
        // Igual, luego prefijos (el nombre más corto antes) y el hilo.
        assert_eq!(search(&entries, "rust", &[], 50), [1, 3, 0, 2, 5]);
        assert_eq!(search(&entries, "#rust", &[], 50), [1, 2, 5]);
        assert_eq!(search(&entries, "*ru", &[], 50), [0]);
        assert_eq!(search(&entries, "@a", &[], 50), [4]);
        assert_eq!(search(&entries, "rust", &[], 2).len(), 2);
    }

    #[test]
    fn empty_query_lists_recent_conversations_first() {
        let entries = vec![
            e(Kind::Server, 1, "S"),
            e(Kind::Text, 2, "a"),
            e(Kind::Dm, 3, "b"),
            e(Kind::Text, 4, "c"),
            e(Kind::Voice, 5, "v"),
        ];
        // Sin texto: solo conversaciones, recientes delante.
        assert_eq!(search(&entries, "", &[4, 3], 50), [3, 2, 1]);
        // Con prefijo y sin texto: todo lo de ese tipo.
        assert_eq!(search(&entries, "#", &[4], 50), [3, 1, 4]);
        assert_eq!(search(&entries, "*", &[], 50), [0]);
    }

    #[test]
    fn recent_breaks_ties() {
        let entries = vec![e(Kind::Text, 1, "general"), e(Kind::Text, 2, "general")];
        assert_eq!(search(&entries, "gen", &[2], 50), [1, 0]);
    }

    #[test]
    fn recent_is_bounded_and_moves_to_front() {
        let mut r = Recent::default();
        for id in 0..30 {
            r.visit(id);
        }
        r.visit(15);
        let ids = r.ids();
        assert_eq!(ids.len(), MAX_RECENT);
        assert_eq!(ids[0], 15);
        assert_eq!(ids.iter().filter(|&&x| x == 15).count(), 1);
    }
}
