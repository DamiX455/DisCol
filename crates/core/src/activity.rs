//! Actividad propia: el juego en marcha, como actividad de la presencia (op 3).

use serde_json::{Value, json};

/// Caracteres de cada texto de una actividad (límite de Discord).
const MAX_TEXT: usize = 128;

fn clip(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect()
}

/// «Jugando a `name`» desde `start_ms`.
pub fn game(name: &str, start_ms: u64) -> Value {
    json!({
        "type": 0,
        "name": clip(name),
        "created_at": start_ms,
        "timestamps": {"start": start_ms},
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn game_text_is_clean_and_bounded() {
        let a = game(&format!("a\n{}", "b".repeat(300)), 5);
        assert_eq!(a["name"].as_str().unwrap().chars().count(), MAX_TEXT);
        assert_eq!(a["timestamps"]["start"], 5);
    }
}
