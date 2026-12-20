//! Perfil propio: lectura de `GET /users/{id}/profile`, las peticiones
//! `PATCH` que guardan los cambios y el texto de los errores de Discord.
//! Sin red: solo la forma del JSON.
//!
//! Reparto entre rutas (como el cliente web):
//! - `PATCH /users/@me`: `global_name`, `avatar` y `banner` (data URI o
//!   `null` para quitarlo).
//! - `PATCH /users/@me/profile`: `bio`, `pronouns`, `accent_color` y
//!   `theme_colors` ([primario, acento] o `null`).
//!
//! Solo se envían los campos que cambiaron.

use crate::rest::{Method, Request};
use serde_json::{Map, Value, json};

/// Límites de Discord (en caracteres).
pub const MAX_GLOBAL_NAME: usize = 32;
pub const MAX_BIO: usize = 190;
pub const MAX_PRONOUNS: usize = 40;
/// Un color de perfil es RGB de 24 bits.
pub const MAX_COLOR: u32 = 0xFF_FFFF;

/// Lo que se edita como texto o color. `global_name` vacío: sin nombre
/// visible (se ve el nombre de usuario).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileFields {
    pub global_name: String,
    pub bio: String,
    pub pronouns: String,
    pub accent_color: Option<u32>,
    pub theme_colors: Option<[u32; 2]>,
}

/// El perfil leído de Discord: los campos editables y lo que hace falta
/// para mostrarlo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    pub fields: ProfileFields,
    pub username: String,
    pub avatar: Option<String>,
    pub banner: Option<String>,
    /// `premium_type` distinto de 0: la cuenta tiene Nitro.
    pub nitro: bool,
}

/// Cambio de una imagen (avatar o banner).
#[derive(Clone, Default, PartialEq, Eq)]
pub enum ImageChange {
    #[default]
    Keep,
    Remove,
    /// `data:image/...;base64,...`, ya escalada.
    Set(String),
}

impl std::fmt::Debug for ImageChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Nunca el data URI entero en un registro.
        match self {
            ImageChange::Keep => f.write_str("Keep"),
            ImageChange::Remove => f.write_str("Remove"),
            ImageChange::Set(uri) => write!(f, "Set({} bytes)", uri.len()),
        }
    }
}

/// Un guardado completo: lo que había, lo que se quiere y las imágenes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileSave {
    pub old: ProfileFields,
    pub new: ProfileFields,
    pub avatar: ImageChange,
    pub banner: ImageChange,
}

/// Cambios que Discord rechazaría antes de enviarlos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileError {
    NameTooLong,
    BioTooLong,
    PronounsTooLong,
    BadColor,
    BadImage,
}

impl ProfileError {
    /// Texto para el editor, en español.
    pub fn text(self) -> &'static str {
        match self {
            ProfileError::NameTooLong => t!("El nombre visible admite como mucho 32 caracteres."),
            ProfileError::BioTooLong => t!("La biografía admite como mucho 190 caracteres."),
            ProfileError::PronounsTooLong => t!("Los pronombres admiten como mucho 40 caracteres."),
            ProfileError::BadColor => t!("Uno de los colores no es válido."),
            ProfileError::BadImage => t!("La imagen elegida no es válida."),
        }
    }
}

pub(crate) fn valid_hash(h: &str) -> bool {
    let hex = h.strip_prefix("a_").unwrap_or(h);
    !hex.is_empty() && h.len() <= 40 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Lee la respuesta de `GET /users/{id}/profile`. Los campos que falten
/// quedan vacíos; un JSON que no es un objeto da `None`.
pub fn parse_profile(body: &[u8]) -> Option<Profile> {
    let value: Value = serde_json::from_slice(body).ok()?;
    if !value.is_object() {
        return None;
    }
    // Campo a campo: un `null` o un tipo raro no tumba el resto.
    let (u, up) = (&value["user"], &value["user_profile"]);
    let clip = |v: &Value, max: usize| -> String {
        v.as_str().unwrap_or_default().chars().take(max).collect()
    };
    let color = |v: &Value| {
        let n = u32::try_from(v.as_u64()?).ok()?;
        (n <= MAX_COLOR).then_some(n)
    };
    let hash = |v: &Value| v.as_str().filter(|h| valid_hash(h)).map(str::to_owned);
    let theme = &up["theme_colors"];
    let pair = theme.as_array().is_some_and(|t| t.len() == 2);
    let theme_colors = pair
        .then(|| Some([color(&theme[0])?, color(&theme[1])?]))
        .flatten();
    // La biografía del perfil manda; la del usuario es la antigua.
    let bio = if up["bio"].is_string() { up } else { u };
    Some(Profile {
        fields: ProfileFields {
            global_name: clip(&u["global_name"], MAX_GLOBAL_NAME),
            bio: clip(&bio["bio"], MAX_BIO),
            pronouns: clip(&up["pronouns"], MAX_PRONOUNS),
            accent_color: color(&up["accent_color"]).or_else(|| color(&u["accent_color"])),
            theme_colors,
        },
        username: clip(&u["username"], 64),
        avatar: hash(&u["avatar"]),
        banner: hash(&up["banner"]).or_else(|| hash(&u["banner"])),
        nitro: value["premium_type"].as_u64().unwrap_or(0) != 0,
    })
}

/// `GET /users/{id}/profile`, sin servidores ni amigos en común.
pub fn get_profile(user: u64) -> Request {
    let path = format!(
        "/users/{user}/profile?with_mutual_guilds=false&with_mutual_friends=false&with_mutual_friends_count=false"
    );
    Request {
        method: Method::Get,
        path,
        body: None,
        route: crate::rest::route_of(Method::Get, "/users/{id}/profile"),
    }
}

pub(crate) fn image_value(change: &ImageChange) -> Result<Option<Value>, ProfileError> {
    Ok(match change {
        ImageChange::Keep => None,
        ImageChange::Remove => Some(Value::Null),
        ImageChange::Set(uri) => {
            let ok = uri.starts_with("data:image/png;base64,")
                || uri.starts_with("data:image/jpeg;base64,");
            if !ok {
                return Err(ProfileError::BadImage);
            }
            Some(Value::String(uri.clone()))
        }
    })
}

fn check(new: &ProfileFields) -> Result<(), ProfileError> {
    if new.global_name.chars().count() > MAX_GLOBAL_NAME {
        return Err(ProfileError::NameTooLong);
    }
    if new.bio.chars().count() > MAX_BIO {
        return Err(ProfileError::BioTooLong);
    }
    if new.pronouns.chars().count() > MAX_PRONOUNS {
        return Err(ProfileError::PronounsTooLong);
    }
    let colors = new
        .accent_color
        .into_iter()
        .chain(new.theme_colors.into_iter().flatten());
    for c in colors {
        if c > MAX_COLOR {
            return Err(ProfileError::BadColor);
        }
    }
    Ok(())
}

fn patch(path: &str, body: Map<String, Value>) -> Request {
    Request {
        method: Method::Patch,
        path: path.into(),
        body: Some(Value::Object(body).to_string()),
        route: crate::rest::route_of(Method::Patch, path),
    }
}

/// Las peticiones que guardan `save`, en orden (`/users/@me` primero).
/// Vacío si nada cambió.
pub fn save_requests(save: &ProfileSave) -> Result<Vec<Request>, ProfileError> {
    let (old, new) = (&save.old, &save.new);
    check(new)?;
    let mut me = Map::new();
    let name = new.global_name.trim();
    if name != old.global_name.trim() {
        me.insert(
            "global_name".into(),
            if name.is_empty() {
                Value::Null
            } else {
                json!(name)
            },
        );
    }
    if let Some(v) = image_value(&save.avatar)? {
        me.insert("avatar".into(), v);
    }
    if let Some(v) = image_value(&save.banner)? {
        me.insert("banner".into(), v);
    }
    let mut profile = Map::new();
    if new.bio != old.bio {
        profile.insert("bio".into(), json!(new.bio));
    }
    if new.pronouns.trim() != old.pronouns.trim() {
        profile.insert("pronouns".into(), json!(new.pronouns.trim()));
    }
    if new.accent_color != old.accent_color {
        profile.insert("accent_color".into(), json!(new.accent_color));
    }
    if new.theme_colors != old.theme_colors {
        profile.insert("theme_colors".into(), json!(new.theme_colors));
    }
    let mut out = Vec::new();
    if !me.is_empty() {
        out.push(patch("/users/@me", me));
    }
    if !profile.is_empty() {
        out.push(patch("/users/@me/profile", profile));
    }
    Ok(out)
}

/// Busca el primer `_errors[].message` (y su código) en el árbol `errors`
/// de un 400 de Discord, con la ruta del campo.
fn first_field_error(v: &Value, path: &mut Vec<String>) -> Option<(String, String, String)> {
    let obj = v.as_object()?;
    if let Some(list) = obj.get("_errors").and_then(Value::as_array) {
        for e in list {
            if let Some(msg) = e.get("message").and_then(Value::as_str) {
                let code = e.get("code").and_then(Value::as_str).unwrap_or("");
                return Some((path.join("."), msg.to_owned(), code.to_owned()));
            }
        }
    }
    for (k, child) in obj {
        if k == "_errors" {
            continue;
        }
        path.push(k.clone());
        let found = first_field_error(child, path);
        path.pop();
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Nombre en español del campo de un error.
fn field_label(path: &str) -> &str {
    match path.split('.').next().unwrap_or("") {
        "avatar" => t!("Avatar"),
        "banner" => t!("Banner"),
        "bio" => t!("Biografía"),
        "global_name" => t!("Nombre visible"),
        "pronouns" => t!("Pronombres"),
        "accent_color" => t!("Color de acento"),
        "theme_colors" => t!("Colores del perfil"),
        "settings" => t!("Estado"),
        "nick" => t!("Apodo"),
        "name" => t!("Nombre"),
        "icon" => t!("Icono"),
        "afk_channel_id" => t!("Canal de inactivos"),
        "system_channel_id" => t!("Canal de avisos"),
        "verification_level" => t!("Nivel de verificación"),
        "explicit_content_filter" => t!("Filtro de contenido"),
        "trigger_metadata" => t!("Contenido de la regla"),
        "actions" => t!("Acciones"),
        "exempt_roles" => t!("Roles exentos"),
        "exempt_channels" => t!("Canales exentos"),
        _ => "",
    }
}

const CAPTCHA: &str = "Discord pide una verificación (captcha) para este cambio. \
     Hazlo desde discord.com en el navegador y vuelve a intentarlo aquí.";
const NITRO_HINT: &str = " (Esta opción requiere Discord Nitro.)";

/// Texto en español claro para el cuerpo de un error de Discord: el
/// mensaje de Discord tal cual (llega en español con `X-Discord-Locale`),
/// con el campo delante y un aviso si es cosa de Nitro o de un captcha.
/// `None` si el cuerpo no es un error de Discord. Nunca copia más de 300
/// caracteres.
pub fn error_text(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let obj = v.as_object()?;
    if obj.contains_key("captcha_key") || obj.contains_key("captcha_sitekey") {
        return Some(t!(CAPTCHA).to_owned());
    }
    let mut text = String::new();
    let mut code = String::new();
    if let Some(errors) = obj.get("errors")
        && let Some((path, msg, c)) = first_field_error(errors, &mut Vec::new())
    {
        let label = field_label(&path);
        if !label.is_empty() {
            text.push_str(label);
            text.push_str(": ");
        }
        text.push_str(&msg);
        code = c;
    }
    if text.is_empty() {
        text = obj.get("message").and_then(Value::as_str)?.to_owned();
    }
    let mut text: String = text.chars().filter(|c| !c.is_control()).take(300).collect();
    let lower = format!("{code} {text}").to_ascii_lowercase();
    let nitro = obj.get("code").and_then(Value::as_u64) == Some(50101)
        || lower.contains("premium")
        || lower.contains("nitro");
    if nitro && !text.to_ascii_lowercase().contains("nitro") {
        text.push_str(t!(NITRO_HINT));
    }
    Some(text)
}

/// `#RRGGBB` (o `RRGGBB`, `#RGB`) a un color de 24 bits.
pub fn parse_hex(s: &str) -> Option<u32> {
    let h = s.trim().trim_start_matches('#');
    let full: String = match h.len() {
        3 => h.chars().flat_map(|c| [c, c]).collect(),
        6 => h.to_owned(),
        _ => return None,
    };
    if !full.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(&full, 16).ok()
}

/// Un color de 24 bits como `#rrggbb`.
pub fn to_hex(c: u32) -> String {
    format!("#{:06x}", c & MAX_COLOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(r: &Request) -> Value {
        serde_json::from_str(r.body.as_deref().unwrap()).unwrap()
    }

    #[test]
    fn parses_profile_shape() {
        let json = r##"{
            "user": {"id": "1", "username": "nico", "global_name": "Nico",
                     "avatar": "a1b2c3", "banner": null, "accent_color": 255, "bio": "vieja"},
            "user_profile": {"bio": "Hola", "pronouns": "él", "accent_color": 16711680,
                             "banner": "abc123", "theme_colors": [1, 2]},
            "premium_type": 2,
            "mutual_guilds": []
        }"##
        .as_bytes();
        let p = parse_profile(json).unwrap();
        assert_eq!(p.fields.global_name, "Nico");
        assert_eq!(p.fields.bio, "Hola");
        assert_eq!(p.fields.pronouns, "él");
        assert_eq!(p.fields.accent_color, Some(0xFF0000));
        assert_eq!(p.fields.theme_colors, Some([1, 2]));
        assert_eq!(p.avatar.as_deref(), Some("a1b2c3"));
        assert_eq!(p.banner.as_deref(), Some("abc123"));
        assert!(p.nitro);
    }

    #[test]
    fn profile_missing_fields_are_empty() {
        let p = parse_profile(br#"{"user": {"username": "x", "avatar": "../evil"}}"#).unwrap();
        assert_eq!(p.fields, ProfileFields::default());
        assert_eq!(p.avatar, None);
        assert!(!p.nitro);
        assert!(parse_profile(b"[]").is_none());
        // Colores fuera de rango o con otra forma se ignoran.
        let p =
            parse_profile(br#"{"user_profile": {"theme_colors": [1], "accent_color": 99999999}}"#)
                .unwrap();
        assert_eq!(p.fields.theme_colors, None);
        assert_eq!(p.fields.accent_color, None);
        // Lo que Discord manda a `null` no tumba lo demás.
        let p = parse_profile(
            br#"{"user": {"username": "x", "bio": "hola"}, "user_profile": null, "premium_type": null}"#,
        )
        .unwrap();
        assert_eq!((p.username.as_str(), p.fields.bio.as_str()), ("x", "hola"));
        let p = parse_profile(br#"{"user_profile": {"bio": "a", "theme_colors": [null, null]}}"#);
        assert_eq!(p.unwrap().fields.bio, "a");
    }

    #[test]
    fn get_profile_request() {
        let r = get_profile(42);
        assert_eq!(r.method, Method::Get);
        assert!(
            r.path
                .starts_with("/users/42/profile?with_mutual_guilds=false")
        );
        assert_eq!(r.route.as_str(), "GET /users/{id}/profile");
    }

    #[test]
    fn nothing_changed_sends_nothing() {
        let f = ProfileFields {
            global_name: "A".into(),
            ..Default::default()
        };
        let save = ProfileSave {
            old: f.clone(),
            new: f,
            ..Default::default()
        };
        assert!(save_requests(&save).unwrap().is_empty());
    }

    #[test]
    fn splits_fields_between_routes() {
        let save = ProfileSave {
            old: ProfileFields::default(),
            new: ProfileFields {
                global_name: "  Nuevo ".into(),
                bio: "bio".into(),
                pronouns: "ella".into(),
                accent_color: Some(0x123456),
                theme_colors: Some([0x111111, 0x222222]),
            },
            avatar: ImageChange::Set("data:image/png;base64,AAAA".into()),
            banner: ImageChange::Remove,
        };
        let reqs = save_requests(&save).unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].method, Method::Patch);
        assert_eq!(reqs[0].path, "/users/@me");
        let me = body(&reqs[0]);
        assert_eq!(me["global_name"], "Nuevo");
        assert_eq!(me["avatar"], "data:image/png;base64,AAAA");
        assert!(me["banner"].is_null());
        assert!(me.get("bio").is_none());
        assert_eq!(reqs[1].path, "/users/@me/profile");
        let pr = body(&reqs[1]);
        assert_eq!(pr["bio"], "bio");
        assert_eq!(pr["pronouns"], "ella");
        assert_eq!(pr["accent_color"], 0x123456);
        assert_eq!(pr["theme_colors"], json!([0x111111, 0x222222]));
        assert!(pr.get("global_name").is_none());
    }

    #[test]
    fn clearing_sends_null() {
        let save = ProfileSave {
            old: ProfileFields {
                global_name: "A".into(),
                accent_color: Some(1),
                theme_colors: Some([1, 2]),
                ..Default::default()
            },
            new: ProfileFields::default(),
            ..Default::default()
        };
        let reqs = save_requests(&save).unwrap();
        assert!(body(&reqs[0])["global_name"].is_null());
        let pr = body(&reqs[1]);
        assert!(pr["accent_color"].is_null());
        assert!(pr["theme_colors"].is_null());
    }

    #[test]
    fn refuses_what_discord_would() {
        let mut save = ProfileSave::default();
        save.new.bio = "x".repeat(191);
        assert_eq!(save_requests(&save), Err(ProfileError::BioTooLong));
        save.new.bio.clear();
        save.new.global_name = "n".repeat(33);
        assert_eq!(save_requests(&save), Err(ProfileError::NameTooLong));
        save.new.global_name.clear();
        save.new.accent_color = Some(0x1000000);
        assert_eq!(save_requests(&save), Err(ProfileError::BadColor));
        save.new.accent_color = None;
        save.avatar = ImageChange::Set("https://evil".into());
        assert_eq!(save_requests(&save), Err(ProfileError::BadImage));
        // Los acentos cuentan como un carácter.
        save.avatar = ImageChange::Keep;
        save.new.bio = "á".repeat(190);
        assert!(save_requests(&save).is_ok());
    }

    #[test]
    fn data_uri_never_in_debug() {
        let c = ImageChange::Set(format!("data:image/png;base64,{}", "A".repeat(1000)));
        let d = format!("{c:?}");
        assert!(!d.contains("AAAA"));
        assert!(d.contains("bytes"));
    }

    #[test]
    fn discord_errors_in_plain_spanish() {
        let captcha = br#"{"captcha_key":["captcha-required"],"captcha_sitekey":"x","captcha_service":"hcaptcha"}"#;
        assert!(error_text(captcha).unwrap().contains("captcha"));
        let nitro = r#"{"message":"Cuerpo de formulario no válido","code":50035,
            "errors":{"banner":{"_errors":[{"code":"BANNER_PREMIUM_REQUIRED","message":"Necesitas Discord Nitro para subir un banner."}]}}}"#.as_bytes();
        assert_eq!(
            error_text(nitro).unwrap(),
            "Banner: Necesitas Discord Nitro para subir un banner."
        );
        let english = br#"{"message":"Invalid Form Body","code":50035,
            "errors":{"theme_colors":{"_errors":[{"code":"PREMIUM_REQUIRED","message":"Must be premium"}]}}}"#;
        assert_eq!(
            error_text(english).unwrap(),
            "Colores del perfil: Must be premium (Esta opción requiere Discord Nitro.)"
        );
        let plain = r#"{"message":"Has alcanzado el límite","code":40002}"#.as_bytes();
        assert_eq!(error_text(plain).unwrap(), "Has alcanzado el límite");
        assert_eq!(error_text(b"<html>"), None);
        assert_eq!(error_text(b"{}"), None);
        let long = format!(r#"{{"message":"{}"}}"#, "x".repeat(1000));
        assert_eq!(error_text(long.as_bytes()).unwrap().chars().count(), 300);
    }

    #[test]
    fn hex_colors() {
        assert_eq!(parse_hex("#5865F2"), Some(0x5865F2));
        assert_eq!(parse_hex("fff"), Some(0xFFFFFF));
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("#gggggg"), None);
        assert_eq!(to_hex(0x5865F2), "#5865f2");
    }
}
