//! Estado propio (En línea, Ausente, No molestar, Invisible) y estado
//! personalizado, sin red.
//!
//! Lo que se eligió y por qué:
//! - Al momento: op 3 PRESENCE_UPDATE por el gateway, con el estado
//!   personalizado como actividad de tipo 4 (como el cliente web). Vale
//!   para esta sesión y Discord lo reparte enseguida.
//! - Para que dure (otras sesiones, reinicios): los ajustes en protobuf
//!   (`PATCH /users/@me/settings-proto/1`). Se lee el blob actual con
//!   `GET`, se sustituye solo `status` (campo 11) y se devuelve entero, así
//!   no se pierde ningún otro ajuste aunque Discord trate el PATCH como
//!   reemplazo. Para borrar el estado personalizado se envía uno ya
//!   caducado (`expires_at_ms` = ahora): funciona tanto si Discord fusiona
//!   como si reemplaza el mensaje.
//!
//! Esquema (discord-protos, `PreloadedUserSettings`):
//! `status = 11 { status = 1 (StringValue), custom_status = 2 { text = 1,
//! emoji_id = 2 (fixed64), emoji_name = 3, expires_at_ms = 4 (fixed64) },
//! show_current_game = 3, status_expires_at_ms = 4 }`.

use crate::rest::{Method, Request};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

/// Texto máximo de un estado personalizado.
pub const MAX_CUSTOM_TEXT: usize = 128;
/// Ajustes de usuario: tipo 1 (`PreloadedUserSettings`).
const SETTINGS_PATH: &str = "/users/@me/settings-proto/1";
/// Un blob de ajustes mayor que esto no se toca (los reales son de pocos KB).
const MAX_PROTO: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Online,
    Idle,
    Dnd,
    Invisible,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Online => "online",
            Status::Idle => "idle",
            Status::Dnd => "dnd",
            Status::Invisible => "invisible",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "online" => Status::Online,
            "idle" => Status::Idle,
            "dnd" => Status::Dnd,
            "invisible" => Status::Invisible,
            _ => return None,
        })
    }
}

/// Estado personalizado: texto, emoji unicode opcional y caducidad.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomStatus {
    pub text: String,
    /// Emoji unicode, o el nombre de uno de servidor (con `emoji_id`).
    pub emoji: String,
    /// Emoji de servidor puesto desde otro cliente: sin su id, Discord lo
    /// quitaría al publicar una actividad o cambiar de estado.
    pub emoji_id: Option<u64>,
    /// Milisegundos Unix; `None`: no caduca.
    pub expires_at_ms: Option<u64>,
}

impl CustomStatus {
    /// Sin texto ni emoji no hay estado que mostrar.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.emoji.trim().is_empty()
    }

    /// Vigente en `now_ms`.
    pub fn active(&self, now_ms: u64) -> bool {
        !self.is_empty() && self.expires_at_ms.is_none_or(|t| t > now_ms)
    }

    /// Recorta el texto y el emoji a lo que Discord admite.
    pub fn clean(mut self) -> Self {
        self.text = self
            .text
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_CUSTOM_TEXT)
            .collect();
        let max = if self.emoji_id.is_some() { 32 } else { 8 };
        self.emoji = self.emoji.trim().chars().take(max).collect();
        if self.emoji.is_empty() {
            self.emoji_id = None;
        }
        self
    }
}

/// PRESENCE_UPDATE (op 3) de una cuenta de usuario.
pub fn presence_update(status: Status, custom: Option<&CustomStatus>, now_ms: u64) -> String {
    presence_update_with(status, custom, now_ms, &[])
}

/// [`presence_update`] con más actividades (juego, Spotify; ver
/// `activity`). Invisible no publica ninguna.
pub fn presence_update_with(
    status: Status,
    custom: Option<&CustomStatus>,
    now_ms: u64,
    extra: &[Value],
) -> String {
    let mut activities = Vec::new();
    if let Some(c) = custom.filter(|c| c.active(now_ms)) {
        let mut a = json!({"type": 4, "name": "Custom Status"});
        if !c.text.is_empty() {
            a["state"] = json!(c.text);
        }
        if !c.emoji.is_empty() {
            a["emoji"] = json!({
                "name": c.emoji,
                "id": c.emoji_id.map(|id| id.to_string()),
                "animated": false,
            });
        }
        activities.push(a);
    }
    if status != Status::Invisible {
        activities.extend_from_slice(extra);
    }
    json!({"op": 3, "d": {
        "status": status.as_str(),
        "since": 0,
        "activities": activities,
        "afk": false,
    }})
    .to_string()
}

pub fn get_settings() -> Request {
    Request {
        method: Method::Get,
        path: SETTINGS_PATH.into(),
        body: None,
        route: crate::rest::route_of(Method::Get, SETTINGS_PATH),
    }
}

pub fn patch_settings(proto: &[u8]) -> Request {
    Request {
        method: Method::Patch,
        path: SETTINGS_PATH.into(),
        body: Some(json!({"settings": STANDARD.encode(proto)}).to_string()),
        route: crate::rest::route_of(Method::Patch, SETTINGS_PATH),
    }
}

/// El blob de `{"settings": "<base64>"}` (respuesta del GET y del PATCH).
pub fn settings_blob(body: &[u8]) -> Option<Vec<u8>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    decode_b64(v.get("settings")?.as_str()?)
}

/// Base64 de un blob de ajustes (READY `user_settings_proto` y
/// USER_SETTINGS_PROTO_UPDATE).
pub fn decode_b64(s: &str) -> Option<Vec<u8>> {
    if s.len() > MAX_PROTO * 4 / 3 + 4 {
        return None;
    }
    STANDARD.decode(s).ok()
}

// ------------------------------------------------------------ protobuf

/// Un campo leído: número, tipo de cable, contenido y el campo entero
/// (etiqueta incluida) para copiarlo tal cual.
pub(crate) struct Field<'a> {
    pub number: u64,
    pub wire: u8,
    pub value: &'a [u8],
    raw: &'a [u8],
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut out = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos)?;
        *pos += 1;
        out |= u64::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Some(out);
        }
    }
    None
}

/// Los campos de un mensaje, o `None` si está mal formado.
pub(crate) fn fields(buf: &[u8]) -> Option<Vec<Field<'_>>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let start = pos;
        let tag = read_varint(buf, &mut pos)?;
        let wire = (tag & 7) as u8;
        let number = tag >> 3;
        let vstart;
        match wire {
            0 => {
                vstart = pos;
                read_varint(buf, &mut pos)?;
            }
            1 => {
                vstart = pos;
                pos = pos.checked_add(8)?;
            }
            2 => {
                let len = usize::try_from(read_varint(buf, &mut pos)?).ok()?;
                vstart = pos;
                pos = pos.checked_add(len)?;
            }
            5 => {
                vstart = pos;
                pos = pos.checked_add(4)?;
            }
            _ => return None,
        }
        if pos > buf.len() || number == 0 {
            return None;
        }
        out.push(Field {
            number,
            wire,
            value: &buf[vstart..pos],
            raw: &buf[start..pos],
        });
    }
    Some(out)
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, number: u64, data: &[u8]) {
    put_varint(out, number << 3 | 2);
    put_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn put_fixed64(out: &mut Vec<u8>, number: u64, v: u64) {
    put_varint(out, number << 3 | 1);
    out.extend_from_slice(&v.to_le_bytes());
}

/// Un entero de 64 bits: fixed64 o varint (por si cambia el esquema).
pub(crate) fn as_u64(f: &Field) -> Option<u64> {
    match f.wire {
        1 => Some(u64::from_le_bytes(f.value.try_into().ok()?)),
        0 => read_varint(f.value, &mut 0),
        _ => None,
    }
}

pub(crate) fn as_str<'a>(f: &Field<'a>) -> Option<&'a str> {
    (f.wire == 2).then(|| std::str::from_utf8(f.value).ok())?
}

/// Estado y estado personalizado guardados en un blob de ajustes. Cada
/// parte es `None` si el blob no la trae.
pub fn read_status(proto: &[u8]) -> (Option<Status>, Option<CustomStatus>) {
    let Some(top) = fields(proto) else {
        return (None, None);
    };
    let Some(status_msg) = top.iter().rev().find(|f| f.number == 11 && f.wire == 2) else {
        return (None, None);
    };
    let Some(sub) = fields(status_msg.value) else {
        return (None, None);
    };
    let status = sub
        .iter()
        .rev()
        .find(|f| f.number == 1 && f.wire == 2)
        .and_then(|f| fields(f.value))
        .and_then(|w| {
            w.iter()
                .find(|f| f.number == 1)
                .and_then(as_str)
                .map(str::to_owned)
        })
        .and_then(|s| Status::parse(&s));
    let custom = sub
        .iter()
        .rev()
        .find(|f| f.number == 2 && f.wire == 2)
        .and_then(|f| fields(f.value))
        .map(|c| {
            let mut out = CustomStatus::default();
            for f in &c {
                match f.number {
                    1 => out.text = as_str(f).unwrap_or_default().to_owned(),
                    2 => out.emoji_id = as_u64(f).filter(|&id| id != 0),
                    3 => out.emoji = as_str(f).unwrap_or_default().to_owned(),
                    4 => out.expires_at_ms = as_u64(f).filter(|&t| t != 0),
                    _ => {}
                }
            }
            out.clean()
        });
    (status, custom)
}

/// Cuerpo protobuf del PATCH que cambia el estado: SOLO el campo de primer
/// nivel `status` (11, `StatusSettings`) entero, a partir del de `proto`.
///
/// Esquema verificado con discord-userdoccers/discord-protos
/// (`PreloadedUserSettings.proto`): `StatusSettings` = 1 status
/// (StringValue), 2 custom_status, 3 show_current_game (BoolValue),
/// 4 status_expires_at_ms (fixed64), 5 status_created_at_ms
/// (UInt64Value); `CustomStatus` = 1 text, 2 emoji_id (fixed64),
/// 3 emoji_name, 4 expires_at_ms (fixed64), 5 created_at_ms (fixed64),
/// 6 label. El PATCH sustituye cada campo de primer nivel enviado (los
/// subcampos omitidos vuelven a su valor por defecto) y deja intactos los
/// no enviados: por eso no se reenvía el resto del blob (carpetas,
/// versiones…). Se conservan los subcampos de `status` que no se tocan
/// (3 y 5); `status_expires_at_ms` se quita (un estado elegido a mano no
/// caduca) y sin estado personalizado se omite el 2, que lo borra.
/// `None` si `proto` está mal formado o es demasiado grande.
pub fn with_status(proto: &[u8], status: Status, custom: Option<&CustomStatus>) -> Option<Vec<u8>> {
    if proto.len() > MAX_PROTO {
        return None;
    }
    let top = fields(proto)?;
    let old_sub: Vec<Field> = match top.iter().rev().find(|f| f.number == 11 && f.wire == 2) {
        Some(f) => fields(f.value)?,
        None => Vec::new(),
    };
    let mut sub = Vec::new();
    let mut wrapper = Vec::new();
    put_bytes(&mut wrapper, 1, status.as_str().as_bytes());
    put_bytes(&mut sub, 1, &wrapper);
    if let Some(c) = custom.filter(|c| !c.is_empty()) {
        let mut cs = Vec::new();
        if !c.text.is_empty() {
            put_bytes(&mut cs, 1, c.text.as_bytes());
        }
        if let Some(id) = c.emoji_id {
            put_fixed64(&mut cs, 2, id);
        }
        if !c.emoji.is_empty() {
            put_bytes(&mut cs, 3, c.emoji.as_bytes());
        }
        if let Some(t) = c.expires_at_ms {
            put_fixed64(&mut cs, 4, t);
        }
        put_bytes(&mut sub, 2, &cs);
    }
    for f in old_sub.iter().filter(|f| matches!(f.number, 3 | 5)) {
        sub.extend_from_slice(f.raw);
    }
    let mut out = Vec::with_capacity(sub.len() + 8);
    put_bytes(&mut out, 11, &sub);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_activities_follow_the_custom_status() {
        let custom = CustomStatus {
            text: "hola".into(),
            ..Default::default()
        };
        let game = crate::activity::game("Tetris", 5);
        let op = |s| -> Value {
            serde_json::from_str(&presence_update_with(
                s,
                Some(&custom),
                1,
                std::slice::from_ref(&game),
            ))
            .unwrap()
        };
        let v = op(Status::Idle);
        assert_eq!(v["d"]["activities"][0]["type"], 4);
        assert_eq!(v["d"]["activities"][1]["name"], "Tetris");
        // Invisible no cuenta a qué se juega.
        assert_eq!(
            op(Status::Invisible)["d"]["activities"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_server_emoji_keeps_its_id() {
        let custom = CustomStatus {
            emoji: "un_nombre_bastante_largo".into(),
            emoji_id: Some(123),
            ..Default::default()
        }
        .clean();
        assert_eq!(custom.emoji, "un_nombre_bastante_largo");
        let op: Value =
            serde_json::from_str(&presence_update(Status::Online, Some(&custom), 1)).unwrap();
        let e = &op["d"]["activities"][0]["emoji"];
        assert_eq!(
            (&e["id"], &e["name"]),
            (&json!("123"), &json!(custom.emoji))
        );
        // Y en los ajustes guardados, ida y vuelta.
        let blob = with_status(&[], Status::Online, Some(&custom)).unwrap();
        assert_eq!(read_status(&blob).1, Some(custom));
    }

    #[test]
    fn op3_shape() {
        let custom = CustomStatus {
            text: "Programando".into(),
            emoji: "💻".into(),
            ..Default::default()
        };
        let v: Value =
            serde_json::from_str(&presence_update(Status::Dnd, Some(&custom), 0)).unwrap();
        assert_eq!(v["op"], 3);
        assert_eq!(v["d"]["status"], "dnd");
        assert_eq!(v["d"]["afk"], false);
        assert_eq!(v["d"]["since"], 0);
        let a = &v["d"]["activities"][0];
        assert_eq!(a["type"], 4);
        assert_eq!(a["name"], "Custom Status");
        assert_eq!(a["state"], "Programando");
        assert_eq!(a["emoji"]["name"], "💻");
        // Caducado o vacío: sin actividad.
        let old = CustomStatus {
            expires_at_ms: Some(5),
            ..custom
        };
        let v: Value =
            serde_json::from_str(&presence_update(Status::Online, Some(&old), 10)).unwrap();
        assert_eq!(v["d"]["activities"], json!([]));
    }

    #[test]
    fn settings_requests() {
        let g = get_settings();
        assert_eq!(g.method, Method::Get);
        assert_eq!(g.path, "/users/@me/settings-proto/1");
        let p = patch_settings(&[1, 2, 3]);
        assert_eq!(p.method, Method::Patch);
        let v: Value = serde_json::from_str(p.body.as_deref().unwrap()).unwrap();
        assert_eq!(v["settings"], "AQID");
        assert_eq!(
            settings_blob(br#"{"settings":"AQID"}"#),
            Some(vec![1, 2, 3])
        );
        assert_eq!(settings_blob(br#"{"settings":""}"#), Some(vec![]));
        assert_eq!(settings_blob(b"{}"), None);
    }

    /// Un blob con otros ajustes (campo 4 y 13) y un status con
    /// show_current_game (3) y status_expires_at_ms (4).
    fn sample() -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, 4, &[0x08, 0x01]);
        let mut status = Vec::new();
        let mut w = Vec::new();
        put_bytes(&mut w, 1, b"idle");
        put_bytes(&mut status, 1, &w);
        let mut cs = Vec::new();
        put_bytes(&mut cs, 1, b"viejo");
        put_bytes(&mut status, 2, &cs);
        put_bytes(&mut status, 3, &[0x08, 0x01]);
        let mut exp = Vec::new();
        put_varint(&mut exp, 1 << 3);
        put_varint(&mut exp, 99);
        put_bytes(&mut status, 4, &exp);
        put_bytes(&mut out, 11, &status);
        put_bytes(&mut out, 13, &[0x08, 0x02]);
        out
    }

    #[test]
    fn reads_status_from_proto() {
        let (s, c) = read_status(&sample());
        assert_eq!(s, Some(Status::Idle));
        assert_eq!(c.unwrap().text, "viejo");
        assert_eq!(read_status(&[]), (None, None));
        assert_eq!(read_status(&[0xFF]), (None, None));
    }

    #[test]
    fn patch_sends_only_the_status_field() {
        let custom = CustomStatus {
            text: "Hola".into(),
            emoji: "🎮".into(),
            emoji_id: None,
            expires_at_ms: Some(1_800_000_000_000),
        };
        let out = with_status(&sample(), Status::Dnd, Some(&custom)).unwrap();
        let (s, c) = read_status(&out);
        assert_eq!(s, Some(Status::Dnd));
        assert_eq!(c.as_ref(), Some(&custom));
        // Solo el campo 11: el PATCH sustituye cada campo de primer nivel
        // enviado, así que reenviar el resto podría pisar otros ajustes.
        let top = fields(&out).unwrap();
        let numbers: Vec<u64> = top.iter().map(|f| f.number).collect();
        assert_eq!(numbers, [11]);
        let sub = fields(top[0].value).unwrap();
        let sub_numbers: Vec<u64> = sub.iter().map(|f| f.number).collect();
        // show_current_game sigue; status_expires_at_ms se quita.
        assert_eq!(sub_numbers, [1, 2, 3]);
        // expires_at_ms va como fixed64 (wire 1).
        let cs = fields(sub[1].value).unwrap();
        assert_eq!(cs.iter().find(|f| f.number == 4).unwrap().wire, 1);
        assert_eq!(
            cs.iter().find(|f| f.number == 3).unwrap().value,
            "🎮".as_bytes()
        );
    }

    #[test]
    fn clearing_omits_the_custom_status() {
        let out = with_status(&sample(), Status::Online, None).unwrap();
        let (s, c) = read_status(&out);
        assert_eq!(s, Some(Status::Online));
        assert_eq!(c, None);
        // Sin status previo, también sale solo el 11.
        let out = with_status(&[], Status::Invisible, None).unwrap();
        assert_eq!(read_status(&out).0, Some(Status::Invisible));
        assert_eq!(fields(&out).unwrap().len(), 1);
        assert!(with_status(&[0x0A, 0x05], Status::Online, None).is_none());
    }

    #[test]
    fn custom_status_cleaning_and_expiry() {
        let c = CustomStatus {
            text: format!("  {}\n", "a".repeat(200)),
            emoji: " 🔥 ".into(),
            emoji_id: None,
            expires_at_ms: Some(100),
        }
        .clean();
        assert_eq!(c.text.chars().count(), MAX_CUSTOM_TEXT);
        assert_eq!(c.emoji, "🔥");
        assert!(c.active(99));
        assert!(!c.active(100));
        assert!(!CustomStatus::default().active(0));
    }

    #[test]
    fn status_names() {
        for s in [Status::Online, Status::Idle, Status::Dnd, Status::Invisible] {
            assert_eq!(Status::parse(s.as_str()), Some(s));
        }
        assert_eq!(Status::parse("offline"), None);
    }
}
