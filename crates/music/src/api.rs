use crate::{Track, spotify, youtube};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{Value, json};
use url::Url;
pub type Result<T> = std::result::Result<T, &'static str>;
pub const EXPIRED: &str = "Vuelve a conectar la cuenta.";
pub const DENIED: &str =
    "Permiso denegado. Spotify Connect requiere Premium y un dispositivo activo.";
const NETWORK: &str = "No se pudo consultar el servicio.";
pub async fn read(req: RequestBuilder, max: usize) -> Result<Vec<u8>> {
    read_retry(req, max, &mut 0).await
}
fn retry_seconds(headers: &reqwest::header::HeaderMap) -> u64 {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|h| h.to_str().ok()?.parse::<u32>().ok())
        .map(u64::from)
        .unwrap_or(4)
        .max(4)
}
#[test]
fn spotify_retry_interval() {
    let mut h = reqwest::header::HeaderMap::new();
    for (value, expected) in [("bad", 4), ("1", 4), ("45", 45)] {
        h.insert(reqwest::header::RETRY_AFTER, value.parse().unwrap());
        assert_eq!(retry_seconds(&h), expected);
    }
}
async fn read_retry(req: RequestBuilder, max: usize, retry: &mut u64) -> Result<Vec<u8>> {
    let mut r = req.send().await.map_err(|_| NETWORK)?;
    match r.status().as_u16() {
        200..=299 => {}
        401 => return Err(EXPIRED),
        403 => return Err(DENIED),
        429 => {
            *retry = retry_seconds(r.headers());
            return Err("Límite de consultas alcanzado. Inténtalo más tarde.");
        }
        404 => return Err("No se encontró el recurso o dispositivo."),
        _ => return Err(NETWORK),
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(|_| NETWORK)? {
        if bytes.len() + chunk.len() > max {
            return Err("Respuesta demasiado grande.");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
#[derive(Clone)]
pub enum Op {
    Profile,
    Playing,
    Play(String),
    Pause,
    Next,
    Previous,
    Volume(u8),
    Devices,
    Transfer(String),
    Queue,
    Enqueue(String),
    Saved,
    Search(String),
    Lists,
    Likes,
    Videos(String),
    Find(String),
    Duration(String),
}
impl Op {
    pub fn google(&self) -> bool {
        matches!(
            self,
            Self::Lists | Self::Likes | Self::Videos(_) | Self::Find(_) | Self::Duration(_)
        )
    }
    pub async fn run(&self, http: &Client, token: &str, retry: &mut u64) -> Result<Value> {
        use Op::*;
        let mut method = Method::GET;
        let mut body = None;
        let path = match self {
            Profile => "me",
            Playing => "me/player/currently-playing",
            Devices => "me/player/devices",
            Queue => "me/player/queue",
            Play(id) => {
                method = Method::PUT;
                if !id.is_empty() {
                    body = Some(json!({"uris":[format!("spotify:track:{id}")]}));
                }
                "me/player/play"
            }
            Pause => {
                method = Method::PUT;
                "me/player/pause"
            }
            Next => {
                method = Method::POST;
                "me/player/next"
            }
            Previous => {
                method = Method::POST;
                "me/player/previous"
            }
            Volume(_) => {
                method = Method::PUT;
                "me/player/volume"
            }
            Transfer(id) => {
                method = Method::PUT;
                body = Some(json!({"device_ids":[id],"play":false}));
                "me/player"
            }
            Enqueue(_) => {
                method = Method::POST;
                "me/player/queue"
            }
            Saved => "me/tracks?limit=20",
            Search(_) => "search?type=track&limit=10",
            Lists => "playlists?part=snippet&mine=true&maxResults=25",
            Likes => "videos?part=snippet,contentDetails&myRating=like&maxResults=25",
            Videos(_) => "playlistItems?part=snippet&maxResults=25",
            Find(_) => "search?part=snippet&type=video&videoCategoryId=10&maxResults=15",
            Duration(_) => "videos?part=contentDetails",
        };
        let base = if self.google() {
            "https://www.googleapis.com/youtube/v3/"
        } else {
            "https://api.spotify.com/v1/"
        };
        let mut url = Url::parse(&format!("{base}{path}")).map_err(|_| NETWORK)?;
        match self {
            Search(q) | Find(q) => {
                url.query_pairs_mut().append_pair("q", q);
            }
            Volume(n) => {
                url.query_pairs_mut()
                    .append_pair("volume_percent", &n.min(&100).to_string());
            }
            Videos(id) => {
                url.query_pairs_mut().append_pair("playlistId", id);
            }
            Duration(id) => {
                url.query_pairs_mut().append_pair("id", id);
            }
            Enqueue(id) => {
                url.query_pairs_mut()
                    .append_pair("uri", &format!("spotify:track:{id}"));
            }
            _ => {}
        }
        let mut req = http.request(method, url).bearer_auth(token);
        if let Some(b) = body {
            req = req
                .header("Content-Type", "application/json")
                .body(b.to_string());
        }
        let bytes = read_retry(req, 384 * 1024, retry).await?;
        if bytes.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_slice(&bytes).map_err(|_| NETWORK)
        }
    }
    pub fn tracks(&self, v: &Value) -> Vec<Track> {
        let items = match self {
            Self::Search(_) => &v["tracks"]["items"],
            Self::Queue => &v["queue"],
            _ => &v["items"],
        };
        items
            .as_array()
            .into_iter()
            .flatten()
            .take(50)
            .filter_map(|x| {
                if self.google() {
                    youtube(x, matches!(self, Self::Lists))
                } else if matches!(self, Self::Saved) {
                    spotify(&x["track"])
                } else {
                    spotify(x)
                }
            })
            .collect()
    }
}
pub async fn lyrics(http: &Client, t: &Track) -> Result<(String, bool)> {
    let mut url = Url::parse("https://lrclib.net/api/get").map_err(|_| NETWORK)?;
    url.query_pairs_mut().extend_pairs([
        ("track_name", t.title.as_str()),
        ("artist_name", &t.artist),
        ("duration", &(t.duration / 1000).to_string()),
    ]);
    let data = read(http.get(url), 64 * 1024).await?;
    let v: Value = serde_json::from_slice(&data).map_err(|_| NETWORK)?;
    for k in ["syncedLyrics", "plainLyrics"] {
        if let Some(s) = v[k].as_str().filter(|s| !s.is_empty()) {
            return Ok((s.to_owned(), k == "syncedLyrics"));
        }
    }
    Err("No hay letra disponible.")
}
pub async fn cover(http: &Client, t: &Track) -> Result<Vec<u8>> {
    let u = Url::parse(&t.art).map_err(|_| NETWORK)?;
    if u.scheme() != "https"
        || !matches!(
            u.host_str(),
            Some("i.scdn.co" | "i.ytimg.com" | "i1.ytimg.com")
        )
    {
        return Err(NETWORK);
    }
    read(http.get(u), 96 * 1024).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotify_wrappers_and_unavailable_tracks() {
        let item = json!({"id":"abc","name":"Una canción"});
        let saved = Op::Saved.tracks(&json!({"items":[{"track":null},{"track":item}]}));
        assert_eq!(saved.len(), 1);
        assert_eq!(Op::Queue.tracks(&json!({"queue":[item]})), saved);
        assert_eq!(
            Op::Search(String::new()).tracks(&json!({"tracks":{"items":[item]}})),
            saved
        );
    }

    #[test]
    fn playlist_item_id_is_not_the_video_id() {
        let list = Op::Lists.tracks(&json!({"items":[{"id":"PL1","snippet":{"title":"Lista"}}]}));
        assert!(list[0].list);
        let videos = Op::Videos(list[0].id.clone()).tracks(&json!({
            "items":[{"id":"playlist_item","snippet":{
                "resourceId":{"videoId":"abcdefghijk"},"videoOwnerChannelTitle":"Artista"
            }}]
        }));
        assert_eq!(videos[0].id, "abcdefghijk");
        assert_eq!(videos[0].artist, "Artista");
        assert!(!videos[0].list);
    }
}
