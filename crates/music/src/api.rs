//! Letras de LRCLIB y carátulas. YouTube Music no se consulta desde aquí:
//! su página oficial se encarga de buscar, reproducir y mostrar anuncios.
use crate::Track;
use reqwest::{Client, RequestBuilder};
use serde_json::Value;
use url::Url;

pub type Result<T> = std::result::Result<T, &'static str>;
pub const NETWORK: &str = "No hay conexión con el servicio. Revisa la red y vuelve a intentarlo.";
pub const NO_LYRICS: &str = "No hay letra disponible.";

/// Lee como mucho `max` bytes de una respuesta correcta.
pub async fn read(req: RequestBuilder, max: usize) -> Result<Vec<u8>> {
    let mut r = req.send().await.map_err(|_| NETWORK)?;
    if r.status().as_u16() == 404 {
        return Err(NO_LYRICS);
    }
    if !r.status().is_success() {
        return Err(NETWORK);
    }
    let mut data = Vec::new();
    while let Some(part) = r.chunk().await.map_err(|_| NETWORK)? {
        if data.len() + part.len() > max {
            return Err(NETWORK);
        }
        data.extend_from_slice(&part);
    }
    Ok(data)
}

fn lyrics_url(t: &Track) -> Option<Url> {
    let mut url = Url::parse("https://lrclib.net/api/search").ok()?;
    url.query_pairs_mut()
        .append_pair("track_name", &clean(&t.title))
        .append_pair("artist_name", first_artist(&t.artist));
    Some(url)
}
/// «Tema (Official Video) [4K]» → «Tema». Las letras se guardan sin adornos.
fn clean(title: &str) -> String {
    let mut out = title.to_owned();
    for (a, b) in [('(', ')'), ('[', ']')] {
        while let Some(i) = out.find(a)
            && let Some(j) = out[i..].find(b)
        {
            let inside = out[i..i + j].to_lowercase();
            let noise = [
                "official", "oficial", "video", "lyric", "letra", "audio", "4k", "hd",
            ];
            if !noise.iter().any(|n| inside.contains(n)) {
                break;
            }
            out.replace_range(i..=i + j, "");
        }
    }
    let out = out.trim();
    if out.is_empty() { title.trim() } else { out }.to_owned()
}
fn first_artist(artist: &str) -> &str {
    artist
        .split([',', '•', '&'])
        .next()
        .unwrap_or_default()
        .trim()
}
/// La mejor letra: primero sincronizada y de la misma duración.
fn choose(v: &Value, seconds: u64) -> Option<(String, bool)> {
    let far = |x: &Value| (x["duration"].as_f64().unwrap_or(1e6) - seconds as f64).abs();
    for (key, synced, limit) in [("syncedLyrics", true, 4.), ("plainLyrics", false, 15.)] {
        let best = v
            .as_array()?
            .iter()
            .filter(|x| x[key].as_str().is_some_and(|s| !s.is_empty()) && far(x) <= limit)
            .min_by(|a, b| far(a).total_cmp(&far(b)));
        if let Some(x) = best {
            return Some((x[key].as_str()?.to_owned(), synced));
        }
    }
    None
}
pub async fn lyrics(http: &Client, t: &Track) -> Result<(String, bool)> {
    let data = read(http.get(lyrics_url(t).ok_or(NETWORK)?), 768 * 1024).await?;
    let v: Value = serde_json::from_slice(&data).map_err(|_| NETWORK)?;
    choose(&v, t.duration / 1000).ok_or(NO_LYRICS)
}

/// Solo los servidores de imágenes de YouTube, y al tamaño que se ve.
pub fn cover_url(art: &str) -> Option<Url> {
    let u = Url::parse(art).ok()?;
    let host = u.host_str()?;
    if u.scheme() != "https" || u.port().is_some() || !u.username().is_empty() {
        return None;
    }
    if host == "i.ytimg.com" {
        let id = u.path().strip_prefix("/vi/")?.split('/').next()?;
        return crate::video_id(id)
            .then(|| Url::parse(&format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")).ok())?;
    }
    if matches!(
        host,
        "lh3.googleusercontent.com" | "yt3.googleusercontent.com" | "yt3.ggpht.com"
    ) {
        let base = art.split('=').next()?;
        return Url::parse(&format!("{base}=w320-h320-l90-rj")).ok();
    }
    None
}
pub async fn cover(http: &Client, t: &Track) -> Result<Vec<u8>> {
    read(http.get(cover_url(&t.art).ok_or(NETWORK)?), 256 * 1024).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn covers_only_from_youtube_and_small() {
        assert_eq!(
            cover_url("https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg?x=1")
                .unwrap()
                .as_str(),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg"
        );
        assert_eq!(
            cover_url("https://lh3.googleusercontent.com/abc=w60-h60")
                .unwrap()
                .path(),
            "/abc=w320-h320-l90-rj"
        );
        for bad in [
            "http://i.ytimg.com/vi/dQw4w9WgXcQ/a.jpg",
            "https://i.ytimg.com.evil.com/vi/dQw4w9WgXcQ/a.jpg",
            "https://i.ytimg.com/vi/../a.jpg",
            "https://a@lh3.googleusercontent.com/x",
        ] {
            assert!(cover_url(bad).is_none(), "{bad}");
        }
    }
    #[test]
    fn titles_lose_only_the_video_noise() {
        assert_eq!(clean("Sol (Official Video) [4K]"), "Sol");
        assert_eq!(clean("Sol (Acústico)"), "Sol (Acústico)");
        assert_eq!(clean("(Audio)"), "(Audio)");
        assert_eq!(first_artist("Luz, Mar & Sal"), "Luz");
    }
    #[test]
    fn synced_lyrics_of_the_same_length_win() {
        let v = json!([
            {"duration": 300.0, "syncedLyrics": "[00:01.00]otra versión"},
            {"duration": 201.0, "plainLyrics": "sin tiempos"},
            {"duration": 202.0, "syncedLyrics": "[00:01.00]buena"}
        ]);
        assert_eq!(choose(&v, 200), Some(("[00:01.00]buena".into(), true)));
        assert_eq!(choose(&v, 215), Some(("sin tiempos".into(), false)));
        assert_eq!(choose(&json!([]), 200), None);
    }
}
