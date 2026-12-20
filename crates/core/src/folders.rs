//! Carpetas de servidores de la cuenta, solo lectura: el orden del carril y
//! qué servidores van juntos.
//!
//! Esquema (discord-protos, `PreloadedUserSettings`): `guild_folders = 14 {
//! folders = 1 (repetido) { guild_ids = 1 (fixed64 repetido), id = 2
//! (Int64Value), name = 3 (StringValue), color = 4 (UInt64Value) } }`. Una
//! entrada sin `id` es un servidor suelto.

use compact_str::CompactString;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::presence::{Field, as_str, as_u64, fields};
use crate::store::MAX_GUILDS;

/// Nombre de carpeta más largo que se guarda.
const MAX_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildFolder {
    /// `None`: no es una carpeta, son servidores sueltos en su sitio.
    pub id: Option<u64>,
    pub name: CompactString,
    /// 0xRRGGBB; `None`: el color por defecto.
    pub color: Option<u32>,
    pub guilds: Box<[u64]>,
}

fn name(s: &str) -> CompactString {
    s.chars().take(MAX_NAME).collect()
}

/// El campo 1 de un envoltorio (`Int64Value`, `StringValue`…). Un valor por
/// defecto viaja como envoltorio vacío.
fn wrapped<'a, T: Default>(f: &Field<'a>, read: impl Fn(&Field<'a>) -> Option<T>) -> Option<T> {
    if f.wire != 2 {
        return None;
    }
    let inner = fields(f.value)?;
    match inner.iter().rev().find(|f| f.number == 1) {
        Some(v) => read(v),
        None => Some(T::default()),
    }
}

/// `guild_ids`: empaquetados (lo normal) o uno por campo.
fn push_ids(f: &Field, out: &mut Vec<u64>) {
    let room = MAX_GUILDS.saturating_sub(out.len());
    if f.wire == 2 {
        let ids = f
            .value
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c));
        out.extend(ids.take(room));
    } else if room > 0 {
        out.extend(as_u64(f));
    }
}

/// Las carpetas de un blob de ajustes; `None` si no las trae (una
/// actualización parcial de otra cosa) o está mal formado.
pub fn read(proto: &[u8]) -> Option<Vec<GuildFolder>> {
    let top = fields(proto)?;
    let msg = top.iter().rev().find(|f| f.number == 14 && f.wire == 2)?;
    let list = fields(msg.value)?
        .iter()
        .filter(|f| f.number == 1 && f.wire == 2)
        .take(MAX_GUILDS)
        .filter_map(|f| {
            let mut ids = Vec::new();
            let mut out = GuildFolder {
                id: None,
                name: CompactString::default(),
                color: None,
                guilds: Box::default(),
            };
            for f in &fields(f.value)? {
                match f.number {
                    1 => push_ids(f, &mut ids),
                    2 => out.id = wrapped(f, as_u64),
                    3 => {
                        out.name = wrapped(f, |f| as_str(f).map(name)).unwrap_or_default();
                    }
                    4 => out.color = wrapped(f, as_u64).and_then(|c| u32::try_from(c).ok()),
                    _ => {}
                }
            }
            out.guilds = ids.into();
            (!out.guilds.is_empty()).then_some(out)
        })
        .collect();
    Some(list)
}

/// Las de `user_settings.guild_folders` (JSON), para un READY sin proto.
pub fn from_json(settings: &RawValue) -> Option<Vec<GuildFolder>> {
    #[derive(Deserialize)]
    struct Settings {
        guild_folders: Vec<serde_json::Value>,
    }
    let s: Settings = serde_json::from_str(settings.get()).ok()?;
    let id = |v: &serde_json::Value| match v {
        serde_json::Value::String(s) => s.parse().ok(),
        // Los de carpeta pueden ser negativos: aquí solo identifican.
        v => v.as_u64().or_else(|| v.as_i64().map(|i| i as u64)),
    };
    Some(
        s.guild_folders
            .iter()
            .take(MAX_GUILDS)
            .filter_map(|f| {
                let guilds: Box<[u64]> = f["guild_ids"]
                    .as_array()?
                    .iter()
                    .take(MAX_GUILDS)
                    .filter_map(id)
                    .collect();
                (!guilds.is_empty()).then(|| GuildFolder {
                    id: id(&f["id"]),
                    name: f["name"].as_str().map(name).unwrap_or_default(),
                    color: f["color"].as_u64().and_then(|c| u32::try_from(c).ok()),
                    guilds,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::presence::put_bytes;

    /// Un blob con una carpeta (id, nombre y color) y un servidor suelto.
    pub(crate) fn blob() -> Vec<u8> {
        let ids = |list: &[u64]| -> Vec<u8> { list.iter().flat_map(|i| i.to_le_bytes()).collect() };
        let mut folder = Vec::new();
        put_bytes(&mut folder, 1, &ids(&[20, 10]));
        put_bytes(&mut folder, 2, &[0x08, 0x2A]);
        let mut n = Vec::new();
        put_bytes(&mut n, 1, "Juegos".as_bytes());
        put_bytes(&mut folder, 3, &n);
        // 0xFF0000 en varint.
        put_bytes(&mut folder, 4, &[0x08, 0x80, 0x80, 0xFC, 0x07]);
        let mut single = Vec::new();
        put_bytes(&mut single, 1, &ids(&[30]));
        let mut all = Vec::new();
        put_bytes(&mut all, 1, &folder);
        put_bytes(&mut all, 1, &single);
        let mut out = Vec::new();
        put_bytes(&mut out, 14, &all);
        out
    }

    fn expected() -> Vec<GuildFolder> {
        vec![
            GuildFolder {
                id: Some(42),
                name: "Juegos".into(),
                color: Some(0xFF_0000),
                guilds: [20, 10].into(),
            },
            GuildFolder {
                id: None,
                name: "".into(),
                color: None,
                guilds: [30].into(),
            },
        ]
    }

    #[test]
    fn reads_the_proto() {
        assert_eq!(read(&blob()), Some(expected()));
        // Sin el campo 14 o roto: no se sabe nada de las carpetas.
        assert_eq!(read(&[]), None);
        assert_eq!(read(&[0x72, 0x05, 0x01]), None);
    }

    #[test]
    fn unpacked_ids_and_black_color() {
        let mut folder = vec![0x09];
        folder.extend_from_slice(&7u64.to_le_bytes());
        put_bytes(&mut folder, 2, &[0x08, 0x01]);
        // UInt64Value vacío: 0, negro.
        put_bytes(&mut folder, 4, &[]);
        let (mut all, mut out) = (Vec::new(), Vec::new());
        put_bytes(&mut all, 1, &folder);
        put_bytes(&mut out, 14, &all);
        let f = &read(&out).unwrap()[0];
        assert_eq!((f.id, f.color, &f.guilds[..]), (Some(1), Some(0), &[7][..]));
    }

    #[test]
    fn reads_the_json() {
        let raw = RawValue::from_string(
            r#"{"guild_folders":[
                {"id":42,"name":"Juegos","color":16711680,"guild_ids":["20","10"]},
                {"id":null,"name":null,"color":null,"guild_ids":["30"]},
                {"id":7,"guild_ids":[]}]}"#
                .into(),
        )
        .unwrap();
        assert_eq!(from_json(&raw), Some(expected()));
        let none = RawValue::from_string("{}".into()).unwrap();
        assert_eq!(from_json(&none), None);
    }
}
