//! Constructores puros de peticiones REST de Discord (sin red).

use crate::identity::Identity;
use crate::model::{Message, valid_emoji_name};
use serde_json::json;
use std::borrow::Cow;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::io::Write;

pub const BASE: &str = "https://discord.com/api/v10";
/// Tope absoluto (Nitro): el límite de cada cuenta (2000 sin Nitro) lo
/// comprueba la interfaz con `Store::message_limit`.
pub const MAX_CONTENT_CHARS: usize = 4000;
/// `SUPPRESS_NOTIFICATIONS`: mensaje silencioso (`@silent` delante).
pub const SUPPRESS_NOTIFICATIONS: u64 = 1 << 12;

/// `@silent` al principio, seguido de un espacio o un salto de línea (o
/// solo): el mensaje se envía sin notificar y sin el prefijo, como en el
/// cliente oficial. Devuelve si lo era y el texto que se envía.
pub fn split_silent(content: &str) -> (bool, &str) {
    match content.strip_prefix("@silent") {
        Some("") => (true, ""),
        Some(rest) if rest.starts_with([' ', '\n']) => (true, &rest[1..]),
        _ => (false, content),
    }
}

pub const MAX_UPLOAD_FILES: usize = crate::model::MAX_ATTACHMENTS;
pub const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Post,
    Patch,
    Put,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Patch => "PATCH",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
        }
    }
}

/// Clave del bucket: método + ruta con el canal y sin ids de mensaje ni emoji.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Route(String);

impl Route {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Canal (parámetro mayor) de la ruta, o "" si no hay.
    pub fn channel(&self) -> &str {
        self.0
            .split("/channels/")
            .nth(1)
            .and_then(|r| r.split('/').next())
            .unwrap_or("")
    }
}

impl fmt::Display for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    /// Ruta relativa a `BASE`, con query si la hay.
    pub path: String,
    pub body: Option<String>,
    pub route: Route,
}

// Nunca convertir una ruta vacía en una petición a la raíz de la API.
fn request_url(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    format!("{BASE}{path}")
}

impl Request {
    /// Sin ruta no hay URL válida. El transporte debe descartar la petición.
    pub fn url(&self) -> String {
        request_url(&self.path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestError {
    Empty,
    TooLong,
    InvalidPoll,
}

impl fmt::Display for RestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RestError::InvalidPoll => f.write_str("invalid poll"),
            RestError::Empty => f.write_str("empty message"),
            RestError::TooLong => f.write_str("message over 4000 characters"),
        }
    }
}

impl std::error::Error for RestError {}

/// Cabeceras de identidad. El cliente HTTP añade Authorization directamente.
/// Para JSON añadir `Content-Type: application/json`. Para adjuntos usar
/// `MultipartRequest::content_type` sin modificar el delimitador.
pub fn identity_headers(id: &Identity) -> [(&'static str, Cow<'static, str>); 4] {
    [
        ("User-Agent", Cow::Borrowed(id.user_agent)),
        (
            "X-Super-Properties",
            Cow::Owned(id.super_properties_header()),
        ),
        ("X-Discord-Locale", Cow::Borrowed(id.system_locale)),
        ("X-Discord-Timezone", Cow::Borrowed("America/Bogota")),
    ]
}

/// Valor de cabecera compatible con el cliente anterior. No exponer en Debug.
pub struct HeaderValue<'a>(Cow<'a, str>);

impl std::ops::Deref for HeaderValue<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for HeaderValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<oculto>")
    }
}

/// Compatibilidad con clientes que aún pasan el token a core. Solo se presta.
pub fn headers<'a>(token: &'a str, id: &Identity) -> [(&'static str, HeaderValue<'a>); 3] {
    let [agent, properties, ..] = identity_headers(id);
    [
        ("Authorization", HeaderValue(Cow::Borrowed(token))),
        (agent.0, HeaderValue(agent.1)),
        (properties.0, HeaderValue(properties.1)),
    ]
}

fn route(method: Method, tail: &str) -> Route {
    Route(format!("{} {}", method.as_str(), tail))
}

/// Clave de bucket para los módulos hermanos (perfil, ajustes).
pub(crate) fn route_of(method: Method, tail: &str) -> Route {
    route(method, tail)
}

fn validate(content: &str) -> Result<(), RestError> {
    if content.trim().is_empty() {
        return Err(RestError::Empty);
    }
    if content.chars().count() > MAX_CONTENT_CHARS {
        return Err(RestError::TooLong);
    }
    Ok(())
}

pub(crate) fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn valid_reaction_key(emoji: &str) -> bool {
    if let Some((name, id)) = emoji.split_once(':') {
        valid_emoji_name(name) && !id.starts_with(['+', '0']) && id.parse::<u64>().is_ok()
    } else {
        valid_emoji_name(emoji)
    }
}

/// Unicode: todo codificado. Personalizado `name:id`: solo `name`.
fn encode_emoji(emoji: &str) -> Option<String> {
    valid_reaction_key(emoji).then(|| match emoji.split_once(':') {
        Some((name, id)) => format!("{}:{id}", encode_segment(name)),
        None => encode_segment(emoji),
    })
}

/// Create or reopen a one-to-one DM as a user account.
pub fn create_dm(recipient: u64) -> Request {
    let path = "/users/@me/channels";
    Request {
        method: Method::Post,
        path: path.into(),
        body: Some(json!({"recipients":[recipient.to_string()]}).to_string()),
        route: route(Method::Post, path),
    }
}

pub fn get_messages_after(channel: u64, after: u64) -> Request {
    let mut request = get_messages(channel, None);
    request.path.push_str(&format!("&after={after}"));
    request
}

pub fn get_messages(channel: u64, before: Option<u64>) -> Request {
    let mut path = format!("/channels/{channel}/messages?limit=50");
    if let Some(b) = before {
        path.push_str(&format!("&before={b}"));
    }
    Request {
        method: Method::Get,
        path,
        body: None,
        route: route(Method::Get, &format!("/channels/{channel}/messages")),
    }
}

/// Comando del editor. El texto del comando nunca acompaña a la encuesta.
pub fn poll_command(content: &str) -> Result<Option<serde_json::Value>, RestError> {
    let (cmd, fields) = content
        .split_once(char::is_whitespace)
        .unwrap_or((content, ""));
    if !matches!(cmd, "/encuesta" | "/encuesta+") {
        return Ok(None);
    }
    let mut parts = fields.split('|').map(str::trim);
    let question = parts.next().unwrap_or_default();
    let answers: Vec<_> = parts.take(11).collect();
    if question.is_empty()
        || question.encode_utf16().count() > 300
        || !(2..=10).contains(&answers.len())
        || answers
            .iter()
            .any(|a| a.is_empty() || a.encode_utf16().count() > 55)
    {
        return Err(RestError::InvalidPoll);
    }
    let answers: Vec<_> = answers
        .iter()
        .map(|text| json!({"poll_media":{"text":text}}))
        .collect();
    Ok(Some(json!({
        "question":{"text":question}, "answers":answers, "duration":24,
        "allow_multiselect":cmd == "/encuesta+", "layout_type":1
    })))
}

pub fn send_message(
    channel: u64,
    content: &str,
    reply_to: Option<u64>,
    nonce: u64,
) -> Result<Request, RestError> {
    let (silent, content) = split_silent(content);
    validate(content)?;
    let mut body = json!({
        "content": content,
        "nonce": nonce.to_string(),
        // Un reintento con el mismo nonce no publica el mensaje dos veces.
        "enforce_nonce": true,
        "tts": false,
    });
    if let Some(poll) = poll_command(content)? {
        body["content"] = json!("");
        body["poll"] = poll;
    }
    if silent {
        body["flags"] = json!(SUPPRESS_NOTIFICATIONS);
    }
    if let Some(m) = reply_to {
        body["message_reference"] = json!({ "message_id": m.to_string() });
    }
    Ok(Request {
        method: Method::Post,
        path: format!("/channels/{channel}/messages"),
        body: Some(body.to_string()),
        route: route(Method::Post, &format!("/channels/{channel}/messages")),
    })
}

/// Cuerpo binario listo para enviar con su propio Content-Type.
pub struct MultipartRequest {
    pub method: Method,
    pub path: String,
    pub route: Route,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl MultipartRequest {
    pub fn url(&self) -> String {
        request_url(&self.path)
    }
}

impl fmt::Debug for MultipartRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MultipartRequest")
            .field("route", &self.route)
            .field("bytes", &self.body.len())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadError {
    FileCount,
    TooLarge,
    TooLong,
}

impl fmt::Display for UploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FileCount => "expected 1 to 10 files",
            Self::TooLarge => "attachments over 10 MiB in total",
            Self::TooLong => "message over 4000 characters",
        })
    }
}

impl std::error::Error for UploadError {}

pub fn upload_filename(name: &str) -> String {
    // También descartar rutas de Windows cuando se compila en otros sistemas.
    let base = name.rsplit(['/', '\\', ':']).next().unwrap_or_default();
    let base = base
        .chars()
        .take(crate::model::MAX_FILENAME_CHARS)
        .collect::<String>();
    let name = crate::text::display_line(&base).replace('"', "_");
    match name.trim() {
        "" | "." | ".." => "file".to_owned(),
        clean => clean.to_owned(),
    }
}

fn multipart_boundary(files: &[(&str, &[u8])]) -> String {
    let random = RandomState::new();
    // El JSON compacto y los nombres nunca incluyen saltos de línea literales.
    // Comprobar también las líneas de cada binario antes de usar el delimitador.
    for n in 0u64.. {
        let boundary = format!("dl-{:016x}", random.hash_one(n));
        let marker = format!("--{boundary}");
        if !files.iter().any(|(_, bytes)| {
            bytes
                .split(|&b| b == b'\n')
                .any(|line| line.starts_with(marker.as_bytes()))
        }) {
            return boundary;
        }
    }
    unreachable!()
}

/// De 1 a 10 adjuntos (10 MiB en total), en el orden de `files[n]`.
/// Se admite texto vacío. Enviar `body` tal cual, sin convertirlo a UTF-8.
pub fn send_message_with_files(
    channel: u64,
    content: &str,
    files: &[(&str, &[u8])],
) -> Result<MultipartRequest, UploadError> {
    send_message_with_files_reply(channel, content, files, None)
}

/// Como [`send_message_with_files`], respondiendo a `reply_to` si se da.
pub fn send_message_with_files_reply(
    channel: u64,
    content: &str,
    files: &[(&str, &[u8])],
    reply_to: Option<u64>,
) -> Result<MultipartRequest, UploadError> {
    if !(1..=MAX_UPLOAD_FILES).contains(&files.len()) {
        return Err(UploadError::FileCount);
    }
    let (silent, content) = split_silent(content);
    if content.chars().nth(MAX_CONTENT_CHARS).is_some() {
        return Err(UploadError::TooLong);
    }
    let mut total = 0;
    for (_, bytes) in files {
        if bytes.len() > MAX_UPLOAD_BYTES - total {
            return Err(UploadError::TooLarge);
        }
        total += bytes.len();
    }
    let names: Vec<_> = files
        .iter()
        .map(|(name, _)| upload_filename(name))
        .collect();
    let attachments: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(id, name)| json!({"id": id, "filename": name}))
        .collect();
    // El delimitador aleatorio identifica este envío y se conserva al reenviar el cuerpo.
    let boundary = multipart_boundary(files);
    let mut payload = json!({"content": content, "tts": false, "attachments": attachments,
        "nonce": boundary, "enforce_nonce": true});
    if silent {
        payload["flags"] = json!(SUPPRESS_NOTIFICATIONS);
    }
    if let Some(m) = reply_to {
        payload["message_reference"] = json!({ "message_id": m.to_string() });
    }
    let payload = payload.to_string();
    // Reservar las cabeceras antes de copiar para no duplicar un archivo grande.
    let overhead =
        payload.len() + names.iter().map(String::len).sum::<usize>() + (files.len() + 1) * 256;
    let mut body = Vec::with_capacity(total + overhead);
    write!(body, "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n{payload}\r\n").unwrap();
    for (i, ((_, bytes), name)) in files.iter().zip(names).enumerate() {
        write!(body, "--{boundary}\r\nContent-Disposition: form-data; name=\"files[{i}]\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").unwrap();
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    write!(body, "--{boundary}--\r\n").unwrap();
    let path = format!("/channels/{channel}/messages");
    Ok(MultipartRequest {
        method: Method::Post,
        route: route(Method::Post, &path),
        path,
        content_type: format!("multipart/form-data; boundary={boundary}"),
        body,
    })
}

pub fn edit_message(channel: u64, id: u64, content: &str) -> Result<Request, RestError> {
    validate(content)?;
    Ok(Request {
        method: Method::Patch,
        path: format!("/channels/{channel}/messages/{id}"),
        body: Some(json!({ "content": content }).to_string()),
        route: route(
            Method::Patch,
            &format!("/channels/{channel}/messages/{{id}}"),
        ),
    })
}

pub fn delete_message(channel: u64, id: u64) -> Request {
    Request {
        method: Method::Delete,
        path: format!("/channels/{channel}/messages/{id}"),
        body: None,
        route: route(
            Method::Delete,
            &format!("/channels/{channel}/messages/{{id}}"),
        ),
    }
}

fn reaction_request(method: Method, channel: u64, path: String) -> Request {
    Request {
        method,
        path,
        body: None,
        route: route(
            method,
            &format!("/channels/{channel}/messages/{{id}}/reactions/{{emoji}}/@me"),
        ),
    }
}

/// Consulta puntual con el mismo codificador de emoji que las reacciones.
pub fn reaction_users(channel: u64, id: u64, emoji: &str, limit: u8) -> Option<Request> {
    if !(1..=10).contains(&limit) {
        return None;
    }
    let key = encode_emoji(emoji)?;
    Some(Request {
        method: Method::Get,
        path: format!("/channels/{channel}/messages/{id}/reactions/{key}?limit={limit}"),
        body: None,
        route: route(
            Method::Get,
            &format!("/channels/{channel}/messages/{{id}}/reactions/{{emoji}}"),
        ),
    })
}

fn try_reaction(method: Method, channel: u64, id: u64, emoji: &str) -> Option<Request> {
    let key = encode_emoji(emoji)?;
    let path = format!("/channels/{channel}/messages/{id}/reactions/{key}/@me");
    Some(reaction_request(method, channel, path))
}

/// Añade una reacción solo si la clave es válida como segmento de ruta.
pub fn try_add_reaction(channel: u64, id: u64, emoji: &str) -> Option<Request> {
    try_reaction(Method::Put, channel, id, emoji)
}

/// Quita una reacción solo si la clave es válida como segmento de ruta.
pub fn try_remove_reaction(channel: u64, id: u64, emoji: &str) -> Option<Request> {
    try_reaction(Method::Delete, channel, id, emoji)
}

/// Para botones de reacciones existentes. El callback debe pasar la clave
/// original (incluido el id), nunca la etiqueta de presentación.
pub fn toggle_reaction(message: &Message, key: &str) -> Option<Request> {
    let current = message.reactions.iter().find(|r| r.emoji == key)?;
    if current.me {
        try_remove_reaction(message.channel_id, message.id, key)
    } else {
        try_add_reaction(message.channel_id, message.id, key)
    }
}

/// Una clave inválida produce una petición sin ruta ni URL.
#[deprecated(note = "usar try_add_reaction y descartar las claves inválidas")]
pub fn add_reaction(channel: u64, id: u64, emoji: &str) -> Request {
    try_add_reaction(channel, id, emoji)
        .unwrap_or_else(|| reaction_request(Method::Put, channel, String::new()))
}

/// Una clave inválida produce una petición sin ruta ni URL.
#[deprecated(note = "usar try_remove_reaction y descartar las claves inválidas")]
pub fn remove_reaction(channel: u64, id: u64, emoji: &str) -> Request {
    try_remove_reaction(channel, id, emoji)
        .unwrap_or_else(|| reaction_request(Method::Delete, channel, String::new()))
}

pub fn typing(channel: u64) -> Request {
    Request {
        method: Method::Post,
        path: format!("/channels/{channel}/typing"),
        body: None,
        route: route(Method::Post, &format!("/channels/{channel}/typing")),
    }
}

fn call_request(channel: u64, action: &str, recipients: Option<&[u64]>) -> Request {
    let path = format!("/channels/{channel}/call/{action}");
    let recipients = recipients.map(|ids| ids.iter().map(u64::to_string).collect::<Vec<_>>());
    Request {
        method: Method::Post,
        route: route(Method::Post, &path),
        path,
        body: Some(json!({ "recipients": recipients }).to_string()),
    }
}

/// Llama a los destinatarios indicados o a todos con `None`.
pub fn ring(channel: u64, recipients: Option<&[u64]>) -> Request {
    call_request(channel, "ring", recipients)
}

/// Detiene el timbre para los destinatarios indicados o para todos con `None`.
pub fn stop_ringing(channel: u64, recipients: Option<&[u64]>) -> Request {
    call_request(channel, "stop-ringing", recipients)
}

pub fn ack(channel: u64, id: u64) -> Request {
    Request {
        method: Method::Post,
        path: format!("/channels/{channel}/messages/{id}/ack"),
        body: Some(json!({ "token": null }).to_string()),
        route: route(
            Method::Post,
            &format!("/channels/{channel}/messages/{{id}}/ack"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DESKTOP;
    use serde_json::Value;

    #[test]
    fn rejects_over_4000_chars() {
        let ok = "é".repeat(4000); // 8000 bytes, 4000 chars
        assert!(send_message(1, &ok, None, 1).is_ok());
        let bad = "é".repeat(4001);
        assert_eq!(send_message(1, &bad, None, 1), Err(RestError::TooLong));
        assert_eq!(edit_message(1, 2, &bad), Err(RestError::TooLong));
    }

    #[test]
    fn rejects_empty() {
        assert_eq!(send_message(1, "  \n", None, 1), Err(RestError::Empty));
        assert_eq!(edit_message(1, 2, ""), Err(RestError::Empty));
    }

    #[test]
    fn native_poll_command() {
        let r = send_message(5, "@silent /encuesta+ ¿Cuándo? | Hoy | Mañana", None, 3).unwrap();
        let v: serde_json::Value = serde_json::from_str(r.body.as_ref().unwrap()).unwrap();
        assert_eq!(v["content"], "");
        assert_eq!(v["poll"]["answers"][1]["poll_media"]["text"], "Mañana");
        assert_eq!(v["poll"]["allow_multiselect"], true);
        assert_eq!(v["flags"], SUPPRESS_NOTIFICATIONS);
        assert_eq!(
            poll_command("/encuesta P | A | "),
            Err(RestError::InvalidPoll)
        );
        assert_eq!(poll_command("/encuesta P | A"), Err(RestError::InvalidPoll));
        assert!(poll_command(&format!("/encuesta P | A | {}", "x".repeat(56))).is_err());
        assert!(poll_command("/encuestas son útiles").unwrap().is_none());
    }

    #[test]
    fn send_message_body() {
        let r = send_message(5, "hola", Some(77), 123).unwrap();
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.path, "/channels/5/messages");
        let v: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        assert_eq!(v["content"], "hola");
        assert_eq!(v["nonce"], "123");
        assert_eq!(v["tts"], false);
        assert_eq!(v["message_reference"]["message_id"], "77");
        assert_eq!(v["enforce_nonce"], true);
        let r = send_message(5, "hola", None, 1).unwrap();
        let v: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        assert!(v.get("message_reference").is_none());
    }

    #[test]
    fn multipart_reply_reference() {
        let files: &[(&str, &[u8])] = &[("a.txt", b"x")];
        let payload = |reply| {
            let request = send_message_with_files_reply(5, "", files, reply).unwrap();
            let start = request
                .body
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .unwrap()
                + 4;
            let len = request.body[start..]
                .iter()
                .position(|&b| b == b'\r')
                .unwrap();
            serde_json::from_slice::<Value>(&request.body[start..start + len]).unwrap()
        };
        assert_eq!(payload(Some(77))["message_reference"]["message_id"], "77");
        assert!(payload(None).get("message_reference").is_none());
    }

    #[test]
    fn multipart_request_shape() {
        let files: &[(&str, &[u8])] = &[("a.bin", b"\0\xff\r\n"), ("ñ.txt", b"abc")];
        let request = send_message_with_files(5, "hola\n\"!", files).unwrap();
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.path, "/channels/5/messages");
        assert_eq!(request.route, send_message(5, "x", None, 1).unwrap().route);
        assert_eq!(
            request.url(),
            "https://discord.com/api/v10/channels/5/messages"
        );
        let boundary = request
            .content_type
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        assert!(!boundary.is_empty() && boundary.len() <= 70);
        let prefix = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n"
        );
        let rest = request.body.strip_prefix(prefix.as_bytes()).unwrap();
        let end = rest.iter().position(|&b| b == b'\r').unwrap();
        let payload: Value = serde_json::from_slice(&rest[..end]).unwrap();
        assert_eq!(payload["content"], "hola\n\"!");
        assert_eq!(payload["enforce_nonce"], true);
        assert_eq!(payload["nonce"], boundary);
        assert_eq!(
            payload["attachments"],
            json!([
                {"id":0, "filename":"a.bin"}, {"id":1, "filename":"ñ.txt"}
            ])
        );
        let mut parts = Vec::new();
        for (i, (name, bytes)) in files.iter().enumerate() {
            parts.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"files[{i}]\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
            parts.extend_from_slice(bytes);
        }
        parts.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        assert_eq!(&rest[end..], parts);
        assert!(!format!("{request:?}").contains("hola"));
    }

    #[test]
    fn rejects_oversized_file() {
        let bytes = vec![0u8; 10 * 1024 * 1024 + 1];
        assert!(send_message_with_files(1, "", &[("a", &bytes)]).is_err());
        let limit = &bytes[1..];
        assert!(send_message_with_files(1, "", &[("a", limit), ("b", b"!")]).is_err());
        assert!(send_message_with_files(1, "", &[("a", limit)]).is_ok());
        assert!(send_message_with_files(1, "", &[("a", b"x".as_slice()); 10]).is_ok());
        assert!(send_message_with_files(1, "", &[("a", b"x".as_slice()); 11]).is_err());
        assert!(send_message_with_files(1, "", &[]).is_err());
        assert!(send_message_with_files(1, &"x".repeat(4001), &[("a", b"")]).is_err());
    }

    #[test]
    fn silent_prefix_sets_the_flag() {
        assert_eq!(split_silent("@silent hola"), (true, "hola"));
        assert_eq!(split_silent("@silent\nhola"), (true, "hola"));
        assert_eq!(split_silent("@silent"), (true, ""));
        assert_eq!(split_silent("@silente hola"), (false, "@silente hola"));
        assert_eq!(split_silent("hola @silent x"), (false, "hola @silent x"));
        let body = |r: Request| serde_json::from_str::<Value>(&r.body.unwrap()).unwrap();
        let v = body(send_message(1, "@silent hola", None, 5).unwrap());
        assert_eq!(v["content"], "hola");
        assert_eq!(v["flags"], 4096);
        let v = body(send_message(1, "hola", None, 5).unwrap());
        assert!(v.get("flags").is_none());
        // Solo el prefijo: vacío.
        assert_eq!(send_message(1, "@silent ", None, 5), Err(RestError::Empty));
        let r = send_message_with_files(1, "@silent ", &[("a", b"x".as_slice())]).unwrap();
        let text = String::from_utf8_lossy(&r.body);
        assert!(text.contains(r#""flags":4096"#));
        assert!(text.contains(r#""content":"""#));
    }

    #[test]
    fn filename_sanitized() {
        let files: &[(&str, &[u8])] = &[
            ("C:\\secreto/../otra\\a\"\r\n\0\u{202e}\u{2066}.txt", b"x"),
            ("..", b"y"),
            ("/", b"z"),
        ];
        let request = send_message_with_files(1, "", files).unwrap();
        let body = String::from_utf8(request.body).unwrap();
        let payload: Value = serde_json::from_str(
            body.split("\r\n\r\n")
                .nth(1)
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        for (i, entry) in payload["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            let name = entry["filename"].as_str().unwrap();
            assert!(!matches!(name, "" | "." | ".."));
            assert!(!name.contains(['"', '/', '\\', '\u{202e}', '\u{2066}']));
            assert!(!name.chars().any(char::is_control));
            assert!(body.contains(&format!("name=\"files[{i}]\"; filename=\"{name}\"\r\n")));
        }
        assert!(!body.contains("secreto"));
        assert!(
            payload["attachments"][0]["filename"]
                .as_str()
                .unwrap()
                .ends_with(".txt")
        );
    }

    #[test]
    fn get_messages_paths() {
        assert_eq!(get_messages(9, None).path, "/channels/9/messages?limit=50");
        assert_eq!(
            get_messages(9, Some(4)).path,
            "/channels/9/messages?limit=50&before=4"
        );
        assert_eq!(get_messages(9, None).route, get_messages(9, Some(4)).route);
    }

    #[test]
    fn empty_paths_never_resolve_to_the_api_base() {
        let mut request = typing(1);
        request.path.clear();
        assert!(request.url().is_empty());
        let mut upload = send_message_with_files(1, "", &[("a", b"x")]).unwrap();
        upload.path.clear();
        assert!(upload.url().is_empty());
    }

    #[test]
    #[allow(deprecated)]
    fn legacy_reactions_keep_valid_paths_and_reject_invalid_urls() {
        assert_eq!(
            Some(add_reaction(1, 2, "x:7")),
            try_add_reaction(1, 2, "x:7")
        );
        assert_eq!(
            Some(remove_reaction(1, 2, "x:7")),
            try_remove_reaction(1, 2, "x:7")
        );
        for request in [add_reaction(1, 2, "."), remove_reaction(1, 2, "..")] {
            assert!(request.path.is_empty());
            assert!(request.url().is_empty());
        }
    }

    #[test]
    fn reaction_rejects_special_segments_and_encodes_delimiters() {
        for invalid in [
            "",
            " ",
            ".",
            "..",
            ":7",
            "..:7",
            "x:",
            "x:0",
            "x:bad",
            "x:1:2",
            "a\n",
            "x\u{202e}",
        ] {
            assert!(try_add_reaction(1, 2, invalid).is_none(), "{invalid:?}");
            assert!(try_remove_reaction(1, 2, invalid).is_none(), "{invalid:?}");
        }
        assert_eq!(
            try_add_reaction(1, 2, "../%2e?#\\").unwrap().path,
            "/channels/1/messages/2/reactions/..%2F%252e%3F%23%5C/@me"
        );
    }

    #[test]
    fn reaction_names_use_bounded_read_only_route() {
        assert!(reaction_users(1, 2, ".", 5).is_none());
        assert!(reaction_users(1, 2, "a", 11).is_none());
        let r = reaction_users(1, 2, "a:7", 4).unwrap();
        assert_eq!(r.method, Method::Get);
        assert_eq!(r.path, "/channels/1/messages/2/reactions/a:7?limit=4");
        assert_eq!(r.route, reaction_users(1, 3, "👍", 2).unwrap().route);
    }

    #[test]
    fn reaction_emoji_is_percent_encoded() {
        let r = try_add_reaction(1, 2, "👍").unwrap();
        assert_eq!(r.method, Method::Put);
        assert!(r.path.contains("%F0%9F%91%8D"), "{}", r.path);
        assert!(r.path.ends_with("/@me"));
        assert_eq!(
            try_remove_reaction(1, 2, "👍").unwrap().method,
            Method::Delete
        );
        let c = try_add_reaction(1, 2, "pepe uwu:999").unwrap();
        assert!(c.path.contains("/pepe%20uwu:999/@me"), "{}", c.path);
    }

    #[test]
    fn route_keys_drop_message_ids_and_emoji() {
        assert_eq!(delete_message(1, 10).route, delete_message(1, 11).route);
        assert_ne!(delete_message(1, 10).route, delete_message(2, 10).route);
        assert_eq!(
            try_add_reaction(1, 2, "👍").unwrap().route,
            try_add_reaction(1, 3, "🎉").unwrap().route
        );
        assert_ne!(
            try_add_reaction(1, 2, "👍").unwrap().route,
            try_remove_reaction(1, 2, "👍").unwrap().route
        );
    }

    #[test]
    fn ring_request_shape() {
        let r = ring(42, Some(&[7, 9007199254740993]));
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.path, "/channels/42/call/ring");
        assert_eq!(r.route.as_str(), "POST /channels/42/call/ring");
        assert_eq!(
            r.body.as_deref(),
            Some(r#"{"recipients":["7","9007199254740993"]}"#)
        );
        assert_eq!(
            ring(42, None).body.as_deref(),
            Some(r#"{"recipients":null}"#)
        );
    }

    #[test]
    fn stop_ringing_request_shape() {
        let r = stop_ringing(7, Some(&[123]));
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.path, "/channels/7/call/stop-ringing");
        assert_eq!(r.route.as_str(), "POST /channels/7/call/stop-ringing");
        assert_eq!(r.body.as_deref(), Some(r#"{"recipients":["123"]}"#));
        assert_eq!(
            stop_ringing(7, None).body.as_deref(),
            Some(r#"{"recipients":null}"#)
        );
        assert_eq!(
            stop_ringing(7, Some(&[])).body.as_deref(),
            Some(r#"{"recipients":[]}"#)
        );
    }

    #[test]
    fn misc_builders() {
        let t = typing(3);
        assert_eq!(
            (t.method, t.path.as_str()),
            (Method::Post, "/channels/3/typing")
        );
        let a = ack(3, 8);
        assert_eq!(a.path, "/channels/3/messages/8/ack");
        assert_eq!(a.body.as_deref(), Some(r#"{"token":null}"#));
        let d = delete_message(3, 8);
        assert_eq!(d.url(), "https://discord.com/api/v10/channels/3/messages/8");
        let e = edit_message(3, 8, "x").unwrap();
        assert_eq!(e.body.as_deref(), Some(r#"{"content":"x"}"#));
    }

    #[test]
    fn compatibility_headers_borrow_and_redact_authorization() {
        let token = String::from("credential-for-test");
        let h = headers(&token, &DESKTOP);
        assert!(!format!("{h:?}").contains(&token));
        assert_eq!(h[0].0, "Authorization");
        assert_eq!(h[0].1.as_ptr(), token.as_ptr());
    }

    #[test]
    fn headers_carry_identity() {
        let h = identity_headers(&DESKTOP);
        assert_eq!(h[0].0, "User-Agent");
        assert_eq!(h[0].1, DESKTOP.user_agent);
        assert_eq!(h[1].0, "X-Super-Properties");
        assert_eq!(h[1].1, DESKTOP.super_properties_header());
    }
}
