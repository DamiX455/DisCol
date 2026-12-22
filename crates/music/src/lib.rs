//! Modelos independientes del escritorio. Los identificadores nunca son URL arbitrarias.
pub mod api;
pub mod oauth;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Track {
    pub kind: String,
    pub id: String,
    pub title: String,
    pub artist: String,
    pub duration: u64,
    pub art: String,
}
pub fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn field(v: &Value) -> String {
    v.as_str().unwrap_or_default().chars().take(256).collect()
}
impl Track {
    pub fn activity(&self, start: u64) -> Value {
        let mut a = json!({
            "type": 2, "name": "Spotify", "details": self.title,
            "state": self.artist, "timestamps": {"start": start}
        });
        if self.duration > 0 {
            a["timestamps"]["end"] = json!(start.saturating_add(self.duration));
        }
        a
    }
}
pub fn spotify(v: &Value) -> Option<Track> {
    let id = field(&v["id"]);
    valid(&id).then(|| Track {
        id,
        title: field(&v["name"]),
        artist: field(&v["artists"][0]["name"]),
        duration: v["duration_ms"].as_u64().unwrap_or_default().min(86400000),
        art: field(
            &(if v["images"].is_array() {
                &v["images"]
            } else {
                &v["album"]["images"]
            })
            .as_array()
            .and_then(|a| a.last())
            .unwrap_or(&Value::Null)["url"],
        ),
        ..Track::default()
    })
}
pub fn playback(v: &Value) -> (bool, bool, u64, Option<Track>) {
    let playing = v["is_playing"] == true;
    let ad = v["currently_playing_type"] == "ad";
    (
        playing,
        ad,
        v["progress_ms"].as_u64().unwrap_or_default().min(86400000),
        if ad { None } else { spotify(&v["item"]) },
    )
}
pub fn lrc(text: &str) -> Vec<(u64, String)> {
    let mut lines = Vec::new();
    for mut line in text.lines() {
        let mut times = Vec::new();
        while let Some((stamp, rest)) = line.strip_prefix('[').and_then(|s| s.split_once(']')) {
            line = rest;
            if let Some((m, s)) = stamp.split_once(':')
                && let (Ok(m), Ok(s)) = (m.parse::<u16>(), s.parse::<f64>())
                && (0.0..60.0).contains(&s)
            {
                times.push(m as u64 * 60000 + (s * 1000.).round() as u64);
            }
        }
        for t in times {
            if lines.len() == 512 {
                break;
            }
            lines.push((t, line.trim().chars().take(256).collect()));
        }
    }
    lines.sort_by_key(|l| l.0);
    lines
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn track_activity() {
        let s = spotify(
            &json!({"id":"abc","name":"Sol","artists":[{"name":"Luz"}],"duration_ms":1234}),
        )
        .unwrap();
        assert_eq!(s.artist, "Luz");
        assert_eq!(s.activity(100)["timestamps"]["end"], 1334);
        assert_eq!(s.activity(100)["type"], 2);
        assert!(spotify(&json!({"id":"../bad"})).is_none());
    }
    #[test]
    fn ad_without_item() {
        assert_eq!(
            playback(&json!({"is_playing":true,"currently_playing_type":"ad"})),
            (true, true, 0, None)
        );
        assert!(!playback(&Value::Null).1);
    }
    #[test]
    fn synced() {
        assert_eq!(
            lrc("[ar:A]\n[00:04.25][00:01.005]Hola"),
            vec![(1005, "Hola".into()), (4250, "Hola".into())]
        );
    }
}
