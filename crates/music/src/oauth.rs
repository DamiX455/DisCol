use crate::api::{Result, read};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use url::Url;
use zeroize::Zeroizing;

fn random() -> String {
    B64.encode(rand::random::<[u8; 32]>())
}
fn challenge(verifier: &str) -> String {
    B64.encode(Sha256::digest(verifier))
}
fn code(line: &str, state: &str) -> Option<Result<String>> {
    let path = line.strip_prefix("GET ")?.split_once(" HTTP/")?.0;
    let query = path.strip_prefix("/callback?")?;
    let mut found = None;
    let mut checked = false;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "state" if !checked && v == state => checked = true,
            "code" if found.is_none() && !v.is_empty() => found = Some(Ok(v.into_owned())),
            "error" if found.is_none() => found = Some(Err(AUTH)),
            "state" | "code" | "error" => return None,
            _ => {}
        }
    }
    if checked { found } else { None }
}
async fn listen(listener: TcpListener, state: &str, replies: (&str, &str)) -> Result<String> {
    loop {
        let (mut sock, _) = listener.accept().await.map_err(|_| AUTH)?;
        let mut data = [0; 8192];
        let mut n = 0;
        while n < data.len() {
            let Ok(Ok(size)) =
                tokio::time::timeout(std::time::Duration::from_secs(3), sock.read(&mut data[n..]))
                    .await
            else {
                break;
            };
            if size == 0 {
                break;
            }
            n += size;
            if data[..n].windows(4).any(|s| s == b"\r\n\r\n") {
                break;
            }
        }
        let result = std::str::from_utf8(&data[..n])
            .ok()
            .and_then(|s| s.lines().next())
            .and_then(|l| code(l, state));
        let (status, reply) = if matches!(result, Some(Ok(_))) {
            ("200 OK", replies.0)
        } else {
            ("400 Bad Request", replies.1)
        };
        let _ = sock
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{reply}"
                )
                .as_bytes(),
            )
            .await;
        if let Some(c) = result {
            return c;
        }
    }
}
const AUTH: &str = "No se pudo autorizar la cuenta. Revisa el Client ID y la redirección.";
pub const SPOTIFY_CLIENT_ID: &str = "fff63f5a1eea486b8a491c7141933820";
fn authorization(id: &str, redirect: &str, state: &str, verifier: &str) -> Result<Url> {
    let mut url = Url::parse("https://accounts.spotify.com/authorize").map_err(|_| AUTH)?;
    let scopes = concat!(
        "user-read-private user-read-email streaming user-read-currently-playing ",
        "user-read-playback-state user-modify-playback-state user-library-read ",
        "user-library-modify user-read-recently-played user-top-read ",
        "playlist-read-private playlist-read-collaborative user-follow-read"
    );
    url.query_pairs_mut().extend_pairs([
        ("client_id", id),
        ("response_type", "code"),
        ("redirect_uri", redirect),
        ("state", state),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge(verifier)),
        ("scope", scopes),
    ]);
    Ok(url)
}
#[test]
fn loopback() {
    let uri = "http://127.0.0.1:51399/callback";
    let url = authorization("app", uri, "state", "proof").unwrap();
    assert_eq!(url.host_str(), Some("accounts.spotify.com"));
    assert!(
        url.query_pairs()
            .any(|(k, v)| k == "redirect_uri" && v == uri)
    );
    assert_eq!(url.query_pairs().count(), 7);
}
pub struct Account {
    pub id: String,
    pub refresh: Zeroizing<String>,
    pub access: Zeroizing<String>,
}
impl Account {
    pub async fn connect(
        &mut self,
        http: &reqwest::Client,
        open: impl FnOnce(&str),
        replies: (&str, &str),
    ) -> Result<()> {
        if self.id.is_empty() {
            return Err("Faltan los datos de la aplicación.");
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|_| AUTH)?;
        let redirect = format!(
            "http://{}/callback",
            listener.local_addr().map_err(|_| AUTH)?
        );
        let state = random();
        let verifier = Zeroizing::new(random());
        let url = authorization(&self.id, &redirect, &state, &verifier)?;
        open(url.as_str());
        let c = tokio::time::timeout(
            std::time::Duration::from_secs(150),
            listen(listener, &state, replies),
        )
        .await
        .map_err(|_| "Se agotó el tiempo de autorización.")??;
        self.exchange(
            http,
            &[
                ("grant_type", "authorization_code"),
                ("code", &c),
                ("redirect_uri", &redirect),
                ("code_verifier", &verifier),
            ],
        )
        .await
    }
    pub async fn renew(&mut self, http: &reqwest::Client) -> Result<()> {
        let r = self.refresh.clone();
        self.exchange(
            http,
            &[("grant_type", "refresh_token"), ("refresh_token", &r)],
        )
        .await
    }
    async fn exchange(&mut self, http: &reqwest::Client, fields: &[(&str, &str)]) -> Result<()> {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.extend_pairs(fields.iter().copied())
            .append_pair("client_id", &self.id);
        let req = http
            .post("https://accounts.spotify.com/api/token")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form.finish());
        let bytes = Zeroizing::new(read(req, 16384).await.map_err(|_| AUTH)?);
        let mut data: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| AUTH)?;
        if let serde_json::Value::String(r) = data["refresh_token"].take() {
            self.refresh = Zeroizing::new(r);
        }
        if let serde_json::Value::String(a) = data["access_token"].take()
            && !self.refresh.is_empty()
        {
            self.access = Zeroizing::new(a);
            Ok(())
        } else {
            Err(AUTH)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pkce() {
        assert_eq!(random().len(), 43);
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
    #[test]
    fn state() {
        let l = "GET /callback?code=x&state=a HTTP/1.1";
        assert_eq!(code(l, "a").unwrap().ok().as_deref(), Some("x"));
        let denied = "GET /callback?error=access_denied&state=a HTTP/1.1";
        assert_eq!(code(denied, "a"), Some(Err(AUTH)));
        assert!(code(denied, "b").is_none());
        assert!(code(l, "b").is_none());
        assert!(code("GET /callback?code=x&state=a&state=b HTTP/1.1", "a").is_none());
    }
}
