//! Lógica de la música, sin ventanas: estado del reproductor, letra y karaoke.
pub mod api;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub duration: u64,
    pub art: String,
}
/// Un identificador de vídeo de YouTube: siempre once caracteres.
pub fn video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
impl Track {
    pub fn link(&self) -> Option<String> {
        video_id(&self.id).then(|| format!("https://music.youtube.com/watch?v={}", self.id))
    }
    pub fn activity(&self, start: u64) -> Value {
        let mut a = json!({
            "type": 2, "name": "YouTube Music", "details": self.title,
            "state": self.artist, "timestamps": {"start": start}
        });
        if self.duration > 0 {
            a["timestamps"]["end"] = json!(start.saturating_add(self.duration));
        }
        a
    }
}

/// Lo que se lee del reproductor de la página oficial.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct State {
    pub track: Option<Track>,
    pub playing: bool,
    pub ad: bool,
    pub at: u64,
    pub volume: u8,
}
/// Todo llega de una página web: se recorta y se valida cada campo.
pub fn state(raw: &str) -> Option<State> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let field = |k: &str, n: usize| -> String {
        v[k].as_str()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(n)
            .collect()
    };
    let ms = |k: &str| (v[k].as_f64().unwrap_or(0.).clamp(0., 86400.) * 1000.).round() as u64;
    let ad = v["ad"] == true;
    let id = v["id"]
        .as_str()
        .filter(|id| video_id(id))
        .unwrap_or_default();
    let title = field("title", 256);
    let track = (!ad && !title.is_empty()).then(|| Track {
        id: id.into(),
        title,
        artist: field("artist", 256),
        duration: ms("d"),
        art: field("art", 1024),
    });
    Some(State {
        track,
        playing: v["p"] == false && v["d"].is_number(),
        ad,
        at: ms("t"),
        volume: (v["v"].as_f64().unwrap_or(1.).clamp(0., 1.) * 100.).round() as u8,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Line {
    pub at: u64,
    pub text: String,
    /// Momento de cada palabra y byte donde empieza, si la letra los trae.
    pub words: Vec<(u64, usize)>,
}
fn stamp(s: &str) -> Option<u64> {
    let (m, s) = s.split_once(':')?;
    let (m, s) = (m.parse::<u16>().ok()?, s.parse::<f64>().ok()?);
    (0.0..60.0)
        .contains(&s)
        .then(|| m as u64 * 60000 + (s * 1000.).round() as u64)
}
pub fn lrc(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    for mut line in text.lines() {
        if lines.len() == 512 {
            break;
        }
        let mut times = Vec::new();
        while let Some((s, rest)) = line.strip_prefix('[').and_then(|s| s.split_once(']')) {
            line = rest;
            if times.len() < 512 {
                times.extend(stamp(s));
            }
        }
        if times.is_empty() {
            continue;
        }
        let (mut out, mut words) = (String::new(), Vec::<(u64, usize)>::new());
        let mut rest = line.trim();
        while let Some(i) = rest.find('<')
            && let Some(j) = rest[i..].find('>')
        {
            out.push_str(&rest[..i]);
            match stamp(&rest[i + 1..i + j]) {
                Some(t) if times.len() == 1 && out.len() < 256 * 4 => {
                    // Si no hubo texto entre marcas, manda la última.
                    if words.last().is_some_and(|w| w.1 == out.len()) {
                        words.pop();
                    }
                    words.push((t, out.len()));
                }
                Some(_) => {}
                None => out.push_str(&rest[i..=i + j]),
            }
            rest = &rest[i + j + 1..];
        }
        out.push_str(rest);
        let out: String = out.chars().take(256).collect();
        let out = out.trim_end();
        words.retain(|w| w.1 < out.len());
        for at in &times {
            if lines.len() == 512 {
                break;
            }
            lines.push(Line {
                at: *at,
                text: out.into(),
                words: std::mem::take(&mut words),
            });
        }
    }
    lines.sort_by_key(|l| l.at);
    lines
}

/// La línea que suena en `ms`, o ninguna antes de la primera.
pub fn current(lines: &[Line], ms: u64) -> Option<usize> {
    lines.partition_point(|l| l.at <= ms).checked_sub(1)
}

/// Un renglón del karaoke con el tramo en el que se colorea.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub from: u64,
    pub to: u64,
}
/// Reparte la línea `i` en renglones de unas `width` letras. Con tiempos por
/// palabra se usan; sin ellos se estima a ritmo de canto, sin pasar de la
/// línea siguiente.
pub fn rows(lines: &[Line], i: usize, width: usize) -> Vec<Row> {
    let Some(line) = lines.get(i) else {
        return vec![];
    };
    let count = line.text.chars().count();
    if count == 0 {
        return vec![];
    }
    let next = lines.get(i + 1).map_or(u64::MAX, |l| l.at);
    // Se cuenta desde lo último que tiene tiempo: la línea o su última palabra.
    let (last, byte) = line.words.last().copied().unwrap_or((line.at, 0));
    let rest = line.text[byte..].chars().count() as u64;
    let end = next
        .min(last.max(line.at) + 600 + rest * 110)
        .max(line.at + 1);
    let start = line
        .words
        .first()
        .map_or(line.at, |w| w.0.max(line.at))
        .min(end);
    // Momento en que toca el byte `b`.
    let time = |b: usize| -> u64 {
        let k = line.words.partition_point(|w| w.1 <= b);
        let (t0, b0) = if k > 0 { line.words[k - 1] } else { (start, 0) };
        let (t1, b1) = line.words.get(k).copied().unwrap_or((end, line.text.len()));
        let (t0, t1) = (t0.min(end), t1.min(end).max(t0.min(end)));
        t0 + (t1 - t0) * (b.saturating_sub(b0)) as u64 / (b1.saturating_sub(b0)).max(1) as u64
    };
    let wanted = count.div_ceil(width.max(8));
    let target = count.div_ceil(wanted);
    let (mut out, mut from, mut used) = (Vec::new(), 0, 0);
    let mut push = |a: usize, b: usize| {
        let text = line.text[a..b].trim();
        if !text.is_empty() {
            out.push(Row {
                text: text.into(),
                from: time(a),
                to: time(b).max(time(a) + 1),
            });
        }
    };
    for (b, word) in line.text.split_inclusive(' ').scan(0, |at, w| {
        let b = *at;
        *at += w.len();
        Some((b, w))
    }) {
        let n = word.chars().count();
        if used > 0 && used + n > target + 4 {
            push(from, b);
            from = b;
            used = 0;
        }
        used += n;
    }
    push(from, line.text.len());
    out
}
/// Silencio cantado: cuánto falta para la próxima línea si es una pausa larga.
pub fn pause(lines: &[Line], ms: u64) -> Option<u64> {
    let i = current(lines, ms);
    let next = lines.get(i.map_or(0, |i| i + 1))?;
    let ended = i.is_none_or(|i| rows(lines, i, 32).last().is_none_or(|r| r.to <= ms));
    let left = next.at.saturating_sub(ms);
    (ended && left >= 3000).then_some(left)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn line(at: u64, text: &str) -> Line {
        Line {
            at,
            text: text.into(),
            words: vec![],
        }
    }
    #[test]
    fn page_state_is_checked() {
        let raw = r#"{"id":"dQw4w9WgXcQ","title":"Sol\n","artist":"Luz","t":12.5,"d":200,"p":false,"v":0.5}"#;
        let s = state(raw).unwrap();
        let t = s.track.clone().unwrap();
        assert_eq!(
            (t.title.as_str(), t.duration, s.at, s.volume),
            ("Sol", 200_000, 12_500, 50)
        );
        assert!(s.playing);
        assert_eq!(
            t.link().unwrap(),
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(t.activity(100)["timestamps"]["end"], 200_100);
        assert_eq!(t.activity(100)["name"], "YouTube Music");
        // Un anuncio nunca se presenta como canción.
        let ad = state(r#"{"title":"Compra","ad":true,"p":false,"d":15,"t":1}"#).unwrap();
        assert!(ad.ad && ad.track.is_none());
        // Sin nada cargado, con números imposibles o con otra cosa.
        assert!(!state(r#"{"t":null,"d":null,"p":null}"#).unwrap().playing);
        assert_eq!(state(r#"{"t":-4,"d":1e99}"#).unwrap().at, 0);
        assert!(state("null").unwrap().track.is_none());
        assert!(state("<html>").is_none());
        let bad = state(r#"{"id":"../../../x","title":"a"}"#)
            .unwrap()
            .track
            .unwrap();
        assert!(bad.link().is_none());
    }
    #[test]
    fn invalid_id_cannot_become_a_link_by_truncation() {
        let s = state(r#"{"id":"abcdefghijk-extra","title":"Sol"}"#).unwrap();
        assert!(s.track.unwrap().link().is_none());
    }

    #[test]
    fn word_offsets_follow_trimmed_text() {
        let lines = lrc("[00:01]sí  <00:02> <00:03>");
        assert_eq!(rows(&lines, 0, 32)[0].text, "sí");
        assert!(lines[0].words.is_empty());
    }

    #[test]
    fn repeated_word_stamps_use_one_slot_per_position() {
        let lines = lrc(&format!("[00:01]{}sol", "<00:02>".repeat(4096)));
        assert_eq!(lines[0].words, [(2000, 0)]);
    }

    #[test]
    fn synced() {
        assert_eq!(
            lrc("[ar:A]\n[00:04.25][00:01.005]Hola"),
            vec![line(1005, "Hola"), line(4250, "Hola")]
        );
        let l = lrc("[00:10.00]<00:10.00>Hola <00:11.00>sol");
        assert_eq!(l[0].text, "Hola sol");
        assert_eq!(l[0].words, vec![(10_000, 0), (11_000, 5)]);
        assert_eq!(lrc("[00:01.00]te <3 mucho>")[0].text, "te <3 mucho>");
    }
    #[test]
    fn current_line() {
        let l = [line(1000, "a"), line(3000, "b")];
        assert_eq!(
            [0, 1000, 2999, 9000].map(|t| current(&l, t)),
            [None, Some(0), Some(0), Some(1)]
        );
    }
    #[test]
    fn rows_cover_the_line_in_order() {
        let l = [
            line(
                1000,
                "una línea bastante larga que no cabe en un solo renglón",
            ),
            line(4000, "corta"),
        ];
        let r = rows(&l, 0, 24);
        assert!(r.len() >= 2);
        assert_eq!(
            r.iter()
                .map(|r| r.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            l[0].text
        );
        assert_eq!(r[0].from, 1000);
        assert!(r.windows(2).all(|w| w[0].to == w[1].from) && r.last().unwrap().to <= 4000);
        // La última línea no se arrastra hasta el final de la canción.
        assert_eq!(rows(&l, 1, 24)[0].to, 4000 + 600 + 5 * 110);
        assert!(rows(&l, 9, 24).is_empty());
        assert!(rows(&[line(0, "")], 0, 24).is_empty());
    }
    #[test]
    fn word_times_move_the_sweep() {
        let l = lrc("[00:10.00]<00:10.00>ayyyy <00:14.00>sí señor\n[00:20.00]fin");
        let r = rows(&l, 0, 8);
        assert_eq!((r[0].text.as_str(), r[0].from), ("ayyyy sí", 10_000));
        // «sí» empieza en el 14 y el segundo renglón sigue donde acaba este.
        assert!(r[0].to > 14_000 && r[0].to == r[1].from && r[1].to < 20_000);
    }
    #[test]
    fn long_gaps_are_announced() {
        let l = [line(10_000, "a"), line(30_000, "b"), line(31_000, "c")];
        assert_eq!(pause(&l, 2000), Some(8000));
        assert_eq!(pause(&l, 10_100), None);
        assert_eq!(pause(&l, 20_000), Some(10_000));
        assert_eq!(pause(&l, 28_000), None);
        assert_eq!(pause(&l, 40_000), None);
    }
}
