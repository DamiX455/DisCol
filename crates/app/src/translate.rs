//! Traductor en línea. Solo se usa al pulsar «Traducir» en un mensaje y
//! después de aceptar el aviso.
//!
//! Servicio: MyMemory (`api.mymemory.translated.net`), sin clave ni coste.
//! Límites: 5000 caracteres al día por IP sin registrarse y 500 bytes por
//! petición, así que un texto largo va en trozos. Recibe solo el texto:
//! las menciones, los canales, los enlaces y los datos privados salen
//! sustituidos, y el cliente HTTP es uno nuevo, sin cabeceras propias.

use std::time::Duration;

use dl_core::markdown::{self, Span};
use dl_core::privacy;

/// Nombre que ve el usuario en el aviso.
pub const SERVICE: &str = "MyMemory (api.mymemory.translated.net)";
const URL: &str = "https://api.mymemory.translated.net/get";
/// Bytes de texto por petición.
const CHUNK: usize = 480;
/// Peticiones por mensaje como mucho.
const MAX_CHUNKS: usize = 10;
/// Bytes aceptados por respuesta.
const MAX_BODY: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Empty,
    TooLong,
    Same,
    Quota,
    Network,
    Response,
}

impl Error {
    pub fn text(self) -> &'static str {
        match self {
            Error::Empty => t!("Este mensaje no tiene texto que traducir."),
            Error::TooLong => t!("El mensaje es demasiado largo para traducirlo."),
            Error::Same => t!("El mensaje ya está en tu idioma."),
            Error::Quota => t!("Traductor gratuito agotado por hoy. Prueba mañana."),
            Error::Network => t!("No se pudo conectar con el traductor."),
            Error::Response => t!("El traductor no devolvió una traducción."),
        }
    }
}

/// El texto que sale hacia el servicio: sin marcas de Discord, ids, nombres
/// de personas o canales, enlaces ni datos privados.
pub fn clean(content: &str) -> String {
    let mut s = String::with_capacity(content.len());
    for span in markdown::parse(content) {
        match span {
            Span::Text(t)
            | Span::Bold(t)
            | Span::Italic(t)
            | Span::Strike(t)
            | Span::Code(t)
            | Span::Spoiler(t) => s.push_str(t),
            Span::CodeBlock { code, .. } => s.push_str(code.trim_matches('\n')),
            Span::UserMention(_) | Span::RoleMention(_) => s.push_str("@…"),
            Span::ChannelMention(_) => s.push_str("#…"),
            Span::CustomEmoji { .. } => {}
            Span::Link(_) => s.push_str("[…]"),
        }
    }
    let s = privacy::mask(&angles(&s)).replace(privacy::HIDDEN, "[…]");
    s.trim().to_owned()
}

/// Quita lo que queda entre ángulos con un id dentro (`<t:…>`, `</orden:…>`,
/// `<id:…>`): el markdown no lo separa.
fn angles(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('<') {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        match tail[1..].split_once('>') {
            Some((inner, after))
                if inner.contains(':') && !inner.contains(char::is_whitespace)
                    || inner.starts_with(['@', '#', '/']) =>
            {
                out.push('…');
                rest = after;
            }
            _ => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Trozos de [`CHUNK`] bytes como mucho, cortados en saltos de línea, frases
/// o espacios. Juntos dan el mismo texto.
fn chunks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while rest.len() > CHUNK {
        let max = rest.floor_char_boundary(CHUNK);
        let head = &rest[..max];
        let cut = head
            .rfind('\n')
            .map(|i| i + 1)
            .or_else(|| head.rfind(['.', '!', '?', '。']).map(|i| i + 1))
            .filter(|&i| i > CHUNK / 3)
            .or_else(|| head.rfind(' ').map(|i| i + 1))
            .unwrap_or(max);
        // «。» ocupa tres bytes: el corte va detrás de ella.
        let cut = rest.ceil_char_boundary(cut);
        let (a, b) = rest.split_at(cut);
        out.push(a);
        rest = b;
    }
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

/// Respuesta del servicio. `Err(Same)`: el texto ya está en ese idioma.
fn parse(body: &[u8]) -> Result<String, Error> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| Error::Response)?;
    let status = &v["responseStatus"];
    let status = status
        .as_u64()
        .or_else(|| status.as_str()?.parse().ok())
        .unwrap_or(0);
    let text = v["responseData"]["translatedText"].as_str().unwrap_or("");
    let upper = text.to_ascii_uppercase();
    if status == 429 || upper.starts_with("MYMEMORY WARNING") || v["quotaFinished"] == true {
        return Err(Error::Quota);
    }
    if upper.contains("SELECT TWO DISTINCT LANGUAGES") {
        return Err(Error::Same);
    }
    if status != 200 || text.trim().is_empty() {
        return Err(Error::Response);
    }
    Ok(unescape(text))
}

/// Las entidades HTML que manda el servicio.
fn unescape(s: &str) -> String {
    s.replace("&#39;", "'")
        .replace("&#10;", "\n")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

async fn one(http: &reqwest::Client, base: &str, text: &str, to: &str) -> Result<String, Error> {
    let pair = format!("Autodetect|{to}");
    let url = reqwest::Url::parse_with_params(base, [("q", text), ("langpair", pair.as_str())])
        .map_err(|_| Error::Response)?;
    crate::guard::contact(base, t!("Traducción"));
    let mut r = http.get(url).send().await.map_err(|_| Error::Network)?;
    if r.status().as_u16() == 429 {
        return Err(Error::Quota);
    }
    let mut body = Vec::new();
    while let Some(part) = r.chunk().await.map_err(|_| Error::Network)? {
        if body.len() + part.len() > MAX_BODY {
            return Err(Error::Response);
        }
        body.extend_from_slice(&part);
    }
    parse(&body)
}

async fn all(base: &str, text: &str, to: &str) -> Result<String, Error> {
    if !text.chars().any(char::is_alphabetic) {
        return Err(Error::Empty);
    }
    let parts = chunks(text);
    if parts.len() > MAX_CHUNKS {
        return Err(Error::TooLong);
    }
    // La app lo instala al arrancar la red; las pruebas, en cualquier orden.
    #[cfg(test)]
    {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    // Cliente aislado: no hereda nada de la sesión de Discord (ni token, ni
    // cookies, ni cabeceras) y se cierra al acabar.
    let http = crate::tls::client()
        .https_only(base.starts_with("https://"))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| Error::Network)?;
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut translated = false;
    for part in parts {
        let body = part.trim();
        if !body.chars().any(char::is_alphabetic) {
            out.push_str(part);
            continue;
        }
        // Los huecos entre trozos se conservan.
        out.push_str(&part[..part.len() - part.trim_start().len()]);
        match one(&http, base, body, to).await {
            Ok(t) => {
                translated |= t.trim() != body;
                out.push_str(t.trim());
            }
            // Un trozo que ya estaba en ese idioma se queda igual.
            Err(Error::Same) => out.push_str(body),
            Err(e) => return Err(e),
        }
        out.push_str(&part[part.trim_end().len()..]);
    }
    if translated {
        Ok(out)
    } else {
        Err(Error::Same)
    }
}

/// El app mock traduce contra su servidor local.
static BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[allow(dead_code, reason = "solo lo usa el app mock")]
pub fn use_server(base: String) {
    let _ = BASE.set(base);
}

/// Traduce `text` (ya pasado por [`clean`]) en un hilo propio que acaba
/// con la respuesta: sin traducir no hay hilo, cliente ni conexión.
pub fn spawn(
    text: String,
    to: &'static str,
    done: impl FnOnce(Result<String, Error>) + Send + 'static,
) -> bool {
    std::thread::Builder::new()
        .name("traductor".into())
        .spawn(move || {
            let base = BASE.get().map_or(URL, String::as_str);
            let r = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| Error::Network)
                .and_then(|rt| rt.block_on(all(base, &text, to)));
            done(r);
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn only_the_words_leave() {
        let s = clean(
            "**Hi** <@123456789012345678>, see <#234567890123456789> https://a.example/x?u=1 \
             <:pog:345678901234567890> <t:1700000000:R> </ban:456789012345678901> \
             mail me at ana@example.com or +34 612 345 678",
        );
        assert!(s.starts_with("Hi @…, see #… […]"), "{s}");
        for bad in ["1234", "pog", "example", "612", "17000", "ban", "<", "**"] {
            assert!(!s.contains(bad), "{bad}: {s}");
        }
        assert_eq!(clean("<:a:123456789012345678>"), "");
        // Lo que no lleva ids se queda.
        assert_eq!(clean("a < b > c <3"), "a < b > c <3");
    }

    #[test]
    fn long_texts_are_cut_without_losing_anything() {
        let words = "palabra y otra más. ".repeat(80);
        let kana = "あいうえお".repeat(120);
        for s in [
            "hola",
            &words,
            &kana,
            &"x".repeat(1200),
            &"línea\n".repeat(300),
        ] {
            let c = chunks(s);
            assert_eq!(c.concat(), *s);
            assert!(c.iter().all(|p| !p.is_empty() && p.len() <= CHUNK));
        }
        assert!(chunks("").is_empty());
    }

    #[test]
    fn answers() {
        let ok = br#"{"responseData":{"translatedText":"\u00abHola\u00bb &amp; &#39;ya&#39;"},"responseStatus":200}"#;
        assert_eq!(parse(ok).unwrap(), "«Hola» & 'ya'");
        for (body, e) in [
            (
                r#"{"responseData":{"translatedText":"PLEASE SELECT TWO DISTINCT LANGUAGES"},"responseStatus":"403"}"#,
                Error::Same,
            ),
            (
                r#"{"responseData":{"translatedText":"MYMEMORY WARNING: YOU USED ALL AVAILABLE FREE TRANSLATIONS FOR TODAY"},"responseStatus":200}"#,
                Error::Quota,
            ),
            (r#"{"responseStatus":429}"#, Error::Quota),
            (
                r#"{"responseData":{"translatedText":""},"responseStatus":200}"#,
                Error::Response,
            ),
            (r#"{"responseStatus":500}"#, Error::Response),
            ("<html>", Error::Response),
        ] {
            assert_eq!(parse(body.as_bytes()), Err(e), "{body}");
        }
    }

    /// Servidor de una sola petición: devuelve la petición recibida.
    fn serve(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/get", l.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 1024];
            while !got.ends_with(b"\r\n\r\n") {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
            }
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            String::from_utf8(got).unwrap()
        });
        (base, t)
    }

    #[tokio::test]
    async fn the_request_carries_only_the_text() {
        let (base, t) =
            serve(r#"{"responseData":{"translatedText":"hola mundo"},"responseStatus":200}"#);
        assert_eq!(all(&base, "hello world", "es").await.unwrap(), "hola mundo");
        let req = t.join().unwrap().to_lowercase();
        assert!(
            req.starts_with("get /get?q=hello+world&langpair=autodetect%7ces http/1.1\r\n"),
            "{req}"
        );
        // Ni token, ni cookies, ni quién lo manda.
        let names: Vec<&str> = req
            .lines()
            .skip(1)
            .filter_map(|l| l.split_once(':').map(|h| h.0))
            .collect();
        assert!(
            names.iter().all(|n| ["accept", "host"].contains(n)),
            "{names:?}"
        );
    }

    #[tokio::test]
    async fn nothing_is_sent_without_words() {
        // Puerto cerrado: si lo intentara, sería un error de red.
        for s in ["", "123 …", "[…]"] {
            assert_eq!(
                all("http://127.0.0.1:1/get", s, "es").await,
                Err(Error::Empty)
            );
        }
        let long = "a ".repeat(4000);
        assert_eq!(
            all("http://127.0.0.1:1/get", &long, "es").await,
            Err(Error::TooLong)
        );
        assert_eq!(
            all("http://127.0.0.1:1/get", "hola", "es").await,
            Err(Error::Network)
        );
    }

    /// Contra el servicio de verdad, con un texto inocuo. A mano:
    /// `cargo test -p app real_service -- --ignored`.
    #[tokio::test]
    #[ignore = "usa la red y la cuota diaria del servicio"]
    async fn real_service() {
        let r = all(URL, "Good morning, how are you?", "es").await.unwrap();
        assert!(r.to_lowercase().contains("buenos días"), "{r}");
        assert_eq!(
            all(URL, "Buenos días a todos", "es").await,
            Err(Error::Same)
        );
    }
}
