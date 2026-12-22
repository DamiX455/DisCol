//! Lo que un mensaje trae además de su texto: componentes (v1 y v2),
//! mensajes reenviados, encuestas, stickers y los datos de los mensajes de
//! sistema. Todo acotado y aplanado al recibirlo: el cliente solo guarda lo
//! que dibuja, y un mensaje corriente no paga nada (`Message::extra` es
//! `None`).

use crate::model::{
    Attachment, Embed, Lenient, MAX_CONTENT_CHARS, Message, RawEmoji, User, attachments, embeds,
    lenient_u32, optional_text, optional_url, snowflake,
};
use compact_str::CompactString;
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use smallvec::SmallVec;

/// `flags` del mensaje: su contenido son componentes v2 (sin `content`).
pub const IS_COMPONENTS_V2: u32 = 1 << 15;
/// Trozos de componentes guardados por mensaje, como mucho.
pub const MAX_PARTS: usize = 64;
const MAX_DEPTH: u8 = 6;
const MAX_STICKERS: usize = 3;
const MAX_POLL_ANSWERS: usize = 10;
const MAX_LABEL_CHARS: usize = 80;
const MAX_PLACEHOLDER_CHARS: usize = 150;
const MAX_POLL_TEXT_CHARS: usize = 300;
const MAX_FILENAME_CHARS: usize = 255;

/// Un trozo dibujable de los componentes, ya aplanado en orden de lectura.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// TextDisplay: markdown.
    Text(CompactString),
    /// Thumbnail o elemento de una MediaGallery.
    Media {
        url: CompactString,
        width: Option<u32>,
        height: Option<u32>,
        spoiler: bool,
    },
    /// Componente File: el nombre del archivo.
    File {
        name: CompactString,
        spoiler: bool,
    },
    Separator,
    /// Botón: solo los de tipo enlace llevan `url`.
    Button {
        label: CompactString,
        url: Option<CompactString>,
    },
    /// Menú de selección: su texto de ayuda.
    Select(CompactString),
    /// Empieza un Container: color de acento (0xRRGGBB) y spoiler.
    Open {
        accent: Option<u32>,
        spoiler: bool,
    },
    /// Termina el Container abierto.
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sticker {
    pub id: u64,
    pub name: CompactString,
    /// 1 PNG, 2 APNG, 3 Lottie, 4 GIF.
    pub format: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollAnswer {
    pub id: u32,
    pub text: CompactString,
    pub votes: u32,
    pub me: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Poll {
    pub question: CompactString,
    pub answers: SmallVec<[PollAnswer; 4]>,
    pub multiselect: bool,
    /// Discord ya contó los votos y la encuesta terminó.
    pub finalized: bool,
    /// Hay recuento (puede faltar en mensajes muy viejos).
    pub counted: bool,
}

/// El mensaje original de un reenvío (`message_snapshots[0].message`).
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub content: CompactString,
    pub attachments: SmallVec<[Attachment; 1]>,
    pub embeds: SmallVec<[Embed; 1]>,
    pub stickers: SmallVec<[Sticker; 1]>,
    pub parts: Vec<Part>,
}

/// Llamada de un MD (mensaje de tipo 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallInfo {
    /// Fin de la llamada en ms Unix; `None` mientras sigue.
    pub ended_ms: Option<u64>,
    pub participants: u32,
}

/// Todo lo que no es texto, adjuntos ni embeds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extra {
    pub parts: Vec<Part>,
    pub stickers: SmallVec<[Sticker; 1]>,
    pub poll: Option<Poll>,
    pub forwarded: Option<Box<Snapshot>>,
    /// Comando de barra que generó el mensaje (`/nombre`).
    pub command: Option<CompactString>,
    /// Primer usuario mencionado: a quién añadieron o quitaron de un grupo.
    pub target: Option<u64>,
    pub call: Option<CallInfo>,
    /// Hilo abierto a partir de este mensaje.
    pub thread: Option<Box<ThreadRef>>,
    /// El mensaje al que responde, por si no está entre los cargados.
    pub quoted: Option<Box<Quoted>>,
    /// Cómo se llaman los mencionados en el texto.
    pub names: Vec<(u64, CompactString)>,
}

/// Lo que se enseña de un mensaje citado.
#[derive(Debug, Clone, PartialEq)]
pub struct Quoted {
    pub author: User,
    /// Ver [`quote`].
    pub text: CompactString,
}

/// Caracteres de un mensaje citado.
const MAX_QUOTE: usize = 120;

/// Una línea que resume `m` al citarlo: su texto (aún con marcas) o, si no
/// tiene, qué es. Nunca vacía.
pub fn quote(m: &Message) -> CompactString {
    let content = m.content.trim();
    if crate::text::visible(content) {
        let gif = content.starts_with("https://")
            && !content.contains(char::is_whitespace)
            && (["tenor.com/", "klipy.com/", "giphy.com/"]
                .iter()
                .any(|h| content.contains(h))
                || content
                    .split('?')
                    .next()
                    .is_some_and(|u| u.ends_with(".gif")));
        if gif {
            return "GIF".into();
        }
        let mut lines = content.lines().filter(|l| crate::text::visible(l));
        let line = lines.next().unwrap_or(content);
        let mut out: CompactString = line.chars().take(MAX_QUOTE).collect();
        if lines.next().is_some() || line.chars().count() > MAX_QUOTE {
            out.push('…');
        }
        return out;
    }
    if let Some(a) = m.attachments.first() {
        let kind = a.content_type.as_deref().unwrap_or("");
        let what = if a.wave.is_some() {
            t!("Mensaje de voz")
        } else if kind == "image/gif" {
            "GIF"
        } else if kind.starts_with("image/") {
            t!("Foto")
        } else if kind.starts_with("video/") {
            t!("Vídeo")
        } else if kind.starts_with("audio/") {
            t!("Audio")
        } else {
            return tf!("Archivo: {}", crate::text::display_line(&a.filename)).into();
        };
        return what.into();
    }
    if let Some(x) = m.extra.as_deref() {
        if let Some(s) = x.stickers.first() {
            return tf!("Sticker: {}", crate::text::display_line(&s.name)).into();
        }
        if x.poll.is_some() {
            return t!("Encuesta").into();
        }
        if x.forwarded.is_some() {
            return t!("Mensaje reenviado").into();
        }
        if x.call.is_some() {
            return t!("Llamada").into();
        }
    }
    if let Some(e) = m.embeds.first() {
        let title = crate::text::display_line(e.title.as_deref().unwrap_or(""));
        return if title.is_empty() {
            t!("Contenido incrustado").into()
        } else {
            title.into()
        };
    }
    t!("Mensaje").into()
}

/// El hilo de un mensaje tal como venía en él (puede estar archivado y no
/// figurar en el Store).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadRef {
    pub id: u64,
    pub name: CompactString,
    pub messages: u32,
}

/// `thread` de un mensaje. Nunca hace fallar el mensaje.
pub(crate) fn thread<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<ThreadRef>>, D::Error> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(deserialize_with = "snowflake::deserialize")]
        id: u64,
        #[serde(default, deserialize_with = "optional_text::<_, MAX_LABEL_CHARS>")]
        name: Option<CompactString>,
        #[serde(default, deserialize_with = "lenient_u32")]
        message_count: Option<u32>,
    }
    let raw = Option::<Lenient<Raw>>::deserialize(d)?;
    Ok(raw.and_then(|t| t.0).map(|t| {
        Box::new(ThreadRef {
            id: t.id,
            name: t.name.unwrap_or_default(),
            messages: t.message_count.unwrap_or(0),
        })
    }))
}

impl Extra {
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
            && self.stickers.is_empty()
            && self.poll.is_none()
            && self.forwarded.is_none()
            && self.command.is_none()
            && self.target.is_none()
            && self.call.is_none()
            && self.thread.is_none()
            && self.quoted.is_none()
            && self.names.is_empty()
    }
}

// ------------------------------------------------------------------ wire

#[derive(Deserialize)]
struct RawMedia {
    #[serde(default, deserialize_with = "optional_url")]
    url: Option<CompactString>,
    #[serde(default, deserialize_with = "optional_url")]
    proxy_url: Option<CompactString>,
    #[serde(default, deserialize_with = "lenient_u32")]
    width: Option<u32>,
    #[serde(default, deserialize_with = "lenient_u32")]
    height: Option<u32>,
}

#[derive(Deserialize)]
struct RawItem {
    media: Lenient<RawMedia>,
    #[serde(default, deserialize_with = "lenient_bool")]
    spoiler: bool,
}

#[derive(Deserialize)]
struct RawComponent {
    #[serde(rename = "type", default, deserialize_with = "lenient_u32")]
    kind: Option<u32>,
    #[serde(default)]
    components: Option<Vec<Lenient<RawComponent>>>,
    #[serde(default)]
    accessory: Option<Lenient<Box<RawComponent>>>,
    #[serde(default, deserialize_with = "optional_text::<_, MAX_CONTENT_CHARS>")]
    content: Option<CompactString>,
    #[serde(default, deserialize_with = "optional_text::<_, MAX_LABEL_CHARS>")]
    label: Option<CompactString>,
    #[serde(default, deserialize_with = "optional_url")]
    url: Option<CompactString>,
    #[serde(default)]
    emoji: Option<Lenient<RawEmoji>>,
    #[serde(
        default,
        deserialize_with = "optional_text::<_, MAX_PLACEHOLDER_CHARS>"
    )]
    placeholder: Option<CompactString>,
    #[serde(default)]
    media: Option<Lenient<RawMedia>>,
    #[serde(default)]
    items: Option<Vec<Lenient<RawItem>>>,
    #[serde(default)]
    file: Option<Lenient<RawMedia>>,
    #[serde(default, deserialize_with = "optional_text::<_, MAX_FILENAME_CHARS>")]
    name: Option<CompactString>,
    #[serde(default, deserialize_with = "lenient_bool")]
    spoiler: bool,
    #[serde(default, deserialize_with = "lenient_u32")]
    accent_color: Option<u32>,
}

fn lenient_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Option::<Lenient<bool>>::deserialize(d)?
        .and_then(|b| b.0)
        .unwrap_or(false))
}

fn media_part(m: &RawMedia, spoiler: bool) -> Option<Part> {
    let url = m.proxy_url.clone().or_else(|| m.url.clone())?;
    Some(Part::Media {
        url,
        width: m.width,
        height: m.height,
        spoiler,
    })
}

/// Nombre de un archivo a partir de su URL (`attachment://foto.png`).
fn file_name(url: &str) -> CompactString {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/').next().unwrap_or(path).into()
}

fn flatten(c: &RawComponent, depth: u8, out: &mut Vec<Part>) {
    if depth > MAX_DEPTH {
        return;
    }
    let push = |p: Part, out: &mut Vec<Part>| {
        if out.len() < MAX_PARTS {
            out.push(p);
        }
    };
    let children = |out: &mut Vec<Part>| {
        for child in c.components.iter().flatten().filter_map(|x| x.0.as_ref()) {
            flatten(child, depth + 1, out);
        }
    };
    match c.kind.unwrap_or(0) {
        // ActionRow.
        1 => children(out),
        // Botón: etiqueta, si no el emoji, si no «Botón».
        2 => {
            let label = c
                .label
                .clone()
                .filter(|l| !l.trim().is_empty())
                .or_else(|| {
                    c.emoji
                        .as_ref()
                        .and_then(|e| e.0.as_ref())
                        .and_then(|e| e.name.clone())
                })
                .unwrap_or_else(|| t!("Botón").into());
            push(
                Part::Button {
                    label,
                    url: c.url.clone(),
                },
                out,
            );
        }
        // Menús de selección (texto, usuario, rol, mencionable, canal).
        3 | 5 | 6 | 7 | 8 => push(
            Part::Select(
                c.placeholder
                    .clone()
                    .unwrap_or_else(|| t!("Elige una opción").into()),
            ),
            out,
        ),
        // Section: sus textos y luego el accesorio (miniatura o botón).
        9 => {
            children(out);
            if let Some(acc) = c.accessory.as_ref().and_then(|a| a.0.as_ref()) {
                flatten(acc, depth + 1, out);
            }
        }
        10 => {
            if let Some(t) = c.content.clone().filter(|t| !t.trim().is_empty()) {
                push(Part::Text(t), out);
            }
        }
        11 => {
            if let Some(p) = c
                .media
                .as_ref()
                .and_then(|m| m.0.as_ref())
                .and_then(|m| media_part(m, c.spoiler))
            {
                push(p, out);
            }
        }
        12 => {
            for item in c.items.iter().flatten().filter_map(|x| x.0.as_ref()) {
                if let Some(p) = item
                    .media
                    .0
                    .as_ref()
                    .and_then(|m| media_part(m, item.spoiler))
                {
                    push(p, out);
                }
            }
        }
        13 => {
            let name = c.name.clone().or_else(|| {
                c.file
                    .as_ref()
                    .and_then(|f| f.0.as_ref())
                    .and_then(|f| f.url.as_deref())
                    .map(file_name)
            });
            if let Some(name) = name {
                push(
                    Part::File {
                        name,
                        spoiler: c.spoiler,
                    },
                    out,
                );
            }
        }
        14 => push(Part::Separator, out),
        17 => {
            // Un contenedor que no cabe entero no se abre.
            if out.len() + 2 > MAX_PARTS {
                return;
            }
            out.push(Part::Open {
                accent: c.accent_color.map(|a| a & 0x00FF_FFFF),
                spoiler: c.spoiler,
            });
            // Hueco reservado para el cierre.
            let mut inner = Vec::new();
            children(&mut inner);
            let room = MAX_PARTS - out.len() - 1;
            inner.truncate(room);
            // Contenedores anidados no existen en Discord: se aplanan.
            inner.retain(|p| !matches!(p, Part::Open { .. } | Part::Close));
            out.extend(inner);
            out.push(Part::Close);
        }
        // Label, TextInput, FileUpload… solo existen en formularios.
        _ => {}
    }
}

/// `components` de un mensaje, aplanados. Nunca hace fallar el mensaje.
pub(crate) fn components<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Part>, D::Error> {
    let raw: &'de RawValue = Deserialize::deserialize(d)?;
    let list: Vec<Lenient<RawComponent>> = serde_json::from_str(raw.get()).unwrap_or_default();
    let mut out = Vec::new();
    for c in list.iter().filter_map(|c| c.0.as_ref()) {
        flatten(c, 0, &mut out);
    }
    Ok(out)
}

#[derive(Deserialize)]
struct RawSticker {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    #[serde(default, deserialize_with = "optional_text::<_, MAX_LABEL_CHARS>")]
    name: Option<CompactString>,
    #[serde(default, deserialize_with = "lenient_u32")]
    format_type: Option<u32>,
}

pub(crate) fn stickers<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<SmallVec<[Sticker; 1]>, D::Error> {
    let raw: &'de RawValue = Deserialize::deserialize(d)?;
    let list: Vec<Lenient<RawSticker>> = serde_json::from_str(raw.get()).unwrap_or_default();
    Ok(list
        .into_iter()
        .filter_map(|s| s.0)
        .filter(|s| s.id != 0)
        .take(MAX_STICKERS)
        .map(|s| Sticker {
            id: s.id,
            name: s.name.unwrap_or_else(|| t!("Sticker").into()),
            format: u8::try_from(s.format_type.unwrap_or(1)).unwrap_or(0),
        })
        .collect())
}

#[derive(Deserialize)]
struct RawPollMedia {
    #[serde(default, deserialize_with = "optional_text::<_, MAX_POLL_TEXT_CHARS>")]
    text: Option<CompactString>,
    #[serde(default)]
    emoji: Option<Lenient<RawEmoji>>,
}

#[derive(Deserialize)]
struct RawAnswer {
    #[serde(default, deserialize_with = "lenient_u32")]
    answer_id: Option<u32>,
    poll_media: Lenient<RawPollMedia>,
}

#[derive(Deserialize)]
struct RawCount {
    #[serde(default, deserialize_with = "lenient_u32")]
    id: Option<u32>,
    #[serde(default, deserialize_with = "lenient_u32")]
    count: Option<u32>,
    #[serde(default, deserialize_with = "lenient_bool")]
    me_voted: bool,
}

#[derive(Deserialize)]
struct RawResults {
    #[serde(default, deserialize_with = "lenient_bool")]
    is_finalized: bool,
    #[serde(default)]
    answer_counts: Vec<Lenient<RawCount>>,
}

#[derive(Deserialize)]
struct RawPoll {
    question: Lenient<RawPollMedia>,
    #[serde(default)]
    answers: Vec<Lenient<RawAnswer>>,
    #[serde(default, deserialize_with = "lenient_bool")]
    allow_multiselect: bool,
    #[serde(default)]
    results: Option<Lenient<RawResults>>,
}

fn media_text(m: Option<&RawPollMedia>) -> CompactString {
    let Some(m) = m else {
        return CompactString::default();
    };
    let emoji = m
        .emoji
        .as_ref()
        .and_then(|e| e.0.as_ref())
        .and_then(|e| e.name.as_deref())
        .filter(|n| !n.is_empty());
    match (emoji, m.text.as_deref().filter(|t| !t.is_empty())) {
        (Some(e), Some(t)) if e.chars().count() <= 2 => compact_str::format_compact!("{e} {t}"),
        (_, Some(t)) => t.into(),
        (Some(e), None) => e.into(),
        (None, None) => CompactString::default(),
    }
}

pub(crate) fn poll<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Poll>, D::Error> {
    let raw: &'de RawValue = Deserialize::deserialize(d)?;
    let Ok(Some(p)) = serde_json::from_str::<Option<RawPoll>>(raw.get()) else {
        return Ok(None);
    };
    let results = p.results.and_then(|r| r.0);
    let counts: Vec<&RawCount> = results
        .as_ref()
        .map(|r| {
            r.answer_counts
                .iter()
                .filter_map(|c| c.0.as_ref())
                .collect()
        })
        .unwrap_or_default();
    let answers = p
        .answers
        .iter()
        .filter_map(|a| a.0.as_ref())
        .take(MAX_POLL_ANSWERS)
        .map(|a| {
            let id = a.answer_id.unwrap_or(0);
            let c = counts.iter().find(|c| c.id == Some(id));
            PollAnswer {
                id,
                text: media_text(a.poll_media.0.as_ref()),
                votes: c.and_then(|c| c.count).unwrap_or(0),
                me: c.is_some_and(|c| c.me_voted),
            }
        })
        .collect();
    Ok(Some(Poll {
        question: media_text(p.question.0.as_ref()),
        answers,
        multiselect: p.allow_multiselect,
        finalized: results.as_ref().is_some_and(|r| r.is_finalized),
        counted: results.is_some(),
    }))
}

#[derive(Deserialize)]
struct RawSnapshotMessage {
    #[serde(
        default,
        deserialize_with = "crate::model::bounded_text::<_, MAX_CONTENT_CHARS>"
    )]
    content: CompactString,
    #[serde(default, deserialize_with = "attachments")]
    attachments: SmallVec<[Attachment; 1]>,
    #[serde(default, deserialize_with = "embeds")]
    embeds: SmallVec<[Embed; 1]>,
    #[serde(default, deserialize_with = "stickers")]
    sticker_items: SmallVec<[Sticker; 1]>,
    #[serde(default, deserialize_with = "components")]
    components: Vec<Part>,
}

#[derive(Deserialize)]
struct RawSnapshot {
    message: RawSnapshotMessage,
}

/// Solo el primer `message_snapshots` (Discord manda uno).
pub(crate) fn snapshot<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<Snapshot>>, D::Error> {
    let raw: &'de RawValue = Deserialize::deserialize(d)?;
    let list: Vec<Lenient<RawSnapshot>> = serde_json::from_str(raw.get()).unwrap_or_default();
    Ok(list.into_iter().find_map(|s| s.0).map(|s| {
        let m = s.message;
        Box::new(Snapshot {
            content: m.content,
            attachments: m.attachments,
            embeds: m.embeds,
            stickers: m.sticker_items,
            parts: m.components,
        })
    }))
}

#[derive(Deserialize)]
struct RawCommand {
    #[serde(default, deserialize_with = "optional_text::<_, MAX_LABEL_CHARS>")]
    name: Option<CompactString>,
}

pub(crate) fn command<'de, D: Deserializer<'de>>(d: D) -> Result<Option<CompactString>, D::Error> {
    Ok(Option::<Lenient<RawCommand>>::deserialize(d)?
        .and_then(|c| c.0)
        .and_then(|c| c.name)
        .filter(|n| !n.trim().is_empty()))
}

#[derive(Deserialize)]
struct RawCall {
    #[serde(default)]
    participants: Vec<serde::de::IgnoredAny>,
    #[serde(default, deserialize_with = "optional_text::<_, 64>")]
    ended_timestamp: Option<CompactString>,
}

pub(crate) fn call<'de, D: Deserializer<'de>>(d: D) -> Result<Option<CallInfo>, D::Error> {
    Ok(Option::<Lenient<RawCall>>::deserialize(d)?
        .and_then(|c| c.0)
        .map(|c| CallInfo {
            ended_ms: c
                .ended_timestamp
                .as_deref()
                .and_then(crate::model::parse_iso_ms),
            participants: u32::try_from(c.participants.len()).unwrap_or(u32::MAX),
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parts(v: serde_json::Value) -> Vec<Part> {
        #[derive(Deserialize)]
        struct W {
            #[serde(deserialize_with = "components")]
            c: Vec<Part>,
        }
        serde_json::from_str::<W>(&json!({ "c": v }).to_string())
            .unwrap()
            .c
    }

    #[test]
    fn components_v2_flatten_in_reading_order() {
        let p = parts(json!([
            { "type": 17, "accent_color": 0x11223344u32, "components": [
                { "type": 9, "components": [ { "type": 10, "content": "# Título" } ],
                  "accessory": { "type": 11, "media": { "url": "https://cdn.discordapp.com/a.png",
                    "proxy_url": "https://media.discordapp.net/a.png", "width": 64, "height": 32 } } },
                { "type": 14, "divider": true },
                { "type": 12, "items": [ { "media": { "url": "https://cdn.discordapp.com/b.png" }, "spoiler": true } ] },
                { "type": 13, "file": { "url": "attachment://notas.txt" } },
                { "type": 1, "components": [
                    { "type": 2, "style": 5, "label": "Web", "url": "https://example.org" },
                    { "type": 2, "style": 1, "emoji": { "name": "👍" } },
                    { "type": 3, "placeholder": "Elige" }
                ] }
            ] },
            { "type": 99 },
            "basura"
        ]));
        assert_eq!(
            p,
            vec![
                Part::Open {
                    accent: Some(0x223344),
                    spoiler: false
                },
                Part::Text("# Título".into()),
                Part::Media {
                    url: "https://media.discordapp.net/a.png".into(),
                    width: Some(64),
                    height: Some(32),
                    spoiler: false
                },
                Part::Separator,
                Part::Media {
                    url: "https://cdn.discordapp.com/b.png".into(),
                    width: None,
                    height: None,
                    spoiler: true
                },
                Part::File {
                    name: "notas.txt".into(),
                    spoiler: false
                },
                Part::Button {
                    label: "Web".into(),
                    url: Some("https://example.org".into())
                },
                Part::Button {
                    label: "👍".into(),
                    url: None
                },
                Part::Select("Elige".into()),
                Part::Close,
            ]
        );
    }

    #[test]
    fn parts_are_bounded_and_containers_stay_closed() {
        let many: Vec<_> = (0..200)
            .map(|i| json!({ "type": 10, "content": format!("t{i}") }))
            .collect();
        let p = parts(json!([ { "type": 17, "components": many } ]));
        assert_eq!(p.len(), MAX_PARTS);
        assert_eq!(
            p.first(),
            Some(&Part::Open {
                accent: None,
                spoiler: false
            })
        );
        assert_eq!(p.last(), Some(&Part::Close));
        assert!(parts(json!("no es una lista")).is_empty());
        assert!(parts(json!(null)).is_empty());
    }

    fn store() -> crate::store::Store {
        let mut s = crate::store::Store::new();
        let ready = json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "name": "G", "channels": [{"id": 5, "type": 0, "name": "g"}]}]
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        s.open_channel(5);
        s
    }

    fn dispatch(s: &mut crate::store::Store, kind: &str, v: serde_json::Value) {
        s.apply_dispatch(kind, &serde_json::value::to_raw_value(&v).unwrap())
            .unwrap();
    }

    #[test]
    fn message_fields_reach_the_store() {
        let mut s = store();
        dispatch(
            &mut s,
            "MESSAGE_CREATE",
            json!({
                "id": 10, "channel_id": 5, "guild_id": 9, "type": 7,
                "author": {"id": 2, "username": "ana"}, "content": ""
            }),
        );
        dispatch(
            &mut s,
            "MESSAGE_CREATE",
            json!({
                "id": 11, "channel_id": 5, "guild_id": 9,
                "author": {"id": 2, "username": "ana"}, "content": "",
                "message_reference": {"type": 1, "message_id": "3"},
                "message_snapshots": [{"message": {"content": "original", "attachments": [],
                    "embeds": [{"fields": [{"name": "n", "value": "v", "inline": true}],
                                "footer": {"text": "pie"}, "author": {"name": "Bot"}}],
                    "sticker_items": [{"id": "77", "name": "hola", "format_type": 1}]}}],
                "interaction_metadata": {"name": "jugar", "type": 2}
            }),
        );
        dispatch(
            &mut s,
            "MESSAGE_CREATE",
            json!({
                "id": 12, "channel_id": 5, "guild_id": 9,
                "author": {"id": 2, "username": "ana"}, "content": "normal"
            }),
        );
        let m = s.messages(5);
        assert_eq!(m[0].kind, 7);
        let x = m[1].extra.as_deref().unwrap();
        let f = x.forwarded.as_deref().unwrap();
        assert_eq!(f.content, "original");
        assert_eq!(f.stickers[0].name, "hola");
        assert_eq!(f.embeds[0].fields[0].value, "v");
        assert_eq!(f.embeds[0].footer.as_deref(), Some("pie"));
        assert_eq!(f.embeds[0].author.as_deref(), Some("Bot"));
        assert_eq!(x.command.as_deref(), Some("jugar"));
        // Un mensaje corriente no guarda nada extra.
        assert!(m[2].extra.is_none());
    }

    #[test]
    fn poll_votes_and_component_edits() {
        let mut s = store();
        dispatch(
            &mut s,
            "MESSAGE_CREATE",
            json!({
                "id": 10, "channel_id": 5, "guild_id": 9,
                "author": {"id": 2, "username": "ana"}, "content": "",
                "poll": {"question": {"text": "¿?"}, "answers": [
                    {"answer_id": 1, "poll_media": {"text": "Sí"}}],
                    "results": {"is_finalized": false, "answer_counts": []}}
            }),
        );
        let vote =
            |user: u64| json!({"user_id": user, "channel_id": 5, "message_id": 10, "answer_id": 1});
        dispatch(&mut s, "MESSAGE_POLL_VOTE_ADD", vote(2));
        dispatch(&mut s, "MESSAGE_POLL_VOTE_ADD", vote(1));
        // El eco de nuestro propio voto no cuenta dos veces.
        dispatch(&mut s, "MESSAGE_POLL_VOTE_ADD", vote(1));
        let poll = |s: &crate::store::Store| {
            s.messages(5)[0]
                .extra
                .as_ref()
                .unwrap()
                .poll
                .clone()
                .unwrap()
        };
        assert_eq!(
            (poll(&s).answers[0].votes, poll(&s).answers[0].me),
            (2, true)
        );
        dispatch(&mut s, "MESSAGE_POLL_VOTE_REMOVE", vote(1));
        assert_eq!(
            (poll(&s).answers[0].votes, poll(&s).answers[0].me),
            (1, false)
        );
        // Un bot edita sus botones: se sustituyen.
        dispatch(
            &mut s,
            "MESSAGE_UPDATE",
            json!({
                "id": 10, "channel_id": 5, "guild_id": 9,
                "components": [{"type": 1, "components": [{"type": 2, "label": "Nuevo"}]}]
            }),
        );
        let x = s.messages(5)[0].extra.clone().unwrap();
        assert_eq!(
            x.parts,
            vec![Part::Button {
                label: "Nuevo".into(),
                url: None
            }]
        );
        assert!(x.poll.is_some());
    }

    #[test]
    fn poll_with_results() {
        #[derive(Deserialize)]
        struct W {
            #[serde(deserialize_with = "poll")]
            p: Option<Poll>,
        }
        let w: W = serde_json::from_str(&json!({ "p": {
            "question": { "text": "¿Siguiente?" },
            "answers": [
                { "answer_id": 1, "poll_media": { "text": "A", "emoji": { "name": "🔥" } } },
                { "answer_id": 2, "poll_media": { "text": "B" } }
            ],
            "allow_multiselect": false,
            "results": { "is_finalized": true, "answer_counts": [
                { "id": 2, "count": 398, "me_voted": true }, { "id": 1, "count": 710, "me_voted": false } ] }
        }})
        .to_string())
        .unwrap();
        let p = w.p.unwrap();
        assert_eq!(p.question, "¿Siguiente?");
        assert!(p.finalized && p.counted && !p.multiselect);
        assert_eq!(p.answers[0].text, "🔥 A");
        assert_eq!((p.answers[0].votes, p.answers[0].me), (710, false));
        assert_eq!((p.answers[1].votes, p.answers[1].me), (398, true));
        // Sin resultados no se puede anunciar que nadie votó.
        let pending: W = serde_json::from_str(r#"{"p":{"question":{"text":"A"},"answers":[{"answer_id":1,"poll_media":{"text":"B"}}],"allow_multiselect":true}}"#).unwrap();
        let pending = pending.p.unwrap();
        assert!(pending.multiselect && !pending.counted && !pending.finalized);
        assert_eq!(pending.answers[0].text, "B");
        let bad: W = serde_json::from_str(r#"{ "p": 5 }"#).unwrap();
        assert!(bad.p.is_none());
    }

    #[test]
    fn replies_bring_what_they_answer() {
        let body = br#"[
            {"id":"5","channel_id":"9","type":19,"author":{"id":"2","username":"ana"},
             "content":"<@3> <@4>",
             "mentions":[{"id":"3","username":"pickle","global_name":"\u3164"},
                         {"id":"4","username":"x","member":{"nick":"Equis"}}],
             "message_reference":{"message_id":"1","channel_id":"9"},
             "referenced_message":{"id":"1","channel_id":"9","author":{"id":"3","username":"pickle"},
                "content":"","attachments":[{"id":"7","filename":"a.png","url":"https://cdn.discordapp.com/a.png","content_type":"image/png"}]}},
            {"id":"6","channel_id":"9","type":19,"author":{"id":"2","username":"ana"},"content":"b",
             "message_reference":{"message_id":"1"},"referenced_message":null},
            {"id":"7","channel_id":"9","author":{"id":"2","username":"ana"},
             "content":"https://tenor.com/view/gato-1"}
        ]"#;
        let m = crate::store::parse_messages(body, 1).unwrap();
        let x = m[0].extra.as_deref().unwrap();
        let q = x.quoted.as_deref().unwrap();
        assert_eq!((q.author.id, q.text.as_str()), (3, "Foto"));
        assert_eq!(x.names, [(3, "pickle".into()), (4, "Equis".into())]);
        assert!(m[1].extra.is_none());
        assert_eq!(quote(&m[2]), "GIF");
        assert_eq!(quote(&m[1]), "b");
    }
}
