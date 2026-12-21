//! Búsqueda de mensajes con filtros, en un servidor o en un MD. Entiende lo
//! que se escribe («de: ana», «tiene: imagen», «antes: 18/12/2026»), arma
//! la petición y lee la página de resultados. Sin red y sin Store: los
//! resultados viven en el panel que los pidió.

use crate::idioma::{self, Idioma};
use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::model::{Lenient, User, snowflake};
use crate::rest::{Method, Request, encode_segment, route_of};
use crate::text::{cut, display_line};
use crate::threads::{Answer, Card, ms_of, not_ready, parse_card};

/// Resultados por página: el máximo de Discord.
pub const PAGE: u32 = 25;
/// Mayor desplazamiento que acepta.
pub const MAX_OFFSET: u32 = 9975;
const MAX_TEXT: usize = 512;
/// Filtros a la vez.
pub const MAX_FILTERS: usize = 12;
/// Texto que se guarda de cada resultado.
const HIT_CHARS: usize = 400;

const DAY_MS: i64 = 86_400_000;
const EPOCH_MS: i64 = 1_420_070_400_000;

// ----------------------------------------------------------------- filtros

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    From,
    Mentions,
    In,
    Has,
    Before,
    After,
    During,
    Pinned,
}

impl Key {
    pub const ALL: [Key; 8] = [
        Key::From,
        Key::Mentions,
        Key::In,
        Key::Has,
        Key::Before,
        Key::After,
        Key::During,
        Key::Pinned,
    ];

    /// La palabra que se escribe antes de «:».
    pub fn word(self) -> &'static str {
        match self {
            Key::From => t!("de"),
            Key::Mentions => t!("menciona"),
            Key::In => t!("en"),
            Key::Has => t!("contiene"),
            Key::Before => t!("antes"),
            Key::After => t!("después"),
            Key::During => t!("durante"),
            Key::Pinned => t!("fijado"),
        }
    }

    /// Qué se escribe detrás.
    pub fn help(self) -> &'static str {
        match self {
            Key::From => t!("quién lo escribió"),
            Key::Mentions => t!("a quién menciona"),
            Key::In => t!("en qué canal"),
            Key::Has => t!("enlace, imagen, vídeo, archivo, embed o sticker"),
            Key::Before => t!("anteriores a una fecha"),
            Key::After => t!("posteriores a una fecha"),
            Key::During => t!("de un día, mes o año"),
            Key::Pinned => t!("sí o no"),
        }
    }

    fn parse(word: &str) -> Option<Key> {
        Some(match fold(word).as_str() {
            "de" | "from" => Key::From,
            "menciona" | "mentions" => Key::Mentions,
            "en" | "in" | "em" => Key::In,
            "contiene" | "tiene" | "has" | "contem" => Key::Has,
            "antes" | "before" => Key::Before,
            "despues" | "after" | "depois" => Key::After,
            "durante" | "during" => Key::During,
            "fijado" | "pinned" | "fixado" => Key::Pinned,
            _ => return None,
        })
    }
}

/// Minúsculas y sin tildes, para comparar.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Has {
    Link,
    Image,
    Video,
    File,
    Embed,
    Sticker,
}

impl Has {
    pub const ALL: [Has; 6] = [
        Has::Link,
        Has::Image,
        Has::Video,
        Has::File,
        Has::Embed,
        Has::Sticker,
    ];

    pub fn word(self) -> &'static str {
        match self {
            Has::Link => t!("enlace"),
            Has::Image => t!("imagen"),
            Has::Video => t!("vídeo"),
            Has::File => t!("archivo"),
            Has::Embed => "embed",
            Has::Sticker => t!("sticker"),
        }
    }

    fn wire(self) -> &'static str {
        match self {
            Has::Link => "link",
            Has::Image => "image",
            Has::Video => "video",
            Has::File => "file",
            Has::Embed => "embed",
            Has::Sticker => "sticker",
        }
    }
}

/// Días locales `[from, to)` en Unix ms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub label: String,
    pub from: i64,
    pub to: i64,
}

/// Un filtro ya resuelto (una ficha en el panel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    From { id: u64, name: String },
    Mentions { id: u64, name: String },
    In { id: u64, name: String },
    Has(Has),
    Before(Span),
    After(Span),
    During(Span),
    Pinned(bool),
}

impl Filter {
    pub fn key(&self) -> Key {
        match self {
            Filter::From { .. } => Key::From,
            Filter::Mentions { .. } => Key::Mentions,
            Filter::In { .. } => Key::In,
            Filter::Has(_) => Key::Has,
            Filter::Before(_) => Key::Before,
            Filter::After(_) => Key::After,
            Filter::During(_) => Key::During,
            Filter::Pinned(_) => Key::Pinned,
        }
    }

    /// Texto de la ficha: «de: Ana».
    pub fn label(&self) -> String {
        let value = match self {
            Filter::From { name, .. } | Filter::Mentions { name, .. } => name.clone(),
            Filter::In { name, .. } => format!("#{name}"),
            Filter::Has(h) => h.word().into(),
            Filter::Before(s) | Filter::After(s) | Filter::During(s) => s.label.clone(),
            Filter::Pinned(true) => t!("sí").into(),
            Filter::Pinned(false) => t!("no").into(),
        };
        format!("{}: {value}", self.key().word())
    }
}

/// Añade `f`. Los de persona, canal y contenido se suman; una fecha o
/// «fijado» sustituye a la anterior del mismo tipo.
pub fn add_filter(list: &mut Vec<Filter>, f: Filter) {
    if list.contains(&f) {
        return;
    }
    if matches!(
        f.key(),
        Key::Before | Key::After | Key::During | Key::Pinned
    ) {
        list.retain(|x| x.key() != f.key());
    }
    if list.len() < MAX_FILTERS {
        list.push(f);
    }
}

// ---------------------------------------------------------- lo que se escribe

/// El filtro a medio escribir al final del texto: `(clave, valor, inicio)`.
/// El valor llega hasta el final, para que quepan nombres con espacios.
pub fn pending(input: &str) -> Option<(Key, &str, usize)> {
    let mut found = None;
    for (colon, _) in input.match_indices(':') {
        let head = &input[..colon];
        let start = head.rfind(char::is_whitespace).map_or(0, |i| {
            i + head[i..].chars().next().map_or(1, char::len_utf8)
        });
        if let Some(key) = Key::parse(&head[start..]) {
            found = Some((key, input[colon + 1..].trim(), start));
        }
    }
    found
}

/// Claves que encajan con la última palabra (todas si no hay ninguna).
pub fn key_hints(input: &str) -> Vec<Key> {
    let word = input.rsplit(char::is_whitespace).next().unwrap_or("");
    let word = fold(word);
    Key::ALL
        .into_iter()
        .filter(|k| fold(k.word()).starts_with(&word))
        .collect()
}

/// El texto con la última palabra cambiada por «clave: ».
pub fn with_key(input: &str, key: Key) -> String {
    let keep = input.rfind(char::is_whitespace).map_or(0, |i| {
        i + input[i..].chars().next().map_or(1, char::len_utf8)
    });
    format!("{}{}: ", &input[..keep], key.word())
}

/// Contenidos que encajan con lo escrito.
pub fn has_hints(partial: &str) -> Vec<Has> {
    let p = fold(partial);
    Has::ALL
        .into_iter()
        .filter(|h| fold(h.word()).starts_with(&p) || h.wire().starts_with(&p))
        .collect()
}

/// Días desde 1970 de una fecha civil válida.
fn days(y: i64, m: i64, d: i64) -> Option<i64> {
    if !(2015..=2100).contains(&y) || !(1..=12).contains(&m) || !(1..=month_len(y, m)).contains(&d)
    {
        return None;
    }
    // Howard Hinnant: fecha civil → días.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn month_len(y: i64, m: i64) -> i64 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        yoe + era * 400 + i64::from(m <= 2),
        m,
        doy - (153 * mp + 2) / 5 + 1,
    )
}

/// Fechas que encajan con lo escrito: «hoy», «ayer», «esta semana», «este
/// mes», `18/12/2026`, `2026-12-18`, `12/2026` o `2026`. `offset_min`: la
/// hora local respecto a UTC.
pub fn date_hints(partial: &str, now_ms: u64, offset_min: i32) -> Vec<Span> {
    let shift = i64::from(offset_min) * 60_000;
    let today = (i64::try_from(now_ms).unwrap_or(0) + shift).div_euclid(DAY_MS);
    let span = |label: String, from: i64, to: i64| Span {
        label,
        from: from * DAY_MS - shift,
        to: to * DAY_MS - shift,
    };
    let (y, m, d) = civil(today);
    let month = |y: i64, m: i64| {
        let next = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        Some((days(y, m, 1)?, days(next.0, next.1, 1)?))
    };
    let p = fold(partial.trim());
    let mut out: Vec<Span> = Vec::new();
    let named = [
        (t!("hoy"), Some((today, today + 1))),
        (t!("ayer"), Some((today - 1, today))),
        // La semana empieza el lunes (1970-01-01 fue jueves).
        (
            t!("esta semana"),
            Some((today - (today + 3).rem_euclid(7), today + 1)),
        ),
        (t!("este mes"), month(y, m).map(|r| (r.0, today + 1))),
        (t!("este año"), days(y, 1, 1).map(|f| (f, today + 1))),
    ];
    for (label, range) in named {
        let label = t!(label);
        if let Some((from, to)) = range.filter(|_| fold(label).starts_with(&p)) {
            out.push(span(label.into(), from, to));
        }
    }
    let mut parts: Vec<i64> = p
        .split(['/', '-', '.'])
        .map_while(|x| x.parse().ok())
        .collect();
    let exact = parts.len() == p.split(['/', '-', '.']).count();
    // En inglés el mes va delante: 12/20 y 12/20/2026.
    if idioma::actual() == Idioma::En
        && (parts.len() == 3 && parts[0] <= 31 || parts.len() == 2 && parts[1] <= 31)
    {
        parts.swap(0, 1);
    }
    let range = match parts.as_slice() {
        _ if !exact => None,
        // Día y mes sin año: el de este año, o el pasado si aún no llegó.
        [dd, mm] if *mm <= 12 => {
            let y = if (*mm, *dd) > (m, d) { y - 1 } else { y };
            days(y, *mm, *dd).map(|f| (idioma::fecha(y, *mm, *dd), f, f + 1))
        }
        [mm, yy] => month(*yy, *mm).map(|r| (format!("{mm:02}/{yy}"), r.0, r.1)),
        [yy, mm, dd] if *yy > 31 => {
            days(*yy, *mm, *dd).map(|f| (idioma::fecha(*yy, *mm, *dd), f, f + 1))
        }
        [dd, mm, yy] => {
            let yy = if *yy < 100 { 2000 + yy } else { *yy };
            days(yy, *mm, *dd).map(|f| (idioma::fecha(yy, *mm, *dd), f, f + 1))
        }
        [yy] => days(*yy, 1, 1)
            .zip(days(yy + 1, 1, 1))
            .map(|(f, t)| (yy.to_string(), f, t)),
        _ => None,
    };
    if let Some((label, from, to)) = range {
        out.push(span(label, from, to));
    }
    out
}

// ---------------------------------------------------------------- petición

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Guild(u64),
    /// Un MD o grupo.
    Channel(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub scope: Scope,
    pub text: String,
    pub filters: Vec<Filter>,
    pub oldest_first: bool,
    pub page: u32,
}

fn snowflake_at(ms: i64) -> u64 {
    u64::try_from((ms - EPOCH_MS).max(0)).unwrap_or(0) << 22
}

/// La petición, o `None` si no hay nada que buscar.
pub fn request(q: &Query) -> Option<Request> {
    let text: String = display_line(&q.text).chars().take(MAX_TEXT).collect();
    if text.is_empty() && q.filters.is_empty() {
        return None;
    }
    let base = match q.scope {
        Scope::Guild(g) => format!("/guilds/{g}/messages/search"),
        Scope::Channel(c) => format!("/channels/{c}/messages/search"),
    };
    let offset = (q.page.saturating_mul(PAGE)).min(MAX_OFFSET);
    let order = if q.oldest_first { "asc" } else { "desc" };
    let mut path =
        format!("{base}?sort_by=timestamp&sort_order={order}&limit={PAGE}&offset={offset}");
    if !text.is_empty() {
        path.push_str(&format!("&content={}", encode_segment(&text)));
    }
    // Varios límites de fecha: manda el más estrecho.
    let (mut min, mut max) = (0u64, u64::MAX);
    for f in &q.filters {
        match f {
            Filter::From { id, .. } => path.push_str(&format!("&author_id={id}")),
            Filter::Mentions { id, .. } => path.push_str(&format!("&mentions={id}")),
            Filter::In { id, .. } if matches!(q.scope, Scope::Guild(_)) => {
                path.push_str(&format!("&channel_id={id}"));
            }
            Filter::In { .. } => {}
            Filter::Has(h) => path.push_str(&format!("&has={}", h.wire())),
            Filter::Before(s) => max = max.min(snowflake_at(s.from)),
            Filter::After(s) => min = min.max(snowflake_at(s.to)),
            Filter::During(s) => {
                min = min.max(snowflake_at(s.from));
                max = max.min(snowflake_at(s.to));
            }
            Filter::Pinned(p) => path.push_str(&format!("&pinned={p}")),
        }
    }
    if min > 0 {
        path.push_str(&format!("&min_id={min}"));
    }
    if max < u64::MAX {
        path.push_str(&format!("&max_id={max}"));
    }
    let route = route_of(Method::Get, &base);
    Some(Request {
        method: Method::Get,
        path,
        body: None,
        route,
    })
}

/// Los mensajes de alrededor de uno (incluido él).
pub fn around(channel: u64, message: u64, limit: u32) -> Request {
    let base = format!("/channels/{channel}/messages");
    let route = route_of(Method::Get, &base);
    Request {
        method: Method::Get,
        path: format!("{base}?limit={limit}&around={message}"),
        body: None,
        route,
    }
}

// --------------------------------------------------------------- respuesta

/// Un resultado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub id: u64,
    pub channel: u64,
    pub author: String,
    pub author_id: u64,
    /// Texto tal como se escribió, recortado.
    pub content: String,
    /// «2 archivos», «sticker»… ("" si solo hay texto).
    pub marks: String,
    pub ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    pub hits: Vec<Hit>,
    pub total: u32,
    /// Hilos (quizá archivados) donde están los resultados.
    pub threads: Vec<Card>,
    /// Discord sigue indexando mensajes antiguos: puede faltar alguno.
    pub partial: bool,
}

#[derive(Deserialize)]
struct RawHit {
    #[serde(deserialize_with = "snowflake::deserialize")]
    id: u64,
    #[serde(deserialize_with = "snowflake::deserialize")]
    channel_id: u64,
    #[serde(default)]
    content: String,
    author: User,
    #[serde(default)]
    attachments: Vec<Value>,
    #[serde(default)]
    embeds: Vec<Value>,
    #[serde(default)]
    sticker_items: Vec<Value>,
    #[serde(default)]
    hit: bool,
}

impl RawHit {
    fn hit(self) -> Hit {
        let mut marks = Vec::new();
        match self.attachments.len() {
            0 => {}
            1 => {
                let name = self.attachments[0]
                    .get("filename")
                    .and_then(Value::as_str)
                    .map(display_line)
                    .filter(|n| !n.is_empty());
                marks.push(name.map_or_else(|| t!("1 archivo").into(), |n| cut(&n, 60)));
            }
            n => marks.push(tf!("{} archivos", n)),
        }
        if !self.sticker_items.is_empty() {
            marks.push(t!("sticker").into());
        }
        if !self.embeds.is_empty() {
            marks.push(t!("contenido incrustado").into());
        }
        Hit {
            id: self.id,
            channel: self.channel_id,
            author: cut(&display_line(self.author.display_name()), 64),
            author_id: self.author.id,
            content: cut(self.content.trim(), HIT_CHARS),
            marks: marks.join(" · "),
            ms: ms_of(self.id),
        }
    }
}

/// Lee una página de resultados.
pub fn parse(body: &[u8]) -> Option<Answer<Results>> {
    if let Some(wait) = not_ready(body) {
        return Some(Answer::NotReady(wait));
    }
    #[derive(Deserialize)]
    struct Raw {
        messages: Vec<Vec<Lenient<RawHit>>>,
        #[serde(default)]
        total_results: u32,
        #[serde(default)]
        threads: Option<Vec<Value>>,
        #[serde(default)]
        doing_deep_historical_index: bool,
    }
    let raw: Raw = serde_json::from_slice(body).ok()?;
    let hits: Vec<Hit> = raw
        .messages
        .into_iter()
        .filter_map(|group| {
            // Antes cada grupo traía vecinos; el buscado lleva `hit`.
            let mut list: Vec<RawHit> = group.into_iter().filter_map(|m| m.0).collect();
            let at = list.iter().position(|m| m.hit).unwrap_or(0);
            (!list.is_empty()).then(|| list.swap_remove(at).hit())
        })
        .take(PAGE as usize)
        .collect();
    let used: HashMap<u64, ()> = hits.iter().map(|h| (h.channel, ())).collect();
    let threads = raw
        .threads
        .unwrap_or_default()
        .iter()
        .filter_map(|t| parse_card(t.to_string().as_bytes()))
        .filter(|c| used.contains_key(&c.id))
        .collect();
    Some(Answer::Ready(Results {
        hits,
        total: raw.total_results,
        threads,
        partial: raw.doing_deep_historical_index,
    }))
}

/// Lee los mensajes de alrededor de un resultado, del más antiguo al más
/// reciente.
pub fn parse_context(body: &[u8]) -> Option<Vec<Hit>> {
    let list: Vec<Lenient<RawHit>> = serde_json::from_slice(body).ok()?;
    let mut hits: Vec<Hit> = list.into_iter().filter_map(|m| Some(m.0?.hit())).collect();
    hits.sort_unstable_by_key(|h| h.id);
    Some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 19/12/2026 (sábado) 01:30 UTC; en UTC−5 aún es el 18 por la noche.
    const NOW: u64 = 1_797_643_800_000;
    const COL: i32 = -300;

    fn query(filters: Vec<Filter>) -> Query {
        Query {
            scope: Scope::Guild(9),
            text: String::new(),
            filters,
            oldest_first: false,
            page: 0,
        }
    }

    #[test]
    fn pending_finds_the_last_filter_with_spaces_in_its_value() {
        assert_eq!(pending("de: ana mar"), Some((Key::From, "ana mar", 0)));
        assert_eq!(pending("hola tiene:ima"), Some((Key::Has, "ima", 5)));
        assert_eq!(pending("Después:hoy"), Some((Key::After, "hoy", 0)));
        assert_eq!(pending("from:bob"), Some((Key::From, "bob", 0)));
        assert_eq!(pending("de: ana en: gen"), Some((Key::In, "gen", 8)));
        // Una URL o una hora no son filtros.
        assert_eq!(pending("mira https://x.y a las 10:30"), None);
        assert_eq!(pending(""), None);
    }

    #[test]
    fn hints_complete_the_key_being_typed() {
        assert_eq!(key_hints("").len(), 8);
        assert_eq!(
            key_hints("hola d"),
            vec![Key::From, Key::After, Key::During]
        );
        assert_eq!(key_hints("DESPU"), vec![Key::After]);
        assert!(key_hints("zzz").is_empty());
        assert_eq!(with_key("hola d", Key::From), "hola de: ");
        assert_eq!(with_key("", Key::In), "en: ");
        assert_eq!(has_hints("vid"), vec![Has::Video]);
        assert_eq!(has_hints("").len(), 6);
        assert_eq!(has_hints("emb"), vec![Has::Embed]);
        let req = request(&query(vec![Filter::Has(Has::Embed)])).unwrap();
        assert!(req.path.ends_with("&has=embed"));
    }

    #[test]
    fn dates_are_local_days() {
        let day = |s: &str| date_hints(s, NOW, COL);
        let hoy = &day("hoy")[0];
        // Medianoche del 18 en UTC−5: 05:00 UTC.
        assert_eq!(hoy.from, 1_797_570_000_000);
        assert_eq!(hoy.to - hoy.from, DAY_MS);
        assert_eq!(day("18/12/2026")[0].from, hoy.from);
        assert_eq!(day("2026-12-18")[0].from, hoy.from);
        assert_eq!(day("18-12-26")[0].from, hoy.from);
        assert_eq!(day("18/12")[0].label, "18/12/2026");
        // Aún no ha llegado este año: el anterior.
        assert_eq!(day("25/12")[0].label, "25/12/2025");
        let mes = &day("02/2028")[0];
        assert_eq!((mes.to - mes.from) / DAY_MS, 29);
        assert_eq!((day("2026")[0].to - day("2026")[0].from) / DAY_MS, 365);
        // El 18/12/2026 es viernes: la semana empezó el lunes 14.
        let semana = &day("esta s")[0];
        assert_eq!((hoy.from - semana.from) / DAY_MS, 4);
        assert!(day("31/02/2026").is_empty());
        assert!(day("40/13/2026").is_empty());
        assert!(day("mañana").is_empty());
        assert_eq!(day("").len(), 5);
    }

    #[test]
    fn request_encodes_text_and_every_filter() {
        assert!(request(&query(Vec::new())).is_none());
        let day = date_hints("18/12/2026", NOW, COL).remove(0);
        let mut q = query(vec![
            Filter::From {
                id: 7,
                name: "Ana".into(),
            },
            Filter::Mentions {
                id: 8,
                name: "Leo".into(),
            },
            Filter::In {
                id: 5,
                name: "general".into(),
            },
            Filter::Has(Has::Image),
            Filter::Has(Has::Link),
            Filter::During(day.clone()),
            Filter::Pinned(true),
        ]);
        q.text = " hola  ñu&x=1 ".into();
        q.page = 3;
        let r = request(&q).unwrap();
        let (base, args) = r.path.split_once('?').unwrap();
        assert_eq!(base, "/guilds/9/messages/search");
        let min = ((day.from - EPOCH_MS) as u64) << 22;
        let max = ((day.to - EPOCH_MS) as u64) << 22;
        assert_eq!(
            args,
            format!(
                "sort_by=timestamp&sort_order=desc&limit=25&offset=75&content=hola%20%C3%B1u%26x%3D1\
                 &author_id=7&mentions=8&channel_id=5&has=image&has=link&pinned=true\
                 &min_id={min}&max_id={max}"
            )
        );
        assert!(!r.route.as_str().contains('?'));
        // En un MD no hay `channel_id`; antes y después acotan por un lado.
        let q = Query {
            scope: Scope::Channel(44),
            filters: vec![
                Filter::In {
                    id: 5,
                    name: "x".into(),
                },
                Filter::Before(day.clone()),
                Filter::After(day),
            ],
            oldest_first: true,
            ..q
        };
        let path = request(&q).unwrap().path;
        assert!(path.starts_with("/channels/44/messages/search?sort_by=timestamp&sort_order=asc"));
        assert!(!path.contains("channel_id"));
        assert!(path.contains(&format!("max_id={min}")) && path.contains(&format!("min_id={max}")));
    }

    #[test]
    fn dates_replace_each_other_and_the_rest_add_up() {
        let mut list = Vec::new();
        let days = date_hints("", NOW, COL);
        add_filter(&mut list, Filter::Before(days[0].clone()));
        add_filter(&mut list, Filter::Before(days[1].clone()));
        add_filter(&mut list, Filter::After(days[1].clone()));
        add_filter(&mut list, Filter::Has(Has::Link));
        add_filter(&mut list, Filter::Has(Has::Link));
        add_filter(&mut list, Filter::Has(Has::Image));
        add_filter(&mut list, Filter::Pinned(true));
        add_filter(&mut list, Filter::Pinned(false));
        let labels: Vec<String> = list.iter().map(Filter::label).collect();
        assert_eq!(
            labels,
            [
                "antes: ayer",
                "después: ayer",
                "contiene: enlace",
                "contiene: imagen",
                "fijado: no"
            ]
        );
        for i in 0..20 {
            add_filter(
                &mut list,
                Filter::From {
                    id: i,
                    name: "x".into(),
                },
            );
        }
        assert_eq!(list.len(), MAX_FILTERS);
    }

    #[test]
    fn results_keep_the_hit_its_marks_and_its_thread() {
        let author = json!({"id":"7","username":"ana","global_name":"Ana"});
        let body = json!({
            "total_results": 51, "doing_deep_historical_index": true,
            "messages": [
                [{"id":"100","channel_id":"5","author":author,"content":"vecino"},
                 {"id":"101","channel_id":"5","author":author,"content":" el bueno ","hit":true,
                  "attachments":[{"filename":"foto.png"}],"sticker_items":[{"id":"1"}]}],
                [{"id":"90","channel_id":"20","author":author,"content":"en hilo",
                  "attachments":[{},{}]}],
                [{"broken":1}], []
            ],
            "threads": [{"id":"20","type":11,"parent_id":"5","name":"Viejo",
                         "thread_metadata":{"archived":true}},
                        {"id":"21","type":11,"parent_id":"5","name":"Sin resultados"}]
        });
        let Some(Answer::Ready(r)) = parse(body.to_string().as_bytes()) else {
            panic!("resultados")
        };
        assert_eq!((r.hits.len(), r.total, r.partial), (2, 51, true));
        assert_eq!(r.hits[0].id, 101);
        assert_eq!(r.hits[0].content, "el bueno");
        assert_eq!(r.hits[0].marks, "foto.png · sticker");
        assert_eq!(r.hits[1].marks, "2 archivos");
        assert_eq!(r.threads.len(), 1);
        assert!(r.threads[0].archived);
        assert_eq!(
            parse(br#"{"code":110000,"retry_after":2}"#),
            Some(Answer::NotReady(2000))
        );
        assert!(parse(b"[]").is_none());
    }

    #[test]
    fn context_is_ordered_oldest_first() {
        let m = |id: u64| json!({"id":id.to_string(),"channel_id":"5","content":"x","author":{"id":"7","username":"a"}});
        let body = json!([m(3), m(1), m(2)]).to_string();
        let ids: Vec<u64> = parse_context(body.as_bytes())
            .unwrap()
            .iter()
            .map(|h| h.id)
            .collect();
        assert_eq!(ids, [1, 2, 3]);
        assert_eq!(
            around(5, 9, 5).path,
            "/channels/5/messages?limit=5&around=9"
        );
    }
}
