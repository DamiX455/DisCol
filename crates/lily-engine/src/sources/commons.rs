//! Wikimedia Commons: música clásica, grabaciones antiguas y algo más, libre
//! y revisada por sus editores. API pública y sin clave,
//! <https://commons.wikimedia.org/w/api.php>.

use std::collections::HashMap;

use lily_proto::{Code, Fault, Rights, Source, Track};
use serde::Deserialize;

use super::{Hit, rights};
use crate::deck::Input;
use crate::net::{Kind, Net, Result, Wait, encode};
use crate::stream::Remote;
use crate::text;

const API: &str = "https://commons.wikimedia.org/w/api.php?action=query&format=json\
    &formatversion=2&prop=imageinfo%7Cvideoinfo&iiprop=url%7Csize%7Cmime%7Cextmetadata\
    &iiextmetadatafilter=LicenseShortName%7CLicenseUrl%7CArtist%7CObjectName\
    &viprop=derivatives%7Curl";
/// Donde está cualquier archivo suyo.
const FILES: &str = "https://upload.wikimedia.org/";
/// Más corto que esto son ejemplos y trozos, no canciones.
const SHORT: f64 = 60.;
/// Un original más grande que esto no se oye.
const HEAVY: u64 = 24 << 20;

#[derive(Deserialize)]
struct Answer {
    query: Option<Pages>,
    error: Option<Problem>,
}

#[derive(Deserialize)]
struct Problem {
    #[serde(default)]
    code: String,
}

#[derive(Deserialize)]
struct Pages {
    #[serde(default)]
    pages: Vec<Page>,
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    pageid: u64,
    #[serde(default)]
    title: String,
    /// Puesto en la búsqueda.
    #[serde(default)]
    index: u32,
    #[serde(default)]
    imageinfo: Vec<Info>,
    #[serde(default)]
    videoinfo: Vec<Copies>,
}

#[derive(Deserialize)]
struct Info {
    #[serde(default)]
    url: String,
    #[serde(default)]
    descriptionurl: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    mime: String,
    #[serde(default)]
    extmetadata: HashMap<String, Value>,
}

#[derive(Deserialize)]
struct Value {
    value: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Copies {
    #[serde(default)]
    derivatives: Vec<Copy>,
}

#[derive(Deserialize)]
struct Copy {
    #[serde(default)]
    src: String,
    #[serde(default, rename = "type")]
    kind: String,
}

/// Sin las etiquetas HTML: «<a href="…">Ana</a>» → «Ana».
fn untag(html: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in html.chars() {
        match c {
            '<' => inside = true,
            '>' if inside => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    let out = [
        ("&nbsp;", " "),
        ("&quot;", "\""),
        ("&#039;", "'"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&amp;", "&"),
    ]
    .iter()
    .fold(out, |t, (from, to)| t.replace(from, to));
    lily_proto::plain(&out, 200)
}

/// «"Maple Leaf Rag"» → «Maple Leaf Rag».
fn unquoted(title: String) -> String {
    let inside = title.strip_prefix('"').and_then(|t| t.strip_suffix('"'));
    let inside = inside.filter(|t| !t.contains('"')).map(str::to_owned);
    inside.unwrap_or(title)
}

impl Info {
    fn text(&self, name: &str) -> String {
        let value = self.extmetadata.get(name).and_then(|v| v.value.as_ref());
        value
            .and_then(|v| v.as_str())
            .map(untag)
            .unwrap_or_default()
    }

    /// Aquí todo es libre: si no se entiende la licencia, se dice como ellos.
    fn rights(&self) -> Option<Rights> {
        let name = self.text("LicenseShortName");
        let (license, url) = rights::license(&self.text("LicenseUrl"))
            .or_else(|| rights::license(&name))
            .unwrap_or((name, String::new()));
        (!license.is_empty()).then(|| Rights {
            license,
            url,
            by: self.text("Artist"),
        })
    }
}

impl Page {
    /// De dónde se oye: su copia en MP3 o, si no la hay, el original. A quien
    /// no conoce, Wikimedia le corta los originales y le deja las copias.
    fn file(&self) -> Option<&str> {
        let info = self.imageinfo.first()?;
        let light = matches!(
            info.mime.as_str(),
            "application/ogg" | "audio/ogg" | "audio/mpeg" | "audio/opus"
        ) && info.size <= HEAVY;
        let copy = self
            .videoinfo
            .iter()
            .flat_map(|v| &v.derivatives)
            .find(|d| d.kind.starts_with("audio/mpeg"));
        let url = match copy {
            Some(copy) => copy.src.as_str(),
            None if light => info.url.as_str(),
            None => return None,
        };
        url.starts_with(FILES).then_some(url)
    }

    fn hit(self) -> Option<Hit> {
        self.file()?;
        let info = self.imageinfo.first()?;
        if info.duration < SHORT {
            return None;
        }
        let rights = info.rights()?;
        let file = self.title.trim_start_matches("File:");
        let file = file.rsplit_once('.').map_or(file, |(name, _)| name);
        let title = Some(unquoted(info.text("ObjectName"))).filter(|t| !t.is_empty());
        let by = rights.by.clone();
        Some(Hit {
            rights,
            ..Hit::from(Track {
                source: Source::Commons,
                id: self.pageid.to_string(),
                title: title.unwrap_or_else(|| file.replace('_', " ")),
                artist: by,
                album: String::new(),
                dur_ms: (info.duration.clamp(0., 86_400.) * 1000.) as u64,
                art: String::new(),
                genre: String::new(),
                link: info.descriptionurl.clone(),
            })
        })
    }
}

fn ask(net: &Net, wait: &Wait, rest: &str) -> Result<Vec<Page>> {
    loop {
        let answer: Answer = net.ask(wait, &format!("{API}&{rest}"), None, 1 << 20)?;
        match answer.error {
            None => {
                let mut pages = answer.query.map(|q| q.pages).unwrap_or_default();
                pages.sort_by_key(|p| p.index);
                return Ok(pages);
            }
            // Contesta que está saturado con un 200.
            Some(e) if e.code.contains("busy") && wait.sleep(super::BREATH) => {}
            Some(_) => {
                return Err(Fault::new(
                    Code::Network,
                    "Wikimedia Commons no pudo contestar.",
                ));
            }
        }
    }
}

pub fn search(net: &Net, query: &str, limit: u32, page: u32) -> Result<Vec<Hit>> {
    // Solo palabras: su buscador tiene sus propias órdenes.
    let words = text::fold(query);
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let search = format!("{words} filetype:audio filesize:>600");
    let rest = format!(
        "generator=search&gsrnamespace=6&gsrlimit={limit}&gsroffset={}&gsrsearch={}",
        page * limit,
        encode(&search, false)
    );
    // Contesta tarde a menudo: que no retrase a los demás.
    let pages = ask(net, &Wait::secs(5), &rest)?;
    Ok(pages.into_iter().filter_map(Page::hit).collect())
}

fn one(net: &Net, id: &str) -> Result<Page> {
    let pages = ask(
        net,
        &Wait::secs(9),
        &format!("pageids={}", encode(id, false)),
    )?;
    pages
        .into_iter()
        .find(|p| p.pageid.to_string() == id)
        .ok_or_else(|| Fault::new(Code::NotFound, "Ya no está en Wikimedia Commons."))
}

pub fn track(net: &Net, id: &str) -> Result<Hit> {
    one(net, id)?
        .hit()
        .ok_or_else(|| Fault::new(Code::NotFound, "Ya no está en Wikimedia Commons."))
}

pub fn input(net: &Net, id: &str) -> Result<Input> {
    let page = one(net, id)?;
    let url = page.file().ok_or_else(|| {
        Fault::new(
            Code::Unsupported,
            "Ese archivo de Wikimedia Commons no se puede oír aquí.",
        )
    })?;
    Ok(Input::Remote(Remote {
        kind: Kind::Secure,
        url: url.to_owned(),
    }))
}

/// De quién es una imagen y con qué permiso: quien la enseñe tiene que decirlo.
pub fn credit(net: &Net, file: &str) -> Result<Rights> {
    let pages = ask(
        net,
        &Wait::secs(9),
        &format!("titles=File%3A{}", encode(file, false)),
    )?;
    let info = pages.into_iter().flat_map(|p| p.imageinfo).next();
    info.and_then(|i| i.rights())
        .ok_or_else(|| Fault::new(Code::NotFound, "No se sabe de quién es esa foto."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_recordings_and_nothing_else() {
        let raw = r#"{"batchcomplete":true,"query":{"pages":[
            {"pageid":155091857,"title":"File:Egmont.flac","index":2,
             "imageinfo":[{"size":94777164,"duration":540.89,"mime":"audio/flac","url":"https://upload.wikimedia.org/wikipedia/commons/8/85/Egmont.flac",
               "descriptionurl":"https://commons.wikimedia.org/wiki/File:Egmont.flac",
               "extmetadata":{"LicenseShortName":{"value":"CC BY-SA 3.0"},"LicenseUrl":{"value":"https://creativecommons.org/licenses/by-sa/3.0"},
                              "Artist":{"value":"<a href=\"//x.org/User:Ana\" title=\"y\">Ana &amp; Eva</a>"},"ObjectName":{"value":"Egmont Overture"}}}],
             "videoinfo":[{"derivatives":[{"type":"audio/mpeg","src":"https://upload.wikimedia.org/wikipedia/commons/transcoded/8/85/Egmont.flac/Egmont.flac.mp3"}]}]},
            {"pageid":58780,"title":"File:Caruso-AveMaria.ogg","index":1,
             "imageinfo":[{"size":2716080,"duration":249.65,"mime":"application/ogg","url":"https://upload.wikimedia.org/wikipedia/commons/a/ae/Caruso-AveMaria.ogg",
               "extmetadata":{"LicenseShortName":{"value":"Public domain"}}}]},
            {"pageid":3,"title":"File:Trozo.ogg","index":3,"imageinfo":[{"size":500,"duration":12.4,"mime":"audio/ogg","url":"https://upload.wikimedia.org/x.ogg","extmetadata":{"LicenseShortName":{"value":"Public domain"}}}],
             "videoinfo":[{"derivatives":[{"type":"audio/mpeg","src":"https://upload.wikimedia.org/x.ogg.mp3"}]}]},
            {"pageid":4,"title":"File:Notas.mid","index":4,"imageinfo":[{"size":500,"duration":90,"mime":"audio/midi","url":"https://upload.wikimedia.org/x.mid","extmetadata":{"LicenseShortName":{"value":"Public domain"}}}]},
            {"pageid":5,"title":"File:Sin permiso.ogg","index":5,"imageinfo":[{"size":500,"duration":90,"mime":"audio/ogg","url":"https://upload.wikimedia.org/x.ogg"}]}
        ]}}"#;
        let answer: Answer = serde_json::from_str(raw).unwrap();
        let mut pages = answer.query.unwrap().pages;
        pages.sort_by_key(|p| p.index);
        // Su copia, si la hay; si no, el original.
        assert!(pages[0].file().unwrap().ends_with("Caruso-AveMaria.ogg"));
        assert!(pages[1].file().unwrap().ends_with("Egmont.flac.mp3"));
        assert!(pages[2].file().unwrap().ends_with("x.ogg.mp3"));
        let hits: Vec<Hit> = pages.into_iter().filter_map(Page::hit).collect();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].track.title, "Caruso-AveMaria");
        assert_eq!(hits[0].rights.license, "Public domain");
        assert_eq!(hits[1].track.title, "Egmont Overture");
        assert_eq!(hits[1].rights.by, "Ana & Eva");
        assert_eq!(
            hits[1].rights.url,
            "https://creativecommons.org/licenses/by-sa/3.0/"
        );
        assert_eq!(hits[1].track.dur_ms, 540_890);
        assert_eq!(unquoted("\"Maple Leaf Rag\"".into()), "Maple Leaf Rag");
        assert_eq!(unquoted("\"Uno\" y \"Dos\"".into()), "\"Uno\" y \"Dos\"");
        // Saturado: un 200 con su error.
        let busy: Answer =
            serde_json::from_str(r#"{"error":{"code":"cirrussearch-too-busy-error","info":"x"}}"#)
                .unwrap();
        assert!(busy.error.unwrap().code.contains("busy"));
    }
}
