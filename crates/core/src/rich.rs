//! Actividad enriquecida de una presencia: lo que hace falta para pintar su
//! tarjeta (nombre, detalles, tiempos y carátula) y desde qué aparato está.
//! Solo se guarda de quien está haciendo algo.

use std::sync::Arc;

use compact_str::CompactString;
use serde::Deserialize;
use serde_json::Value;

/// Actividades guardadas de cada persona.
const MAX: usize = 3;
const MAX_TEXT: usize = 128;

/// Aparatos desde los que está conectada una persona (`client_status`).
pub const DESKTOP: u8 = 1;
pub const MOBILE: u8 = 2;
pub const WEB: u8 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rich {
    /// 0 jugando, 1 en directo, 2 escuchando, 3 viendo, 5 compitiendo.
    pub kind: u8,
    pub name: CompactString,
    pub details: CompactString,
    pub state: CompactString,
    /// Milisegundos Unix; 0: no se sabe.
    pub start_ms: u64,
    pub end_ms: u64,
    /// URL de la carátula ("" si no hay o no es de un sitio permitido).
    pub image: CompactString,
    /// `party.id` de quien escucha LilyMusic y deja seguirle; si no, "".
    pub party: CompactString,
}

/// Las actividades de alguien; `None` si no hace nada (sin memoria aparte).
pub type Riches = Option<Arc<[Rich]>>;

/// Estado de alguien en la lista de miembros o fuera de los servidores.
#[derive(Debug, Clone, PartialEq)]
pub struct Presence {
    /// "online" | "idle" | "dnd" | "offline"
    pub status: &'static str,
    /// [`DESKTOP`] | [`MOBILE`] | [`WEB`]
    pub platform: u8,
    /// Estado personalizado o actividad, en una línea.
    pub line: CompactString,
    pub rich: Riches,
}

/// Una actividad como la manda Discord. Lo que solo adorna (tiempos,
/// imagen) se lee aparte: si viene raro, no estropea lo demás.
#[derive(Deserialize)]
pub(crate) struct RawActivity {
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub name: Option<CompactString>,
    #[serde(default)]
    pub state: Option<CompactString>,
    #[serde(default)]
    pub details: Option<CompactString>,
    #[serde(default)]
    pub emoji: Option<RawEmoji>,
    #[serde(default)]
    timestamps: Value,
    #[serde(default)]
    assets: Value,
    #[serde(default)]
    party: Value,
    #[serde(default)]
    application_id: Value,
}

#[derive(Deserialize)]
pub(crate) struct RawEmoji {
    #[serde(default)]
    pub name: Option<CompactString>,
    #[serde(default)]
    pub id: Option<Value>,
}

/// Un entero, también si llega como texto; 0 si no lo es.
fn number(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_str()?.parse().ok())
        .unwrap_or_default()
}

pub(crate) fn clip(s: &str) -> CompactString {
    let line: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_TEXT)
        .collect();
    CompactString::from(line.trim())
}

impl Rich {
    fn read(a: &RawActivity) -> Option<Self> {
        let name = clip(a.name.as_deref()?);
        if a.kind == 4 || name.is_empty() {
            return None;
        }
        let text = |t: &Option<CompactString>| t.as_deref().map(clip).unwrap_or_default();
        Some(Self {
            kind: a.kind,
            name,
            details: text(&a.details),
            state: text(&a.state),
            start_ms: number(&a.timestamps["start"]),
            end_ms: number(&a.timestamps["end"]),
            image: ["large_image", "small_image"]
                .iter()
                .find_map(|k| {
                    crate::cdn::activity_image(a.assets[k].as_str()?, number(&a.application_id))
                })
                .unwrap_or_default()
                .into(),
            party: a.party["id"]
                .as_str()
                .filter(|id| id.starts_with("lily:") && id.len() <= MAX_TEXT && id.is_ascii())
                .unwrap_or_default()
                .into(),
        })
    }
}

pub(crate) fn riches(list: &[RawActivity]) -> Riches {
    let v: Vec<Rich> = list.iter().filter_map(Rich::read).take(MAX).collect();
    (!v.is_empty()).then(|| v.into())
}

/// Nuestras propias actividades, con la forma que se publica (op 3).
pub fn from_published(list: &[Value]) -> Vec<Rich> {
    list.iter()
        .filter_map(|v| Rich::read(&serde_json::from_value(v.clone()).ok()?))
        .collect()
}

/// `client_status`: {desktop|mobile|web: estado}.
pub(crate) fn platforms(v: &Value) -> u8 {
    [("desktop", DESKTOP), ("mobile", MOBILE), ("web", WEB)]
        .iter()
        .filter(|(k, _)| v[k].as_str().is_some_and(|s| s != "offline"))
        .fold(0, |all, (_, bit)| all | bit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(v: Value) -> Option<Rich> {
        Rich::read(&serde_json::from_value(v).unwrap())
    }

    #[test]
    fn a_song_has_cover_and_times() {
        let r = read(json!({
            "type": 2, "name": "Spotify", "details": "Canción", "state": "Uno; Dos",
            "timestamps": {"start": 1000, "end": "201000"},
            "assets": {"large_image": "spotify:ab12", "large_text": "Disco"}
        }))
        .unwrap();
        assert_eq!((r.start_ms, r.end_ms), (1000, 201_000));
        assert_eq!(r.image, "https://i.scdn.co/image/ab12");
        assert_eq!(
            (r.details.as_str(), r.state.as_str()),
            ("Canción", "Uno; Dos")
        );
    }

    #[test]
    fn only_a_lily_party_is_kept() {
        let song = |party: Value| {
            read(json!({"type": 2, "name": "LilyMusic", "details": "Tema", "party": party}))
                .unwrap()
                .party
        };
        assert_eq!(
            song(json!({"id": "lily:dj:audius:D7KyD"})),
            "lily:dj:audius:D7KyD"
        );
        assert_eq!(song(json!({"id": "spotify:123"})), "");
        assert_eq!(song(json!({"id": format!("lily:{}", "a".repeat(200))})), "");
        assert_eq!(song(json!(["x"])), "");
        assert_eq!(song(Value::Null), "");
    }

    #[test]
    fn odd_extras_do_not_lose_the_activity() {
        let r = read(json!({
            "type": 0, "name": "Tetris", "timestamps": null, "assets": ["x"],
            "application_id": 5
        }))
        .unwrap();
        assert_eq!((r.start_ms, r.image.as_str()), (0, ""));
        assert_eq!(read(json!({"type": 4, "name": "Custom Status"})), None);
        assert_eq!(read(json!({"type": 0, "name": "  "})), None);
        assert_eq!(read(json!({"type": 0})), None);
    }

    #[test]
    fn the_published_shape_reads_back() {
        let list = [crate::activity::game("Juego", 7000)];
        let r = from_published(&list);
        assert_eq!((r[0].name.as_str(), r[0].start_ms), ("Juego", 7000));
    }

    #[test]
    fn devices() {
        assert_eq!(
            platforms(&json!({"desktop": "idle", "web": "online"})),
            DESKTOP | WEB
        );
        assert_eq!(platforms(&json!({"mobile": "offline"})), 0);
        assert_eq!(platforms(&Value::Null), 0);
    }
}
