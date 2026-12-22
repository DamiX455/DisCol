use crate::{Track, spotify};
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
    Play(String, u64),
    Pause,
    Next,
    Previous,
    Volume(u8),
    Devices,
    Transfer(String, bool),
    Queue,
    Enqueue(String),
    Saved,
    Search(String),
    Lists,
    Albums,
    Artists,
    Recent,
    Top,
    TopArtists,
    Like(String, bool),
    Contains(String),
}
impl Op {
    fn request(&self) -> Result<(Method, Url, Option<Value>)> {
        use Op::*;
        let mut method = Method::GET;
        let mut body = None;
        let path = match self {
            Profile => "me",
            Playing => "me/player/currently-playing",
            Devices => "me/player/devices",
            Queue => "me/player/queue",
            Play(id, at) => {
                method = Method::PUT;
                if !id.is_empty() {
                    body = Some(if id.starts_with("spotify:") {
                        json!({"context_uri":id})
                    } else {
                        json!({"position_ms":at,"uris":[format!("spotify:track:{id}")]})
                    });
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
            Transfer(id, play) => {
                method = Method::PUT;
                body = Some(json!({"device_ids":[id],"play":play}));
                "me/player"
            }
            Enqueue(_) => {
                method = Method::POST;
                "me/player/queue"
            }
            Saved => "me/tracks?limit=20",
            Search(_) => "search?type=track&limit=10",
            Lists => "me/playlists?limit=20",
            Albums => "me/albums?limit=20",
            Artists => "me/following?type=artist&limit=20",
            Recent => "me/player/recently-played?limit=6",
            Top => "me/top/tracks?limit=6",
            TopArtists => "me/top/artists?limit=8",
            Like(_, on) => {
                method = if *on { Method::PUT } else { Method::DELETE };
                "me/library"
            }
            Contains(_) => "me/library/contains",
        };
        let mut url =
            Url::parse(&format!("https://api.spotify.com/v1/{path}")).map_err(|_| NETWORK)?;
        match self {
            Like(id, _) | Contains(id) => {
                url.query_pairs_mut()
                    .append_pair("uris", &format!("spotify:track:{id}"));
            }
            Search(q) => {
                url.query_pairs_mut().append_pair("q", q);
            }
            Volume(n) => {
                url.query_pairs_mut()
                    .append_pair("volume_percent", &n.min(&100).to_string());
            }
            Enqueue(id) => {
                url.query_pairs_mut()
                    .append_pair("uri", &format!("spotify:track:{id}"));
            }
            _ => {}
        }
        Ok((method, url, body))
    }
    pub async fn run(&self, http: &Client, token: &str, retry: &mut u64) -> Result<Value> {
        let (method, url, body) = self.request()?;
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
            Self::Artists => &v["artists"]["items"],
            Self::Queue => &v["queue"],
            _ => &v["items"],
        };
        items
            .as_array()
            .into_iter()
            .flatten()
            .take(40)
            .filter_map(|x| {
                let mut track = spotify(match self {
                    Self::Saved | Self::Recent => &x["track"],
                    Self::Albums => &x["album"],
                    _ => x,
                })?;
                track.kind = match self {
                    Self::Lists => "playlist",
                    Self::Albums => "album",
                    Self::Artists | Self::TopArtists => "artist",
                    _ => "track",
                }
                .into();
                if matches!(self, Self::Lists) {
                    track.artist = x["owner"]["display_name"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(80)
                        .collect();
                }
                Some(track)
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
            Some("i.scdn.co" | "image-cdn-ak.spotifycdn.com")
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
        assert_eq!(
            Op::Recent.tracks(&json!({"items":[{"track":item}]})),
            Op::Top.tracks(&json!({"items":[item]}))
        );
        assert_eq!(
            Op::Lists.tracks(&json!({"items":[{"id":"list","owner":{"display_name":"Ana"}}]}))[0]
                .artist,
            "Ana"
        );
        let saved = Op::Saved.tracks(&json!({"items":[{"track":null},{"track":item}]}));
        assert_eq!(saved.len(), 1);
        assert_eq!(Op::Queue.tracks(&json!({"queue":[item]})), saved);
        assert_eq!(
            Op::Search(String::new()).tracks(&json!({"tracks":{"items":[item]}})),
            saved
        );
    }

    #[test]
    fn library_and_playback() {
        let album = json!({"id":"a","images":[{"url":"cover"}]});
        assert_eq!(
            Op::Albums.tracks(&json!({"items":[{"album":album}]}))[0].art,
            "cover"
        );
        assert_eq!(
            Op::Artists.tracks(&json!({"artists":{"items":[album]}}))[0].kind,
            "artist"
        );
        let (method, url, _) = Op::Like("abc".into(), true).request().unwrap();
        assert_eq!(method, Method::PUT);
        assert_eq!(
            url.as_str(),
            "https://api.spotify.com/v1/me/library?uris=spotify%3Atrack%3Aabc"
        );
        assert_eq!(
            Op::Play("abc".into(), 4230).request().unwrap().2.unwrap()["position_ms"],
            4230
        );
        assert_eq!(
            Op::Search("A&B".into())
                .request()
                .unwrap()
                .1
                .query_pairs()
                .last()
                .unwrap()
                .1,
            "A&B"
        );
    }
}
