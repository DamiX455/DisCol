//! La foto de un artista: la que tiene en Wikidata, que está en Wikimedia
//! Commons y es libre, pero obliga a decir de quién es.

use lily_proto::{Code, Fault};
use serde::Deserialize;

use crate::net::{Net, Result, Wait};
use crate::sources::commons;

#[derive(Deserialize)]
struct Answer {
    /// Una lista vacía si no tiene ninguna.
    #[serde(default)]
    claims: Claims,
}

#[derive(Deserialize, Default)]
struct Claims {
    #[serde(default, rename = "P18")]
    images: Vec<Claim>,
}

#[derive(Deserialize)]
struct Claim {
    mainsnak: Snak,
    #[serde(default)]
    rank: String,
}

#[derive(Deserialize)]
struct Snak {
    datavalue: Option<Value>,
}

#[derive(Deserialize)]
struct Value {
    value: String,
}

impl Answer {
    /// La que prefieren sus editores, o la primera.
    fn file(self) -> Option<String> {
        let mut images = self.claims.images;
        images.sort_by_key(|c| c.rank != "preferred");
        let files = images.into_iter().filter_map(|c| c.mainsnak.datavalue);
        let mut files = files.map(|v| v.value);
        files.find(|f| f.len() <= 240 && !f.chars().any(char::is_control))
    }
}

/// La clave de la foto y de quién es. `code` es el de Wikidata: «Q44190».
pub fn of(net: &Net, wait: &Wait, code: &str) -> Result<(String, String)> {
    let url = format!(
        "https://www.wikidata.org/w/api.php?action=wbgetclaims&entity={code}&property=P18\
         &format=json&formatversion=2"
    );
    let answer: Answer = net.ask(wait, &url, None, 256 << 10)?;
    let file = answer
        .file()
        .ok_or_else(|| Fault::new(Code::NotFound, "No tiene foto."))?;
    let rights = commons::credit(net, &file)?.clean();
    let by = if rights.by.is_empty() {
        "Wikimedia Commons"
    } else {
        &rights.by
    };
    Ok((format!("wm:{file}"), format!("{by} · {}", rights.license)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preferred_photo_wins() {
        let file = |raw: &str| serde_json::from_str::<Answer>(raw).unwrap().file();
        let raw = r#"{"claims":{"P18":[
            {"mainsnak":{"snaktype":"novalue"},"rank":"normal"},
            {"mainsnak":{"datavalue":{"value":"Vieja.jpg","type":"string"}},"rank":"normal"},
            {"mainsnak":{"datavalue":{"value":"Una foto, 2016.png","type":"string"}},"rank":"preferred"}]}}"#;
        assert_eq!(file(raw).as_deref(), Some("Una foto, 2016.png"));
        assert_eq!(file(r#"{"claims":[]}"#), None);
        assert_eq!(file(r#"{"claims":{}}"#), None);
        assert_eq!(file(r#"{"error":{"code":"no-such-entity"}}"#), None);
    }
}
