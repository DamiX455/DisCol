//! Modelos independientes del escritorio. Los identificadores nunca son URL arbitrarias.
pub mod api;
pub mod oauth;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Track {
    pub youtube: bool,
    pub list: bool,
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
    pub fn label(&self, playlist: &str) -> String {
        format!(
            "{} · {} · {}",
            if self.list {
                playlist
            } else if self.youtube {
                "YouTube"
            } else {
                "Spotify"
            },
            self.title,
            self.artist
        )
    }
    pub fn activity(&self, start: u64) -> Value {
        let service = if self.youtube {
            "YouTube Music"
        } else {
            "Spotify"
        };
        let mut a = json!({
            "type": 2, "name": service, "details": self.title,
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
            &v["album"]["images"]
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
pub fn youtube(v: &Value, list: bool) -> Option<Track> {
    let s = &v["snippet"];
    let id = field(if !s["resourceId"]["videoId"].is_null() {
        &s["resourceId"]["videoId"]
    } else if v["id"].is_object() {
        &v["id"]["videoId"]
    } else {
        &v["id"]
    });
    (valid(&id) && (list || id.len() == 11)).then(|| Track {
        youtube: true,
        list,
        id,
        title: field(&s["title"])
            .replace("&amp;", "&")
            .replace("&#39;", "'")
            .replace("&quot;", "\""),
        artist: field(if s["videoOwnerChannelTitle"].is_string() {
            &s["videoOwnerChannelTitle"]
        } else {
            &s["channelTitle"]
        }),
        art: field(&s["thumbnails"]["default"]["url"]),
        duration: iso_duration(&field(&v["contentDetails"]["duration"])),
    })
}
pub fn iso_duration(s: &str) -> u64 {
    let mut total = 0u64;
    let mut n = 0u64;
    for c in s.trim_start_matches("PT").chars() {
        if let Some(d) = c.to_digit(10) {
            n = (10 * n + d as u64).min(86400)
        } else {
            total += n * match c {
                'H' => 3600,
                'M' => 60,
                'S' => 1,
                _ => return 0,
            };
            n = 0;
        }
    }
    total.min(86400) * 1000
}

#[derive(Default)]
pub struct Queue {
    pub items: Vec<Track>,
    pub current: Option<usize>,
}
impl Queue {
    pub fn add(&mut self, t: Track) -> Result<usize, &'static str> {
        if self.items.len() >= 100 {
            return Err("La cola admite 100 pistas.");
        }
        self.items.push(t);
        Ok(self.items.len() - 1)
    }
    pub fn step(&self, next: bool) -> Option<usize> {
        let i = match (self.current, next) {
            (None, true) => 0,
            (Some(i), true) => i + 1,
            (Some(i), false) => i.checked_sub(1)?,
            _ => return None,
        };
        (i < self.items.len()).then_some(i)
    }
    pub fn remove(&mut self, i: usize) {
        if i >= self.items.len() {
            return;
        }
        self.items.remove(i);
        self.current = self
            .current
            .and_then(|c| if c >= i { c.checked_sub(1) } else { Some(c) });
    }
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
    fn parsers_and_queue() {
        let s = spotify(
            &json!({"id":"abc","name":"Sol","artists":[{"name":"Luz"}],"duration_ms":1234}),
        )
        .unwrap();
        assert_eq!(s.artist, "Luz");
        assert_eq!(s.activity(100)["timestamps"]["end"], 1334);
        assert_eq!(s.activity(100)["type"], 2);
        let y=youtube(&json!({"id":{"videoId":"abcdefghijk"},"snippet":{"title":"Luna"},"contentDetails":{"duration":"PT3M1S"}}),false).unwrap();
        assert_eq!(y.duration, 181000);
        assert!(y.youtube);
        let mut q = Queue::default();
        q.add(s).unwrap();
        q.add(y).unwrap();
        q.current = Some(0);
        assert!(q.items[q.step(true).unwrap()].youtube);
        q.remove(0);
        assert_eq!(q.step(true), Some(0));
        assert!(youtube(&json!({"id":"../bad"}), false).is_none());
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
