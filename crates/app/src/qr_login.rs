//! Sign-in with a QR code (Discord's remote auth v2), as the official
//! desktop app does: the token is created for DisCol on the phone's
//! approval, so it never collides with a browser session.
//!
//! Protocol, checked live against wss://remote-auth-gateway.discord.gg on
//! 2026-12-18 up to the fingerprint:
//! hello → init(encoded_public_key) → nonce_proof(encrypted_nonce) →
//! nonce_proof(proof) → pending_remote_init(fingerprint) [QR shown] →
//! pending_ticket(encrypted_user_payload) [scanned] → pending_login(ticket)
//! → POST /users/@me/remote-auth/login {ticket} → {encrypted_token}.
//! `cancel` means the phone declined; a closed socket means the code expired.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use rsa::{Oaep, RsaPrivateKey, RsaPublicKey, pkcs8::EncodePublicKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::Message;
use zeroize::Zeroizing;

use crate::token::Token;

const GATEWAY: &str = "wss://remote-auth-gateway.discord.gg/?v=2";
const LOGIN_URL: &str = "https://discord.com/api/v9/users/@me/remote-auth/login";

/// What the login window shows.
pub enum QrEvent {
    /// A new code: `https://discord.com/ra/<fingerprint>`.
    Code(String),
    /// Scanned; waiting for «Iniciar sesión» on the phone.
    Scanned(String),
    /// Approved: the account's new token.
    Token(Token),
    /// Not connected; retried by itself.
    Waiting(String),
}

/// Stops the worker when dropped or on [`QrHandle::stop`].
pub struct QrHandle(Arc<AtomicBool>);

impl QrHandle {
    pub fn stop(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Drop for QrHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Server message, parsed.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    Hello {
        heartbeat_ms: u64,
    },
    NonceProof {
        encrypted_nonce: String,
    },
    RemoteInit {
        fingerprint: String,
    },
    Ticket {
        encrypted_user: String,
    },
    Login {
        ticket: String,
    },
    /// Older servers: the token straight in the socket.
    Finish {
        encrypted_token: String,
    },
    Cancel,
    Other,
}

pub fn parse(text: &str) -> Incoming {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Incoming::Other;
    };
    let s = |k: &str| v[k].as_str().map(str::to_owned);
    match v["op"].as_str() {
        Some("hello") => Incoming::Hello {
            heartbeat_ms: v["heartbeat_interval"].as_u64().unwrap_or(41_250),
        },
        Some("nonce_proof") => s("encrypted_nonce")
            .map(|encrypted_nonce| Incoming::NonceProof { encrypted_nonce })
            .unwrap_or(Incoming::Other),
        Some("pending_remote_init") => s("fingerprint")
            .map(|fingerprint| Incoming::RemoteInit { fingerprint })
            .unwrap_or(Incoming::Other),
        Some("pending_ticket") | Some("pending_finish") => s("encrypted_user_payload")
            .map(|encrypted_user| Incoming::Ticket { encrypted_user })
            .unwrap_or(Incoming::Other),
        Some("pending_login") => s("ticket")
            .map(|ticket| Incoming::Login { ticket })
            .unwrap_or(Incoming::Other),
        Some("finish") => s("encrypted_token")
            .map(|encrypted_token| Incoming::Finish { encrypted_token })
            .unwrap_or(Incoming::Other),
        Some("cancel") => Incoming::Cancel,
        _ => Incoming::Other,
    }
}

/// `base64url(sha256(nonce))` without padding.
pub fn proof(nonce: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(nonce))
}

/// The user payload is `id:discriminator:avatar:username`.
pub fn username(payload: &str) -> String {
    payload.splitn(4, ':').nth(3).unwrap_or("").to_owned()
}

pub fn qr_url(fingerprint: &str) -> String {
    format!("https://discord.com/ra/{fingerprint}")
}

struct Keys {
    private: RsaPrivateKey,
    spki_b64: String,
}

impl Keys {
    fn new() -> Option<Self> {
        let private = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).ok()?;
        let der = RsaPublicKey::from(&private).to_public_key_der().ok()?;
        Some(Keys {
            private,
            spki_b64: STANDARD.encode(der.as_bytes()),
        })
    }

    fn decrypt(&self, b64: &str) -> Option<Zeroizing<Vec<u8>>> {
        let bytes = STANDARD.decode(b64).ok()?;
        self.private
            .decrypt(Oaep::new::<Sha256>(), &bytes)
            .ok()
            .map(Zeroizing::new)
    }
}

/// Starts the QR worker on its own thread. Every event reaches `emit` on
/// that thread; a fresh code follows an expired or declined one.
pub fn spawn(emit: impl Fn(QrEvent) + Send + 'static) -> QrHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let spawned = std::thread::Builder::new()
        .name("qr".into())
        .spawn(move || {
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async {
                crate::webid::init().await;
                while !flag.load(Ordering::Relaxed) {
                    match round(&flag, &emit).await {
                        Some(token) => {
                            emit(QrEvent::Token(token));
                            return;
                        }
                        None => {
                            if flag.load(Ordering::Relaxed) {
                                return;
                            }
                            tokio::time::sleep(Duration::from_secs(2)).await;
                        }
                    }
                }
            });
        });
    if spawned.is_err() {
        stop.store(true, Ordering::Relaxed);
    }
    QrHandle(stop)
}

/// One code, from connect to approval, expiry or failure.
async fn round(stop: &AtomicBool, emit: &impl Fn(QrEvent)) -> Option<Token> {
    // Own thread: a few hundred ms of key generation blocks nothing else.
    let keys = Keys::new().or_else(|| {
        emit(QrEvent::Waiting(
            t!("No se pudo crear la clave del código QR.").into(),
        ));
        None
    })?;
    let request = crate::net::browser_request(GATEWAY)?;
    let Ok(Ok((ws, _))) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async_tls_with_config(
            request,
            None,
            false,
            Some(crate::tls::connector()),
        ),
    )
    .await
    else {
        emit(QrEvent::Waiting(
            t!("Sin conexión con Discord; se reintenta…").into(),
        ));
        return None;
    };
    let (mut tx, mut rx) = ws.split();
    let mut beat = tokio::time::interval(Duration::from_secs(41));
    beat.tick().await;
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = tx.close().await;
            return None;
        }
        let msg = tokio::select! {
            m = rx.next() => m,
            _ = beat.tick() => {
                let _ = tx.send(Message::text(json!({"op": "heartbeat"}).to_string())).await;
                continue;
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => continue,
        };
        let text = match msg {
            Some(Ok(Message::Text(t))) => t,
            Some(Ok(
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) | Message::Binary(_),
            )) => {
                continue;
            }
            // Closed: the code expired. A new one follows.
            _ => return None,
        };
        let reply = match parse(&text) {
            Incoming::Hello { heartbeat_ms } => {
                beat = tokio::time::interval(Duration::from_millis(heartbeat_ms.max(5_000)));
                beat.tick().await;
                Some(json!({"op": "init", "encoded_public_key": keys.spki_b64}))
            }
            Incoming::NonceProof { encrypted_nonce } => {
                let nonce = keys.decrypt(&encrypted_nonce)?;
                Some(json!({"op": "nonce_proof", "proof": proof(&nonce)}))
            }
            Incoming::RemoteInit { fingerprint } => {
                emit(QrEvent::Code(qr_url(&fingerprint)));
                None
            }
            Incoming::Ticket { encrypted_user } => {
                let user = keys
                    .decrypt(&encrypted_user)
                    .map(|p| username(&String::from_utf8_lossy(&p)))
                    .unwrap_or_default();
                emit(QrEvent::Scanned(user));
                None
            }
            Incoming::Login { ticket } => {
                let _ = tx.close().await;
                return exchange(&keys, &ticket, emit).await;
            }
            Incoming::Finish { encrypted_token } => {
                let _ = tx.close().await;
                return token_from(&keys, &encrypted_token);
            }
            Incoming::Cancel => {
                emit(QrEvent::Waiting(
                    t!("Inicio cancelado en el móvil; nuevo código…").into(),
                ));
                let _ = tx.close().await;
                return None;
            }
            Incoming::Other => None,
        };
        if let Some(reply) = reply
            && tx.send(Message::text(reply.to_string())).await.is_err()
        {
            return None;
        }
    }
}

fn token_from(keys: &Keys, encrypted: &str) -> Option<Token> {
    let plain = keys.decrypt(encrypted)?;
    let text = std::str::from_utf8(&plain).ok()?;
    (!text.is_empty()).then(|| Token::new(text))
}

/// Trades the ticket for the encrypted token.
async fn exchange(keys: &Keys, ticket: &str, emit: &impl Fn(QrEvent)) -> Option<Token> {
    let id = dl_core::identity::current();
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in dl_core::rest::identity_headers(id) {
        if let (Ok(n), Ok(v)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(&value),
        ) {
            headers.insert(n, v);
        }
    }
    let http = crate::tls::client()
        .default_headers(headers)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .ok()?;
    crate::guard::contact(LOGIN_URL, t!("Inicio mediante QR"));
    let response = http
        .post(LOGIN_URL)
        .header("Content-Type", "application/json")
        .header("Origin", "https://discord.com")
        .header("Referer", "https://discord.com/login")
        .body(json!({"ticket": ticket}).to_string())
        .send()
        .await;
    let body: Value = match response {
        Ok(r) if r.status().is_success() => serde_json::from_str(&r.text().await.ok()?).ok()?,
        Ok(r) => {
            let status = r.status().as_u16();
            let captcha = r.text().await.is_ok_and(|t| t.contains("captcha"));
            emit(QrEvent::Waiting(if captcha {
                t!("Discord pidió un captcha; vuelve a escanear el código.").into()
            } else {
                tf!("Discord rechazó el inicio (HTTP {}); nuevo código…", status)
            }));
            return None;
        }
        Err(_) => {
            emit(QrEvent::Waiting(
                t!("Sin conexión con Discord; se reintenta…").into(),
            ));
            return None;
        }
    };
    token_from(keys, body["encrypted_token"].as_str()?)
}

/// The QR as a black-on-white image, 4-module quiet zone, `scale` px per
/// module.
pub fn render(url: &str, scale: u32) -> Option<slint::SharedPixelBuffer<slint::Rgb8Pixel>> {
    use qrcodegen::{QrCode, QrCodeEcc};
    let qr = QrCode::encode_text(url, QrCodeEcc::Medium).ok()?;
    let modules = qr.size() as u32 + 8;
    let side = modules * scale;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(side, side);
    let width = side as usize;
    for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i % width) as u32 / scale, (i / width) as u32 / scale);
        let dark = qr.get_module(x as i32 - 4, y as i32 - 4);
        let c = if dark { 0 } else { 255 };
        *px = slint::Rgb8Pixel { r: c, g: c, b: c };
    }
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_server_message() {
        assert_eq!(
            parse(r#"{"op":"hello","heartbeat_interval":41250,"timeout_ms":280397}"#),
            Incoming::Hello {
                heartbeat_ms: 41250
            }
        );
        assert_eq!(
            parse(r#"{"op":"nonce_proof","encrypted_nonce":"abc"}"#),
            Incoming::NonceProof {
                encrypted_nonce: "abc".into()
            }
        );
        assert_eq!(
            parse(r#"{"op":"pending_remote_init","fingerprint":"fp"}"#),
            Incoming::RemoteInit {
                fingerprint: "fp".into()
            }
        );
        assert_eq!(
            parse(r#"{"op":"pending_ticket","encrypted_user_payload":"u"}"#),
            Incoming::Ticket {
                encrypted_user: "u".into()
            }
        );
        assert_eq!(
            parse(r#"{"op":"pending_login","ticket":"t"}"#),
            Incoming::Login { ticket: "t".into() }
        );
        assert_eq!(parse(r#"{"op":"cancel"}"#), Incoming::Cancel);
        assert_eq!(parse(r#"{"op":"heartbeat_ack"}"#), Incoming::Other);
        assert_eq!(parse("not json"), Incoming::Other);
        assert_eq!(parse(r#"{"op":"nonce_proof"}"#), Incoming::Other);
    }

    #[test]
    fn proof_is_unpadded_base64url_sha256() {
        // sha256("abc"), base64url without '='.
        assert_eq!(proof(b"abc"), "ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0");
    }

    #[test]
    fn username_is_the_fourth_field() {
        assert_eq!(username("123:0:abcd:nico"), "nico");
        assert_eq!(username("123:0:abcd:a:b"), "a:b");
        assert_eq!(username("broken"), "");
    }

    #[test]
    fn keys_round_trip_with_oaep_sha256() {
        let keys = Keys::new().unwrap();
        let public = RsaPublicKey::from(&keys.private);
        let secret = b"token-de-prueba";
        let enc = public
            .encrypt(&mut rand::rngs::OsRng, Oaep::new::<Sha256>(), secret)
            .unwrap();
        let got = keys.decrypt(&STANDARD.encode(enc)).unwrap();
        assert_eq!(&got[..], secret);
        assert!(keys.decrypt("%%%").is_none());
    }

    #[test]
    fn qr_renders_square_with_quiet_zone() {
        let buf = render("https://discord.com/ra/abc", 4).unwrap();
        assert_eq!(buf.width(), buf.height());
        // Top-left corner is the white quiet zone.
        assert_eq!(buf.as_slice()[0].r, 255);
    }
}
