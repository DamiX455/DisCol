//! Filas de mensajes: lo que no es texto plano se convierte en trozos,
//! adjuntos y tarjetas que la fila ya sabe dibujar. Componentes v2
//! (contenedores, galerías, botones), mensajes reenviados, encuestas,
//! stickers, campos de embeds y mensajes de sistema.
//!
//! Memoria: nada vive fuera de la fila; las imágenes nuevas usan la misma
//! caché acotada que los adjuntos. La imagen ampliada (lightbox) no entra
//! en la caché: se suelta al cerrar.

use dl_core::cdn;
use dl_core::model::{Message, Part, Poll, Snapshot, Sticker, is_system_kind};
use dl_core::text::display_line;

use slint::{ComponentHandle, SharedString};

#[path = "flow.rs"]
mod flow;

use super::{
    AttachmentData, Controller, EmbedData, IMAGE_BOX, ImageReq, THUMB_BOX, attachment_data,
    boxed_req, civil, embed_data, emoji_req, lock, spans_and_emoji,
};
use crate::bridge::{ImageKey, url_hash};
// `CallInfo` también existe en dl_core (el campo `call` en bruto).
use crate::call_text::CallInfo as CallText;

pub(super) type Spans = Vec<(&'static str, String)>;
pub(super) type Lookup<'a> = &'a dyn Fn(u64) -> Option<String>;

/// Contenedores (componentes v2) dibujados por mensaje; el resto suma a
/// «+N más».
const MAX_CONTAINERS: usize = 3;
/// Imágenes sueltas de componentes por mensaje.
const MAX_MEDIA: usize = 4;
/// Lado de un sticker (px lógicos); Discord los sirve a 160.
const STICKER_SIDE: u32 = 128;
/// Separa la etiqueta y la URL de un botón de enlace dentro del texto del
/// trozo `button-link` (U+001F no aparece en etiquetas mostrables).
pub(super) const LINK_SEP: char = '\u{1f}';

pub(super) fn code_block(lang: Option<&str>, code: &str) -> String {
    let lang = lang.unwrap_or_default().trim();
    let code = code.trim_matches('\n');
    if lang.is_empty() || lang.len() > 32 || lang.contains(char::is_control) {
        return if code.contains(LINK_SEP) {
            format!("{LINK_SEP}{code}")
        } else {
            code.to_owned()
        };
    }
    format!("{lang}{LINK_SEP}{code}")
}

pub(super) fn split_code(value: &str) -> (&str, &str) {
    value
        .split_once(LINK_SEP)
        .map_or((value, ""), |(lang, code)| (code, lang))
}

#[test]
fn code_header_keeps_the_body_separate() {
    let body = "  let x = 1;\n// \u{1f}test";
    let value = code_block(Some("rust"), body);
    assert_eq!(split_code(&value), (body, "rust"));
    let plain = code_block(None, body);
    assert_eq!(split_code(&plain), (body, ""));
}
/// Mayor caja de la imagen ampliada, en píxeles físicos (el decodificador
/// no pasa de `images::MAX_TARGET`).
pub const LIGHTBOX_MAX: u32 = 1024;

fn is_break(s: Option<&(&'static str, String)>) -> bool {
    matches!(s, Some(("break" | "rule", _)))
}

/// Añade `new` en una línea propia.
fn block(out: &mut Spans, new: Spans) {
    if new.is_empty() {
        return;
    }
    if !out.is_empty() && !is_break(out.last()) {
        out.push(("break", String::new()));
    }
    out.extend(new);
}

/// «# », «## », «### » (título, en negrita) y «-# » (texto pequeño, gris).
fn heading(line: &str) -> Option<(&'static str, &str)> {
    for (p, k) in [
        ("### ", "bold"),
        ("## ", "bold"),
        ("# ", "bold"),
        ("-# ", "system"),
    ] {
        if let Some(rest) = line.strip_prefix(p) {
            return Some((k, rest.trim()));
        }
    }
    None
}

/// Markdown con títulos de Discord. Sin títulos es exactamente
/// `spans_and_emoji`; los bloques de código se respetan.
pub(super) fn rich_spans(content: &str, user: Lookup, chan: Lookup, emoji: &mut Vec<u64>) -> Spans {
    if !content.lines().any(|l| heading(l).is_some()) {
        return spans_and_emoji(content, user, chan, emoji);
    }
    let mut out = Spans::new();
    let mut buf = String::new();
    let mut fenced = false;
    let flush = |buf: &mut String, out: &mut Spans, emoji: &mut Vec<u64>| {
        let text = buf.trim_end_matches('\n');
        if !text.is_empty() {
            block(out, spans_and_emoji(text, user, chan, emoji));
        }
        buf.clear();
    };
    for line in content.split('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        match heading(line).filter(|_| !fenced) {
            Some((kind, rest)) => {
                flush(&mut buf, &mut out, emoji);
                if !rest.is_empty() {
                    block(&mut out, vec![(kind, rest.to_owned())]);
                }
            }
            None => {
                buf.push_str(line);
                buf.push('\n');
            }
        }
    }
    flush(&mut buf, &mut out, emoji);
    out
}

/// Lo que se añade a una fila además del texto del mensaje.
pub(super) struct Rich<'a> {
    pub spans: &'a mut Spans,
    /// Ids de los `emoji-img` de `spans`, en orden.
    pub emojis: &'a mut Vec<u64>,
    pub attachments: &'a mut Vec<AttachmentData>,
    pub embeds: &'a mut Vec<EmbedData>,
    pub more_embeds: &'a mut u32,
    /// Línea de cabecera (respuesta o comando).
    pub reply_to: &'a mut String,
    /// Botones y menús sueltos: van debajo de adjuntos y embeds.
    pub controls: &'a mut Spans,
    /// Nuestro id de usuario (mensajes de llamada propios).
    pub me: u64,
}

/// Completa la fila de `m` con todo lo que no es su texto.
pub(super) fn extend_row(m: &Message, user: Lookup, chan: Lookup, scale: f32, r: &mut Rich) {
    if is_system_kind(m.kind) {
        system_row(m, r.me, user, r);
    }
    let Some(x) = m.extra.as_deref() else {
        return;
    };
    if let Some(cmd) = &x.command
        && r.reply_to.is_empty()
    {
        *r.reply_to = tf!("Comando /{}", display_line(cmd));
    }
    if let Some(s) = &x.forwarded {
        forwarded(m.id, s, user, chan, scale, r);
    }
    parts(m.id, 16, &x.parts, user, chan, scale, r);
    stickers(m.id, &x.stickers, r);
    if let Some(p) = &x.poll {
        r.embeds.insert(0, poll_card(p));
    }
}

/// Último recurso: el mensaje no trae nada que se pueda dibujar.
pub(super) fn unsupported(m: &Message) -> (&'static str, String) {
    let what = if m.extra.as_ref().is_some_and(|x| !x.parts.is_empty()) {
        t!("componentes sin texto").to_owned()
    } else if is_system_kind(m.kind) {
        tf!("mensaje de sistema de tipo {}", m.kind)
    } else {
        tf!("mensaje de tipo {} sin texto", m.kind)
    };
    ("emoji", tf!("(contenido no compatible: {})", what))
}

fn forwarded(id: u64, s: &Snapshot, user: Lookup, chan: Lookup, scale: f32, r: &mut Rich) {
    block(r.spans, vec![("system", t!("Reenviado").to_owned())]);
    let content = rich_spans(&s.content, user, chan, r.emojis);
    block(r.spans, content);
    r.attachments
        .extend(s.attachments.iter().map(attachment_data));
    let room = 2usize.saturating_sub(r.embeds.len());
    for (i, e) in s.embeds.iter().enumerate() {
        if i < room {
            r.embeds
                .push(embed_data(id, 100 + i as u8, e, user, chan, scale));
        } else {
            *r.more_embeds += 1;
        }
    }
    parts(id, 128, &s.parts, user, chan, scale, r);
    stickers(id, &s.stickers, r);
}

fn media_req(
    id: u64,
    index: u8,
    url: &str,
    w: Option<u32>,
    h: Option<u32>,
    max: (u32, u32),
) -> Option<ImageReq> {
    let hash = url_hash(url);
    boxed_req(
        |bw, bh| ImageKey::EmbedThumb(id, index, hash, bw, bh),
        url,
        w,
        h,
        max,
        cdn::allowed_embed_image,
    )
}

/// Una tarjeta de contenedor en construcción.
struct Card {
    color: Option<u32>,
    spans: Spans,
    emojis: Vec<u64>,
    thumb: Option<ImageReq>,
    big: Option<ImageReq>,
    /// Imágenes que no caben en la tarjeta.
    extra_media: u32,
}

/// `gap`: separa botones seguidos con un espacio (dentro de una tarjeta,
/// donde los trozos van pegados).
fn controls(out: &mut Spans, p: &Part, gap: bool) {
    let (kind, text) = match p {
        Part::Button {
            label,
            url: Some(url),
        } if super::web_url_ok(url) => (
            "button-link",
            format!("{}{LINK_SEP}{url}", display_line(label)),
        ),
        Part::Button { label, .. } => ("button", display_line(label)),
        Part::Select(t) => ("button", format!("{} ▾", display_line(t))),
        _ => return,
    };
    // Los controles seguidos van en la misma línea.
    let after_control = matches!(out.last(), Some(("button" | "button-link", _)));
    if !out.is_empty() && !is_break(out.last()) && !after_control {
        out.push(("break", String::new()));
    }
    if after_control && gap {
        out.push(("text", "  ".to_owned()));
    }
    out.push((kind, text));
}

/// Componentes aplanados → trozos del mensaje, imágenes sueltas y
/// tarjetas de contenedor. `base`: primer índice de imagen de la fila.
fn parts(id: u64, base: u8, list: &[Part], user: Lookup, chan: Lookup, scale: f32, r: &mut Rich) {
    let mut card: Option<Card> = None;
    let mut containers = 0usize;
    let mut media = 0usize;
    for (i, p) in list.iter().enumerate() {
        let index = base.saturating_add(u8::try_from(i).unwrap_or(u8::MAX));
        match p {
            Part::Open { accent, .. } => {
                card = Some(Card {
                    color: *accent,
                    spans: Spans::new(),
                    emojis: Vec::new(),
                    thumb: None,
                    big: None,
                    extra_media: 0,
                });
            }
            Part::Close => {
                let Some(mut c) = card.take() else { continue };
                if c.extra_media > 0 {
                    let more = plural(c.extra_media, t!("imagen más"), t!("imágenes más"));
                    block(&mut c.spans, vec![("system", format!("+{more}"))]);
                }
                if containers >= MAX_CONTAINERS {
                    *r.more_embeds += 1;
                    continue;
                }
                containers += 1;
                r.embeds.push(EmbedData {
                    color: c.color,
                    provider: String::new(),
                    title: String::new(),
                    url: String::new(),
                    spans: c.spans,
                    emojis: c.emojis.into_iter().map(|e| emoji_req(e, scale)).collect(),
                    thumb: c.thumb,
                    big: c.big,
                    blurred: false,
                });
            }
            Part::Text(t) => match card.as_mut() {
                Some(c) => {
                    let s = rich_spans(t, user, chan, &mut c.emojis);
                    block(&mut c.spans, s);
                }
                None => {
                    let s = rich_spans(t, user, chan, r.emojis);
                    block(r.spans, s);
                }
            },
            Part::Separator => {
                let out = match card.as_mut() {
                    Some(c) => &mut c.spans,
                    None => &mut *r.spans,
                };
                if !out.is_empty() {
                    out.push(("rule", String::new()));
                }
            }
            Part::File { name, .. } => {
                let known = r.attachments.iter().any(|a| a.name == display_line(name));
                if !known {
                    let out = match card.as_mut() {
                        Some(c) => &mut c.spans,
                        None => &mut *r.spans,
                    };
                    block(
                        out,
                        vec![("system", tf!("Archivo: {}", display_line(name)))],
                    );
                }
            }
            Part::Button { .. } | Part::Select(_) => match card.as_mut() {
                Some(c) => controls(&mut c.spans, p, true),
                None => controls(r.controls, p, false),
            },
            Part::Media {
                url,
                width,
                height,
                spoiler,
            } => {
                if let Some(c) = card.as_mut() {
                    // Miniatura de sección (pequeña) a la derecha y una
                    // imagen grande; el resto solo se cuenta (la tarjeta
                    // no crece sin límite).
                    let small =
                        matches!((width, height), (Some(w), Some(h)) if *w <= 160 && *h <= 160);
                    if small && c.thumb.is_none() && !spoiler {
                        c.thumb = media_req(id, index, url, *width, *height, THUMB_BOX);
                    } else if c.big.is_none() && !spoiler {
                        c.big = media_req(id, index, url, *width, *height, IMAGE_BOX);
                    } else {
                        c.extra_media += 1;
                    }
                    continue;
                }
                if media >= MAX_MEDIA {
                    continue;
                }
                media += 1;
                r.attachments.push(AttachmentData {
                    name: t!("Imagen").into(),
                    url: if cdn::allowed(url) {
                        url.to_string()
                    } else {
                        String::new()
                    },
                    image: media_req(id, index, url, *width, *height, IMAGE_BOX),
                    spoiler: *spoiler,
                    natural: Some((width.unwrap_or(0), height.unwrap_or(0))),
                    ..Default::default()
                });
            }
        }
    }
}

/// URL de un sticker en el CDN; Lottie (3) no se puede dibujar.
pub fn sticker_url(s: &Sticker) -> Option<String> {
    let ext = match s.format {
        1 | 2 => "png",
        4 => "gif",
        _ => return None,
    };
    Some(format!(
        "https://media.discordapp.net/stickers/{}.{ext}?size=160",
        s.id
    ))
}

fn stickers(id: u64, list: &[Sticker], r: &mut Rich) {
    for (i, s) in list.iter().enumerate() {
        let name = display_line(&s.name);
        match sticker_url(s) {
            Some(url) => r.attachments.push(AttachmentData {
                url: url.clone(),
                image: Some(ImageReq {
                    key: ImageKey::EmbedThumb(
                        id,
                        220u8.saturating_add(i as u8),
                        url_hash(&url),
                        STICKER_SIDE as u16,
                        STICKER_SIDE as u16,
                    ),
                    url,
                    w: STICKER_SIDE,
                    h: STICKER_SIDE,
                }),
                name: tf!("Sticker: {}", name),
                ..Default::default()
            }),
            // Lottie no se rasteriza en el chat. Su archivo conserva el menú.
            None if s.format == 3 => r.attachments.push(AttachmentData {
                name: tf!("Sticker: {}", name),
                size: "Lottie".into(),
                url: format!("https://cdn.discordapp.com/stickers/{}.json", s.id),
                ..Default::default()
            }),
            None => block(r.spans, vec![("system", tf!("Sticker: {}", name))]),
        }
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// La encuesta como tarjeta: pregunta, respuestas con votos y estado.
pub(super) fn poll_card(p: &Poll) -> EmbedData {
    let total: u32 = p
        .answers
        .iter()
        .map(|a| a.votes)
        .fold(0, u32::saturating_add);
    let top = p.answers.iter().map(|a| a.votes).max().unwrap_or(0);
    let mut spans = Spans::new();
    for a in &p.answers {
        let mark = if a.me { "✓ " } else { "" };
        let winner = p.finalized && top > 0 && a.votes == top;
        block(
            &mut spans,
            vec![(
                if winner { "bold" } else { "text" },
                format!("{mark}{}", display_line(&a.text)),
            )],
        );
        if p.counted {
            let pct = if total == 0 {
                0
            } else {
                (u64::from(a.votes) * 100 + u64::from(total) / 2) / u64::from(total)
            };
            spans.push((
                "system",
                format!("  {} · {pct} %", plural(a.votes, t!("voto"), t!("votos"))),
            ));
        }
    }
    let state = if p.finalized {
        t!("Encuesta terminada")
    } else if p.multiselect {
        t!("Se puede elegir más de una respuesta")
    } else {
        t!("Elige una respuesta")
    };
    let footer = if p.counted {
        format!("{} · {state}", plural(total, t!("voto"), t!("votos")))
    } else {
        state.to_owned()
    };
    block(&mut spans, vec![("system", footer)]);
    EmbedData {
        color: None,
        provider: t!("Encuesta").into(),
        title: display_line(&p.question),
        url: String::new(),
        spans,
        emojis: Vec::new(),
        thumb: None,
        big: None,
        blurred: false,
    }
}

fn quoted(s: &str) -> String {
    format!("«{}»", display_line(s))
}

/// Texto de un mensaje de sistema; `None` si el tipo no se conoce.
/// `me`: nuestro id (las llamadas propias dicen «Iniciaste…»).
pub fn system_text(m: &Message, me: u64, user: Lookup) -> Option<String> {
    let who = user(m.author.id).unwrap_or_else(|| display_line(m.author.display_name()));
    let content = m.content.trim();
    let target = || {
        m.extra
            .as_ref()
            .and_then(|x| x.target)
            .and_then(user)
            .unwrap_or_else(|| t!("alguien").into())
    };
    let field = |name: &str| {
        m.embeds
            .iter()
            .flat_map(|e| e.fields.iter())
            .find(|f| f.name == name)
            .map(|f| f.value.to_string())
    };
    Some(match m.kind {
        1 => tf!("{} añadió a {} al grupo.", who, target()),
        2 => {
            let t = m.extra.as_ref().and_then(|x| x.target);
            if t.is_none() || t == Some(m.author.id) {
                tf!("{} salió del grupo.", who)
            } else {
                tf!("{} quitó a {} del grupo.", who, target())
            }
        }
        3 => {
            let call = m.extra.as_ref().and_then(|x| x.call);
            let start = super::snowflake_ms(m.id);
            crate::call_text::call_message(
                &who,
                CallText {
                    mine: m.author.id == me,
                    // Sin la lista de ids: con alguien más que quien llamó
                    // dentro, se cogió (en un MD, ese alguien somos nosotros).
                    joined: call.is_some_and(|c| c.participants > 1),
                    lasted: call
                        .and_then(|c| c.ended_ms)
                        .map(|end| std::time::Duration::from_millis(end.saturating_sub(start))),
                },
            )
        }
        4 => tf!("{} cambió el nombre del canal a {}.", who, quoted(content)),
        5 => tf!("{} cambió el icono del grupo.", who),
        6 => tf!("{} fijó un mensaje en este canal.", who),
        7 => tf!("¡{} se unió al servidor!", who),
        8 => match content.parse::<u32>() {
            Ok(n) if n > 1 => tf!("{} mejoró el servidor con {} boosts.", who, n),
            _ => tf!("{} mejoró el servidor con un boost.", who),
        },
        9..=11 => tf!(
            "{} mejoró el servidor con un boost. ¡Ahora tiene el nivel {}!",
            who,
            m.kind - 8
        ),
        12 => tf!("{} añadió {} a este canal.", who, quoted(content)),
        14..=17 => t!("Aviso del Descubrimiento del servidor.").into(),
        18 => tf!("{} creó un hilo: {}.", who, quoted(content)),
        21 => t!("Mensaje que inició este hilo.").into(),
        22 => t!("Invita a tus amigos a este servidor.").into(),
        24 => t!("AutoMod bloqueó un mensaje.").into(),
        25 => tf!("{} se suscribió a un rol.", who),
        26 => t!("Una aplicación ofrece una mejora de pago.").into(),
        27 => tf!("{} empezó el escenario {}.", who, quoted(content)),
        28 => tf!("{} terminó el escenario {}.", who, quoted(content)),
        29 => tf!("{} subió al escenario.", who),
        31 => tf!(
            "{} cambió el tema del escenario a {}.",
            who,
            quoted(content)
        ),
        32 => tf!("{} se suscribió a una aplicación.", who),
        36 => t!("Se activaron las medidas de seguridad del servidor.").into(),
        37 => t!("Se desactivaron las medidas de seguridad del servidor.").into(),
        38 => t!("Se informó de una incursión en el servidor.").into(),
        39 => t!("Se informó de spam en el servidor.").into(),
        44 => tf!("{} hizo una compra.", who),
        46 => {
            let q = field("poll_question_text").unwrap_or_default();
            match (field("victor_answer_text"), field("victor_answer_votes")) {
                (Some(win), Some(votes)) => {
                    let total = field("total_votes").unwrap_or_else(|| votes.clone());
                    tf!(
                        "La encuesta {} terminó. Ganó {} con {} de {} votos.",
                        quoted(&q),
                        quoted(&win),
                        votes,
                        total
                    )
                }
                _ => tf!("La encuesta {} terminó sin votos.", quoted(&q)),
            }
        }
        _ => return None,
    })
}

fn system_row(m: &Message, me: u64, user: Lookup, r: &mut Rich) {
    match system_text(m, me, user) {
        Some(t) => {
            r.spans.clear();
            r.emojis.clear();
            r.spans.push(("system", t));
            // El resultado de una encuesta ya está en el texto.
            if m.kind == 46 {
                r.embeds.clear();
                *r.more_embeds = 0;
            }
        }
        // Tipo desconocido sin texto: al menos se dice qué es.
        None if r.spans.is_empty() && r.attachments.is_empty() && r.embeds.is_empty() => {
            r.spans
                .push(("system", tf!("Mensaje de sistema (tipo {}).", m.kind)));
        }
        None => {}
    }
}

/// Campos, autor y pie de un embed, tras su descripción.
pub(super) fn embed_extras(
    e: &dl_core::model::Embed,
    user: Lookup,
    chan: Lookup,
    emoji: &mut Vec<u64>,
    spans: &mut Spans,
) {
    for f in &e.fields {
        if !f.name.trim().is_empty() {
            block(spans, vec![("bold", display_line(&f.name))]);
        }
        let value = rich_spans(&f.value, user, chan, emoji);
        block(spans, value);
    }
    if let Some(footer) = e.footer.as_deref().filter(|f| !f.trim().is_empty()) {
        block(spans, vec![("system", display_line(footer))]);
    }
}

pub(super) const DAYS: [&str; 7] = [
    "jueves",
    "viernes",
    "sábado",
    "domingo",
    "lunes",
    "martes",
    "miércoles",
];
pub(super) const MONTHS: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];

/// La agrupación y la fecha se cortan en la misma medianoche local.
pub(super) fn day_label(prev: Option<(u64, u64)>, ms: u64, now: u64, offset_min: i32) -> String {
    let day = |t: u64| (t as i64 + i64::from(offset_min) * 60_000).div_euclid(86_400_000);
    let current = day(ms);
    if prev.is_some_and(|(_, last)| day(last) == current) {
        return String::new();
    }
    match day(now) - current {
        0 => t!("Hoy").into(),
        1 => t!("Ayer").into(),
        _ => {
            let (y, m, d) = civil(current);
            dl_core::idioma::fecha(y, m.into(), d.into())
        }
    }
}

/// Fecha y hora completas: «jueves, 18 de diciembre de 2026, 14:05:09».
pub fn full_time(ms: u64, offset_min: i32) -> String {
    const DAY: i64 = 86_400_000;
    let local = ms as i64 + i64::from(offset_min) * 60_000;
    let day = local.div_euclid(DAY);
    let secs = local.rem_euclid(DAY) / 1000;
    let (y, m, d) = civil(day);
    // 1970-01-01 fue jueves.
    let weekday = t!(DAYS[day.rem_euclid(7) as usize]);
    let month = t!(MONTHS[(m as usize).saturating_sub(1).min(11)]);
    tf!(
        "{}, {} de {} de {}, {}:{}:{}",
        weekday,
        d,
        month,
        y,
        format_args!("{:02}", secs / 3600),
        format_args!("{:02}", secs / 60 % 60),
        format_args!("{:02}", secs % 60)
    )
}

/// Índice de la primera fila no leída (de otra persona) con `mark` como
/// último mensaje leído; la marca con `new_marker`.
pub(super) fn mark_unread(rows: &mut [super::RowData], mark: Option<u64>) -> Option<usize> {
    let mark = mark?;
    let i = rows.iter().position(|r| {
        !r.pending && !r.failed && !r.mine && r.id.parse::<u64>().is_ok_and(|id| id > mark)
    })?;
    rows[i].new_marker = true;
    rows[i].earlier_unread = rows
        .iter()
        .filter_map(|r| r.id.parse::<u64>().ok())
        .next()
        .is_some_and(|oldest| oldest > mark);
    Some(i)
}

/// Una imagen de un mensaje para verla ampliada.
pub(super) struct Picture {
    /// La que abre el navegador, y la del proxy.
    pub url: String,
    pub src: String,
    pub w: Option<u32>,
    pub h: Option<u32>,
    pub name: String,
    pub spoiler: bool,
}

/// Las imágenes de `m`, también las de un reenviado, en orden.
pub(super) fn pictures(m: &Message) -> Vec<Picture> {
    let snap = m.extra.as_ref().and_then(|x| x.forwarded.as_deref());
    let atts = m
        .attachments
        .iter()
        .chain(snap.into_iter().flat_map(|s| s.attachments.iter()));
    let mut out: Vec<Picture> = atts
        .filter(|a| super::is_image_file(a) && cdn::allowed(&a.url))
        .map(|a| Picture {
            url: a.url.to_string(),
            src: if a.proxy_url.is_empty() {
                a.url.to_string()
            } else {
                a.proxy_url.to_string()
            },
            w: a.width,
            h: a.height,
            name: display_line(&a.filename),
            spoiler: a.filename.starts_with("SPOILER_"),
        })
        .collect();
    // Las fotos de un enlace se ven ampliadas como las adjuntas.
    for e in m
        .embeds
        .iter()
        .filter(|e| e.kind.as_deref() == Some("image"))
    {
        let image = [&e.thumbnail, &e.image].into_iter().flatten().next();
        if let (Some(url), Some(i)) = (e.url.as_deref().filter(|u| super::web_url_ok(u)), image)
            && let Some(src) = i.proxy_url.as_deref()
            && cdn::allowed_embed_image(src)
        {
            out.push(Picture {
                url: url.to_owned(),
                src: src.to_owned(),
                w: i.width,
                h: i.height,
                name: t!("Imagen").into(),
                spoiler: false,
            });
        }
    }
    let parts = m
        .extra
        .iter()
        .flat_map(|x| x.parts.iter())
        .chain(snap.into_iter().flat_map(|s| s.parts.iter()));
    for p in parts {
        if let Part::Media {
            url,
            width,
            height,
            spoiler,
        } = p
            && cdn::allowed(url)
        {
            out.push(Picture {
                url: url.to_string(),
                src: url.to_string(),
                w: *width,
                h: *height,
                name: t!("Imagen").into(),
                spoiler: *spoiler,
            });
        }
    }
    out
}

/// Las que recorre el visor al abrir `url`: los spoilers se saltan, salvo el
/// que se pulsó. También dice cuál es la de `url`.
pub(super) fn around(mut all: Vec<Picture>, url: &str) -> Option<(Vec<Picture>, usize)> {
    all.retain(|p| !p.spoiler || p.url == url);
    let at = all.iter().position(|p| p.url == url)?;
    Some((all, at))
}

thread_local! {
    /// Mensaje, imágenes y cuál se ve en el visor.
    static VIEWING: std::cell::RefCell<(String, Vec<String>, usize)> = std::cell::RefCell::default();
}

pub(super) fn connect(c: &std::rc::Rc<Controller>) {
    flow::connect(&c.window);
    super::attachment_tools::connect(c);
    let weak = std::rc::Rc::downgrade(c);
    c.window
        .global::<crate::RowProbe>()
        .on_earlier_unread(move || {
            let Some(c) = weak.upgrade() else {
                return;
            };
            let st = c.state.borrow();
            if let (Some(channel), Some(after)) = (st.open, st.unread_mark) {
                drop(st);
                c.command(crate::bridge::UiCommand::JumpUnread { channel, after });
            }
        });
    let weak = std::rc::Rc::downgrade(c);
    c.window.global::<crate::Viewer>().on_step(move |by| {
        if let Some(c) = weak.upgrade() {
            step_image(&c, by);
        }
    });
}

/// Pasa a otra imagen del mismo mensaje; en los extremos no hace nada.
fn step_image(c: &Controller, by: i32) {
    let next = VIEWING.with_borrow(|(id, urls, at)| {
        let to = (*at as i64 + i64::from(by)).clamp(0, urls.len().max(1) as i64 - 1) as usize;
        let url = urls.get(to).filter(|_| to != *at)?;
        Some((id.clone(), url.clone()))
    });
    if let Some((id, url)) = next {
        open_image(c, &id, &url);
    }
}

/// Petición de la imagen ampliada para una caja de `max` px físicos.
pub(super) fn lightbox_req(
    src: &str,
    w: Option<u32>,
    h: Option<u32>,
    max: (u32, u32),
) -> Option<ImageReq> {
    let max = (max.0.clamp(64, LIGHTBOX_MAX), max.1.clamp(64, LIGHTBOX_MAX));
    let hash = url_hash(src);
    boxed_req(
        |bw, bh| ImageKey::Full(hash, bw, bh),
        src,
        w,
        h,
        max,
        cdn::allowed_embed_image,
    )
}

// ------------------------------------------------------------ controlador

/// Al abrir `ch`: recuerda su último mensaje leído si tiene no leídos.
pub(super) fn remember_unread(c: &Controller, ch: u64) {
    let mark = {
        let s = lock(&c.store);
        if s.unread(ch) { s.read_mark(ch) } else { None }
    };
    c.state.borrow_mut().unread_mark = mark;
}

/// Clic en la imagen `url` del mensaje `id`: la pide al tamaño de la
/// ventana y abre el visor.
pub(super) fn open_image(c: &Controller, id: &str, url: &str) {
    let open = c.state.borrow().open;
    let (Some(ch), Ok(mid)) = (open, id.parse::<u64>()) else {
        return;
    };
    let found = {
        let s = lock(&c.store);
        s.messages(ch)
            .iter()
            .find(|m| m.id == mid)
            .and_then(|m| around(pictures(m), url))
    };
    let Some((all, at)) = found else {
        // El GIF de un enlace: su página.
        c.open_url(url);
        return;
    };
    let Picture {
        src, w, h, name, ..
    } = &all[at];
    let size = c.window.window().size();
    let Some(req) = lightbox_req(
        src,
        *w,
        *h,
        (
            size.width.saturating_sub(64),
            size.height.saturating_sub(112),
        ),
    ) else {
        return;
    };
    super::attachment_tools::reset(c);
    c.state.borrow_mut().lightbox = Some(req.key.clone());
    c.window.set_lightbox_image(slint::Image::default());
    c.window.set_lightbox_name(name.as_str().into());
    let g = c.window.global::<crate::Viewer>();
    g.set_native_width(w.unwrap_or_default().min(16384) as i32);
    g.set_position(at as i32 + 1);
    g.set_count(all.len() as i32);
    VIEWING.set((id.to_owned(), all.into_iter().map(|p| p.url).collect(), at));
    c.window.set_lightbox_url(if super::web_url_ok(url) {
        url.into()
    } else {
        SharedString::new()
    });
    c.window.set_lightbox_open(true);
    if !c.command(req.command()) {
        close_image(c);
    }
}

/// Cierra el visor y suelta la imagen.
pub(super) fn close_image(c: &Controller) {
    super::attachment_tools::reset(c);
    c.state.borrow_mut().lightbox = None;
    VIEWING.take();
    c.window.set_lightbox_open(false);
    c.window.set_lightbox_image(slint::Image::default());
    c.window.set_lightbox_name(SharedString::new());
    c.window.set_lightbox_url(SharedString::new());
}

/// La imagen ampliada llegó: solo se muestra si el visor la sigue pidiendo.
pub(super) fn lightbox_arrived(c: &Controller, key: &ImageKey, pixels: crate::bridge::Pixels) {
    if c.state.borrow().lightbox.as_ref() == Some(key) {
        c.window.set_lightbox_image(pixels.image());
    }
}

/// Texto que copia el menú contextual: el contenido, el enlace o el id.
pub(super) fn copy_text(c: &Controller, what: &str, id: &str) -> String {
    let open = c.state.borrow().open;
    let (Some(ch), Ok(mid)) = (open, id.parse::<u64>()) else {
        return String::new();
    };
    let s = lock(&c.store);
    match what {
        "id" => mid.to_string(),
        "link" => message_link(s.channel_ref(ch).and_then(|x| x.guild), ch, mid),
        _ => s
            .messages(ch)
            .iter()
            .find(|m| m.id == mid)
            .map(|m| {
                if !m.content.is_empty() && !is_system_kind(m.kind) {
                    return m.content.to_string();
                }
                let guild = s.channel_ref(ch).and_then(|x| x.guild);
                let user = |u: u64| super::user_name(&s, guild, Some(ch), u);
                system_text(m, s.me().id, &user)
                    .or_else(|| {
                        m.extra
                            .as_ref()
                            .and_then(|x| x.forwarded.as_ref())
                            .map(|f| f.content.to_string())
                    })
                    .unwrap_or_else(|| m.content.to_string())
            })
            .unwrap_or_default(),
    }
}

/// Guion de la app falsa: abre ampliada la última imagen del canal.
#[allow(dead_code)]
pub fn lightbox_script() {
    let Some(c) = super::current() else {
        return;
    };
    let target = c.state.borrow().data.iter().rev().find_map(|r| {
        r.attachments
            .iter()
            .find(|a| a.image.is_some() && !a.url.is_empty() && !a.spoiler)
            .map(|a| (r.id.clone(), a.url.clone()))
    });
    if let Some((id, url)) = target {
        open_image(&c, &id, &url);
    }
}

/// Gestos de la app falsa sobre su propia ventana (nunca fuera de ella).
#[cfg(feature = "mock")]
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub enum MsgsScript {
    /// Clic izquierdo en (x, y) lógicos.
    Click(f32, f32),
    /// Clic derecho en (x, y): menú contextual.
    Menu(f32, f32),
    /// Ratón encima de (x, y).
    Hover(f32, f32),
    /// Tecla Esc.
    Escape,
}

#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn msgs_script(action: MsgsScript) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let Some(c) = super::current() else {
        return;
    };
    let w = c.window.window();
    let press = |x: f32, y: f32, button: PointerEventButton| {
        let position = slint::LogicalPosition::new(x, y);
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button });
        w.dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    match action {
        MsgsScript::Click(x, y) => press(x, y, PointerEventButton::Left),
        MsgsScript::Menu(x, y) => press(x, y, PointerEventButton::Right),
        MsgsScript::Hover(x, y) => w.dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(x, y),
        }),
        MsgsScript::Escape => {
            let text: SharedString = slint::platform::Key::Escape.into();
            w.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            w.dispatch_event(WindowEvent::KeyReleased { text });
        }
    }
}

/// Enlace de Discord a un mensaje («@me» en los MD).
pub fn message_link(guild: Option<u64>, channel: u64, id: u64) -> String {
    let g = guild.map_or_else(|| "@me".to_owned(), |g| g.to_string());
    format!("https://discord.com/channels/{g}/{channel}/{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: u64) -> Option<String> {
        None
    }

    #[test]
    fn headings_become_lines() {
        let mut ids = Vec::new();
        let s = rich_spans("# Título\nhola **tú**\n-# pie", &none, &none, &mut ids);
        assert_eq!(
            s,
            vec![
                ("bold", "Título".to_owned()),
                ("break", String::new()),
                ("text", "hola ".to_owned()),
                ("bold", "tú".to_owned()),
                ("break", String::new()),
                ("system", "pie".to_owned()),
            ]
        );
        // Sin títulos, igual que antes; en un bloque de código no cuentan.
        let plain = rich_spans("a\n# b", &none, &none, &mut ids);
        assert_eq!(plain[0].0, "text");
        let code = rich_spans("```\n# no\n```\n# sí", &none, &none, &mut ids);
        assert_eq!(code.last(), Some(&("bold", "sí".to_owned())));
        assert_eq!(code[0].0, "codeblock");
    }

    #[test]
    fn full_time_in_spanish() {
        // 2026-12-18 14:05:09 UTC fue viernes.
        let ms = 1_797_602_709_000;
        assert_eq!(
            full_time(ms, 0),
            "viernes, 18 de diciembre de 2026, 14:05:09"
        );
        assert_eq!(
            full_time(ms, -300),
            "viernes, 18 de diciembre de 2026, 09:05:09"
        );
        assert_eq!(full_time(0, 0), "jueves, 1 de enero de 1970, 00:00:00");
    }

    use dl_core::store::Store;
    use serde_json::{Value, json};

    fn rows_of(list: Vec<Value>) -> Vec<super::super::RowData> {
        let mut s = Store::new();
        let ready = json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "name": "G", "channels": [{"id": 5, "type": 0, "name": "g"}]}]
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        s.open_channel(5);
        for (i, mut m) in list.into_iter().enumerate() {
            m["id"] = json!(100 + i);
            m["channel_id"] = json!(5);
            m["guild_id"] = json!(9);
            m["author"] = json!({"id": 2, "username": "ana"});
            if m.get("content").is_none() {
                m["content"] = json!("");
            }
            s.apply_dispatch(
                "MESSAGE_CREATE",
                &serde_json::value::to_raw_value(&m).unwrap(),
            )
            .unwrap();
        }
        super::super::build_rows(&s, 5, &[], &[], 0, 0, 1.0)
    }

    fn one(m: Value) -> super::super::RowData {
        rows_of(vec![m]).pop().unwrap()
    }

    #[test]
    fn a_full_chat_of_photos_only_looks_up_visible_requests() {
        use std::cell::Cell;
        let rows = rows_of((0..50).map(|i| json!({
            "attachments": [{
                "id": i+1, "filename": "foto.png","content_type": "image/png",
                "width": 800, "height": 600,
                "url": format!("https://cdn.discordapp.com/attachments/5/{}/foto.png",i+1),
                "proxy_url": format!("https://media.discordapp.net/attachments/5/{}/foto.png",i+1)
            }]
        })).collect());
        assert_eq!(rows.len(), 50);
        let shown = ["147", "148", "149"];
        for slice in [&rows[..], &rows[47..]] {
            let checks = Cell::new(0);
            let requests = super::super::visible_requests(
                slice,
                &shown,
                &|_| {
                    checks.set(checks.get() + 1);
                    false
                },
                &mut super::super::ImageTracker::default(),
                std::time::Instant::now(),
            );
            assert_eq!(checks.get(), 3);
            assert_eq!(requests.len(), 3);
        }
    }

    #[test]
    fn code_label_does_not_enter_the_clipboard_body() {
        use slint::Model;
        let row = one(json!({"content":"```rust\nlet x = 1;\n```"}));
        let item = row.to_item(&mut |_| None);
        let block = item.spans.row_data(0).unwrap();
        assert_eq!(block.url, "rust");
        assert_eq!(block.text, "let x = 1;");
    }

    #[test]
    fn voice_upload_metadata_reaches_the_chat_player() {
        use slint::Model;

        let req =
            dl_core::media::send_note(1, "test/voice-message.ogg", 62_500, &[0, 255], None, 2);
        let mut body: Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["flags"], 8192);
        let a = &mut body["attachments"][0];
        assert_eq!(a["duration_secs"], 62.5);
        assert_eq!(a["filename"], "voice-message.ogg");
        a["id"] = json!("42");
        a["url"] = json!("https://cdn.discordapp.com/attachments/1/42/voice-message.ogg");
        let row = one(json!({"flags": 8192, "attachments": [a]}));
        let item = row.to_item(&mut |_| None).attachments.row_data(0).unwrap();
        assert_eq!(item.voice_id, "42");
        assert_eq!(item.voice_len, "1:02");
        assert!(item.voice.starts_with("M2 11.0v2.0"));
        assert!(item.voice.ends_with("v22.0"));
    }

    #[test]
    fn chat_video_links_and_embeds() {
        let r = one(json!({"content":"https://example.org/clip.MP4?title=1"}));
        assert_eq!(r.attachments.len(), 1);
        assert!(r.attachments[0].image.is_none());
        let r = one(json!({"content":"https://example.org/v.webm",
            "embeds":[{"type":"gifv","url":"https://example.org/v.webm",
            "video":{"url":"https://example.org/v.webm","proxy_url":"https://media.discordapp.net/external/v.mp4"},
            "thumbnail":{"proxy_url":"https://media.discordapp.net/external/a.jpg"}}]}));
        assert_eq!(r.attachments.len(), 1);
        let a = &r.attachments[0];
        assert_eq!(a.clip.unwrap().kind, super::super::chat_video::Kind::Loop);
        assert!(a.url.ends_with("/v.mp4"));
        assert_eq!(r.images().filter(|v| v.url.contains("a.jpg")).count(), 1);
        let r = one(
            json!({"embeds":[{"url":"https://youtu.be/example","video":{"url":"https://www.youtube.com/embed/example"}}]}),
        );
        assert_eq!(
            r.attachments[0].clip.unwrap().kind,
            super::super::chat_video::Kind::Browser
        );
        let r = one(json!({"embeds":[{"video":{"url":"https://example.org/clip.m4v"}}]}));
        assert_eq!(
            r.attachments[0].clip.unwrap().kind,
            super::super::chat_video::Kind::Video
        );
    }

    #[test]
    fn call_messages_use_call_text() {
        // Id 100: la llamada empieza en la época de Discord (2015-01-01).
        let end = "2015-01-01T00:05:00.000000+00:00";
        let r =
            one(json!({"type": 3, "call": {"participants": ["2", "1"], "ended_timestamp": end}}));
        assert_eq!(
            r.spans,
            vec![(
                "system",
                "ana inició una llamada que duró 5 min.".to_owned()
            )]
        );
        let r = one(json!({"type": 3, "call": {"participants": ["2"], "ended_timestamp": end}}));
        assert_eq!(
            r.spans,
            vec![("system", "Llamada perdida de ana.".to_owned())]
        );
        let r = one(json!({"type": 3, "call": {"participants": ["2"]}}));
        assert_eq!(
            r.spans,
            vec![("system", "ana inició una llamada.".to_owned())]
        );
    }

    #[test]
    fn system_messages_are_gray_text() {
        let r = one(json!({"type": 7}));
        assert_eq!(
            r.spans,
            vec![("system", "¡ana se unió al servidor!".to_owned())]
        );
        let r = one(json!({"type": 99}));
        assert_eq!(
            r.spans,
            vec![("system", "Mensaje de sistema (tipo 99).".to_owned())]
        );
        let r = one(
            json!({"type": 46, "embeds": [{"type": "poll_result", "fields": [
            {"name": "poll_question_text", "value": "¿Qué?"},
            {"name": "victor_answer_votes", "value": "7"},
            {"name": "total_votes", "value": "9"},
            {"name": "victor_answer_text", "value": "Esto"}]}]}),
        );
        assert_eq!(
            r.spans,
            vec![(
                "system",
                "La encuesta «¿Qué?» terminó. Ganó «Esto» con 7 de 9 votos.".to_owned()
            )]
        );
        assert!(r.embeds.is_empty());
    }

    #[test]
    fn unsupported_only_as_last_resort_and_says_what() {
        let r = one(json!({}));
        assert_eq!(
            r.spans,
            vec![(
                "emoji",
                "(contenido no compatible: mensaje de tipo 0 sin texto)".to_owned()
            )]
        );
    }

    #[test]
    fn components_v2_become_a_card_and_controls() {
        let r = one(json!({"flags": 32768, "components": [
            {"type": 17, "accent_color": 0xff0000, "components": [
                {"type": 10, "content": "## Hola"},
                {"type": 12, "items": [{"media": {"url": "https://media.discordapp.net/a.png", "width": 800, "height": 600}}]},
                {"type": 1, "components": [{"type": 2, "style": 5, "label": "Web", "url": "https://example.org/x"}]}
            ]},
            {"type": 1, "components": [{"type": 2, "style": 1, "label": "Entrar"}]}
        ]}));
        assert!(r.spans.is_empty());
        let card = &r.embeds[0];
        assert_eq!(card.color, Some(0xff0000));
        assert_eq!(card.spans[0], ("bold", "Hola".to_owned()));
        assert!(card.big.is_some());
        assert!(
            card.spans
                .contains(&("button-link", format!("Web{LINK_SEP}https://example.org/x")))
        );
        assert_eq!(r.controls, vec![("button", "Entrar".to_owned())]);
        // El botón de enlace se puede abrir.
        assert!(r.links().any(|l| l == "https://example.org/x"));
    }

    #[test]
    fn a_card_keeps_its_thumbnail_one_picture_and_counts_the_rest() {
        let m = |n: u32, w: u32| json!({"media": {"url": format!("https://media.discordapp.net/{n}.png"), "width": w, "height": w}});
        let r = one(
            json!({"flags": 32768, "components": [{"type": 17, "components": [
                {"type": 9, "components": [{"type": 10, "content": "t"}],
                 "accessory": {"type": 11, "media": m(1, 100)["media"]}},
                {"type": 12, "items": [m(2, 900), m(3, 900), m(4, 900)]}
            ]}]}),
        );
        let card = &r.embeds[0];
        assert!(card.thumb.is_some() && card.big.is_some());
        assert_eq!(
            card.spans.last(),
            Some(&("system", "+2 imágenes más".to_owned()))
        );
        assert!(r.attachments.is_empty());
    }

    #[test]
    fn embed_fields_footer_and_buttons_under_it() {
        let r = one(
            json!({"embeds": [{"title": "Sorteo", "author": {"name": "Bot"},
            "fields": [{"name": "Premio", "value": "**3** llaves"}], "footer": {"text": "Termina hoy"}}],
            "components": [{"type": 1, "components": [{"type": 2, "label": "Entrar"}, {"type": 3}]}]}),
        );
        let e = &r.embeds[0];
        assert_eq!(e.provider, "Bot");
        assert_eq!(e.spans[0], ("bold", "Premio".to_owned()));
        assert_eq!(e.spans.last(), Some(&("system", "Termina hoy".to_owned())));
        assert_eq!(
            r.controls,
            vec![
                ("button", "Entrar".to_owned()),
                ("button", "Elige una opción ▾".to_owned())
            ]
        );
    }

    #[test]
    fn polls_stickers_forwards_and_spoilers() {
        let r = one(json!({"poll": {"question": {"text": "¿Cuál?"}, "answers": [
            {"answer_id": 1, "poll_media": {"text": "A"}}, {"answer_id": 2, "poll_media": {"text": "B"}}],
            "results": {"is_finalized": true, "answer_counts": [{"id": 1, "count": 3, "me_voted": true}, {"id": 2, "count": 1}]}}}));
        let p = &r.embeds[0];
        assert_eq!(
            (p.provider.as_str(), p.title.as_str()),
            ("Encuesta", "¿Cuál?")
        );
        assert_eq!(p.spans[0], ("bold", "✓ A".to_owned()));
        assert_eq!(p.spans[1], ("system", "  3 votos · 75 %".to_owned()));
        assert_eq!(
            p.spans.last(),
            Some(&("system", "4 votos · Encuesta terminada".to_owned()))
        );

        let r = one(
            json!({"sticker_items": [{"id": "5", "name": "gato", "format_type": 1},
                                             {"id": "6", "name": "baile", "format_type": 3}]}),
        );
        assert_eq!(r.attachments[0].name, "Sticker: gato");
        assert_eq!(
            r.attachments[0].url,
            "https://media.discordapp.net/stickers/5.png?size=160"
        );
        assert!(r.attachments[0].image.is_some());
        let lottie = &r.attachments[1];
        assert_eq!(lottie.name, "Sticker: baile");
        assert!(lottie.image.is_none());
        assert_eq!(lottie.url, "https://cdn.discordapp.com/stickers/6.json");

        let r = one(json!({"message_snapshots": [{"message": {"content": "hola **ya**"}}]}));
        assert_eq!(r.spans[0], ("system", "Reenviado".to_owned()));
        assert_eq!(r.spans[2], ("text", "hola ".to_owned()));

        let r = one(
            json!({"attachments": [{"id": "1", "filename": "SPOILER_x.png",
            "url": "https://cdn.discordapp.com/a/SPOILER_x.png", "width": 10, "height": 10}]}),
        );
        assert!(r.attachments[0].spoiler);
    }

    #[test]
    fn day_labels_follow_local_midnight() {
        let midnight = 86_400_000 + 5 * 3_600_000;
        assert_eq!(day_label(None, midnight - 1, midnight, -300), t!("Ayer"));
        assert_eq!(
            day_label(Some((7, midnight - 1)), midnight, midnight, -300),
            t!("Hoy")
        );
        assert!(day_label(Some((7, midnight)), midnight + 1, midnight, -300).is_empty());
        assert_eq!(
            day_label(None, 0, midnight, -300),
            dl_core::idioma::fecha(1969, 12, 31)
        );
        assert_eq!(day_label(None, 23 * 3_600_000, 86_400_000, 60), t!("Hoy"));
    }

    #[test]
    fn first_unread_row_gets_the_marker() {
        let mut rows = rows_of(vec![
            json!({"content": "a"}),
            json!({"content": "b"}),
            json!({"content": "c"}),
        ]);
        assert_eq!(mark_unread(&mut rows, Some(100)), Some(1));
        assert!(rows[1].new_marker && !rows[0].new_marker && !rows[2].new_marker);
        assert_eq!(mark_unread(&mut rows, None), None);
        assert_eq!(mark_unread(&mut rows, Some(102)), None);
        assert!(!rows[1].earlier_unread);
        rows[0].mine = true;
        assert_eq!(mark_unread(&mut rows, Some(90)), Some(1));
        assert!(rows[1].earlier_unread);
    }

    #[test]
    fn lightbox_finds_the_original_and_fits_the_window() {
        let m = dl_core::store::parse_messages(
            json!([{"id": "1", "channel_id": "5", "author": {"id": "2", "username": "a"}, "content": "",
                "attachments": [{"id": "3", "filename": "f.png", "url": "https://cdn.discordapp.com/f.png",
                    "proxy_url": "https://media.discordapp.net/f.png", "width": 4000, "height": 2000}]}])
            .to_string()
            .as_bytes(),
            1,
        )
        .unwrap()
        .pop()
        .unwrap();
        let (all, at) = around(pictures(&m), "https://cdn.discordapp.com/f.png").unwrap();
        let Picture {
            src, w, h, name, ..
        } = &all[at];
        let (w, h) = (*w, *h);
        assert_eq!(
            (src.as_str(), w, h, name.as_str()),
            (
                "https://media.discordapp.net/f.png",
                Some(4000),
                Some(2000),
                "f.png"
            )
        );
        let req = lightbox_req(src, w, h, (1800, 900)).unwrap();
        // Nunca más de 1024 px de lado, con su proporción.
        assert_eq!((req.w, req.h), (1024, 512));
        assert!(matches!(req.key, ImageKey::Full(_, 1024, 512)));
        assert!(around(pictures(&m), "https://cdn.discordapp.com/otra.png").is_none());
    }

    #[test]
    fn the_viewer_goes_through_the_pictures_of_the_message() {
        let file = |id: u32, name: &str| {
            json!({"id": id.to_string(), "filename": name, "width": 640, "height": 480,
                "url": format!("https://cdn.discordapp.com/attachments/1/{id}/{name}"),
                "proxy_url": format!("https://media.discordapp.net/attachments/1/{id}/{name}")})
        };
        let msg = json!({"attachments": [file(1, "a.png"), file(2, "notas.txt"),
            file(3, "SPOILER_b.png"), file(4, "c.jpg")]});
        let m = {
            let mut full = msg.clone();
            full["id"] = json!("9");
            full["channel_id"] = json!("5");
            full["author"] = json!({"id": "2", "username": "ana"});
            full["content"] = json!("");
            let list = json!([full]).to_string();
            let mut all = dl_core::store::parse_messages(list.as_bytes(), 1).unwrap();
            all.remove(0)
        };
        let urls = |url: &str| {
            around(
                pictures(&m),
                &format!("https://cdn.discordapp.com/attachments/1/{url}"),
            )
            .map(|(all, at)| (all.into_iter().map(|p| p.name).collect::<Vec<_>>(), at))
        };
        assert_eq!(
            urls("4/c.jpg").unwrap(),
            (vec!["a.png".into(), "c.jpg".into()], 1)
        );
        // El spoiler solo entra si es el que se pulsó.
        let (names, at) = urls("3/SPOILER_b.png").unwrap();
        assert_eq!((names.len(), at), (3, 1));
        assert!(urls("2/notas.txt").is_none());

        // En la fila van en mosaico, y el archivo conserva su tarjeta.
        let mut rows = vec![one(msg)];
        super::super::gallery::arrange(&mut rows);
        let item = rows[0].to_item(&mut |_| None);
        use slint::Model;
        assert_eq!(item.attachments.row_count(), 1);
        assert_eq!(item.attachments.row_data(0).unwrap().name, "notas.txt");
        assert_eq!(item.gallery.row_count(), 3);
        assert_eq!(item.gallery_h, 200);
        assert!(item.gallery.row_data(1).unwrap().spoiler);
        assert_eq!(rows[0].links().count(), 4);
    }

    #[test]
    fn a_picture_link_becomes_the_picture_alone() {
        let page = "https://example.org/foto.png";
        let mut rows = vec![one(
            json!({"content": page, "embeds": [{"type": "image", "url": page,
            "thumbnail": {"proxy_url": "https://images-ext-1.discordapp.net/external/f/https/example.org/foto.png",
                "width": 1600, "height": 900}}]}),
        )];
        super::super::gallery::arrange(&mut rows);
        let r = &rows[0];
        assert!(r.spans.is_empty() && r.embeds.is_empty());
        let a = &r.attachments[0];
        assert!(a.clip.is_none() && a.gif.is_empty());
        let image = a.image.as_ref().unwrap();
        assert_eq!((image.w, image.h), (400, 225));
        assert!(image.url.ends_with("?width=400&height=225"));
    }

    #[test]
    fn a_gif_link_becomes_the_moving_picture_alone() {
        let page = "https://tenor.com/view/gato-123";
        let mut rows = vec![one(
            json!({"content": page, "embeds": [{"type": "gifv", "url": page,
            "provider": {"name": "Tenor"},
            "thumbnail": {"proxy_url": "https://images-ext-1.discordapp.net/external/f/https/media.tenor.com/AbCdEfGhIjKAAAAe/g.png",
                "width": 498, "height": 280},
            "video": {"url": "https://media.tenor.com/AbCdEfGhIjKAAAPo/g.mp4", "width": 498, "height": 280}}]}),
        )];
        super::super::gallery::arrange(&mut rows);
        let r = &rows[0];
        assert!(r.spans.is_empty() && r.embeds.is_empty());
        let a = &r.attachments[0];
        assert!(a.clip.is_none());
        assert_eq!(a.url, page);
        let image = a.image.as_ref().unwrap();
        assert_eq!((image.w, image.h), (400, 225));
        use slint::Model;
        let item = r.to_item(&mut |_| None).attachments.row_data(0).unwrap();
        assert!(item.is_image);
        assert_eq!(item.gif, format!("{}/0", r.id));
        // Sin GIF ni WebP del proveedor, el reproductor de siempre.
        let r = one(
            json!({"embeds": [{"type": "gifv", "url": "https://klipy.com/gifs/gato",
            "video": {"url": "https://static.klipy.com/ii/h/1/2/x.mp4"}}]}),
        );
        assert_eq!(
            r.attachments[0].clip.unwrap().kind,
            super::super::chat_video::Kind::Loop
        );
        // Con texto alrededor, el enlace se queda.
        let mut rows = vec![one(
            json!({"content": format!("mira {page}"), "embeds": []}),
        )];
        super::super::gallery::arrange(&mut rows);
        assert!(!rows[0].spans.is_empty());
    }

    #[test]
    fn message_links() {
        assert_eq!(
            message_link(Some(1), 2, 3),
            "https://discord.com/channels/1/2/3"
        );
        assert_eq!(
            message_link(None, 2, 3),
            "https://discord.com/channels/@me/2/3"
        );
    }

    #[test]
    fn sticker_urls() {
        let s = |format| Sticker {
            id: 7,
            name: "x".into(),
            format,
        };
        assert_eq!(
            sticker_url(&s(1)).as_deref(),
            Some("https://media.discordapp.net/stickers/7.png?size=160")
        );
        assert!(sticker_url(&s(4)).unwrap().contains("7.gif"));
        assert_eq!(sticker_url(&s(3)), None);
    }
}
