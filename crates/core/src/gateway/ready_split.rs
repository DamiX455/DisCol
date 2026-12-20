//! READY servidor a servidor. Con una cuenta grande el JSON pasa de varios
//! MB y casi todo es `d.guilds`: aquí cada servidor se convierte en cuanto
//! termina de descomprimirse y su texto se suelta. Nunca están a la vez en
//! memoria el JSON entero y lo ya leído. El resto del mensaje queda igual,
//! con `"guilds":[]`.

use crate::store::ReadyGuild;

/// Servidores ya convertidos, en su orden. `None`: entrada ilegible, que
/// cuenta para emparejar `merged_members`.
pub type ReadyGuilds = Vec<Option<ReadyGuild>>;

/// Cómo empieza un READY de Discord.
const START: &[u8] = br#"{"t":"READY","#;

#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// Fuera de la lista de servidores.
    Rest,
    /// Visto `"guilds"` como clave de `d`; falta su `[`.
    Key,
    /// En la lista, entre dos servidores.
    List,
    /// Dentro de un servidor.
    Guild,
}

pub(super) struct ReadySplit {
    rest: Vec<u8>,
    guild: Vec<u8>,
    guilds: ReadyGuilds,
    place: Place,
    /// Objetos y listas abiertos.
    depth: u32,
    string: bool,
    escape: bool,
    /// Inicio en `rest` de la última cadena, solo a la altura de las claves
    /// de `d`.
    key_at: usize,
    key_end: bool,
}

impl ReadySplit {
    /// Para un mensaje que empieza por `head`, si es un READY.
    pub fn new(head: &[u8]) -> Option<Self> {
        head.starts_with(START).then(|| Self {
            rest: Vec::new(),
            guild: Vec::new(),
            guilds: Vec::new(),
            place: Place::Rest,
            depth: 0,
            string: false,
            escape: false,
            key_at: 0,
            key_end: false,
        })
    }

    /// El siguiente trozo del mensaje, cortado por donde sea.
    pub fn feed(&mut self, mut chunk: &[u8]) {
        while let Some(&b) = chunk.first() {
            if self.string {
                // De una vez hasta la próxima comilla o barra.
                let n = if self.escape {
                    self.escape = false;
                    1
                } else {
                    let end = chunk.iter().position(|&b| b == b'"' || b == b'\\');
                    match end {
                        Some(i) if chunk[i] == b'\\' => {
                            self.escape = true;
                            i + 1
                        }
                        Some(i) => {
                            self.string = false;
                            self.key_end = self.depth == 2;
                            i + 1
                        }
                        None => chunk.len(),
                    }
                };
                self.keep(&chunk[..n]);
                chunk = &chunk[n..];
                continue;
            }
            chunk = &chunk[1..];
            self.token(b);
        }
    }

    fn token(&mut self, b: u8) {
        let spaces = matches!(b, b' ' | b'\n' | b'\r' | b'\t');
        match b {
            b'"' => {
                self.string = true;
                self.key_at = self.rest.len();
            }
            b'{' | b'[' => {
                self.depth += 1;
                match self.place {
                    Place::Key if b == b'[' => {
                        self.place = Place::List;
                        self.rest.push(b);
                        return;
                    }
                    Place::List => self.place = Place::Guild,
                    _ => {}
                }
            }
            b'}' | b']' => {
                self.depth = self.depth.saturating_sub(1);
                if self.place == Place::Guild && self.depth == 3 {
                    self.guild.push(b);
                    self.finish_guild();
                    return;
                }
                if self.place == Place::List {
                    self.place = Place::Rest;
                }
            }
            b':' if self.place == Place::Rest
                && std::mem::take(&mut self.key_end)
                && self.rest[self.key_at..].starts_with(b"\"guilds\"") =>
            {
                self.place = Place::Key;
                self.rest.push(b);
                return;
            }
            _ => {}
        }
        if !spaces {
            self.key_end = false;
            if self.place == Place::Key {
                // `null` u otra cosa: no es una lista.
                self.place = Place::Rest;
            }
        }
        self.keep(&[b]);
    }

    fn keep(&mut self, bytes: &[u8]) {
        match self.place {
            Place::Guild => self.guild.extend_from_slice(bytes),
            // Las comas entre servidores (y cualquier valor que no sea un
            // objeto) se quedan fuera de la lista vacía.
            Place::List => {}
            Place::Rest | Place::Key => self.rest.extend_from_slice(bytes),
        }
    }

    fn finish_guild(&mut self) {
        self.place = Place::List;
        if self.guilds.len() < crate::store::MAX_GUILDS {
            let guild = serde_json::from_slice(&self.guild)
                .ok()
                .and_then(ReadyGuild::parse);
            self.guilds.push(guild);
        }
        self.guild.clear();
    }

    /// El resto del mensaje y los servidores.
    pub fn finish(self) -> (Vec<u8>, ReadyGuilds) {
        (self.rest, self.guilds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn split(json: &str, chunk: usize) -> (Value, ReadyGuilds) {
        let mut s = ReadySplit::new(json.as_bytes()).unwrap();
        for part in json.as_bytes().chunks(chunk) {
            s.feed(part);
        }
        let (rest, guilds) = s.finish();
        (serde_json::from_slice(&rest).unwrap(), guilds)
    }

    #[test]
    fn takes_the_guilds_out_whatever_the_chunks() {
        let tricky = r#"{"t":"READY","s":1,"op":0,"d":{"note":"\"guilds\":[{]","list":["guilds",{"guilds":[1]}],
            "guilds" : [ {"id":"7","name":"a \"}] b\\","channels":[{"id":"1","type":0,"name":"x"}]} , {"id":[]},
            {"id":"8","properties":{"name":"ocho"}} ], "user":{"id":"5","guilds":[{"id":"1"}]},"z":null}}"#;
        for chunk in [1, 2, 3, 7, 64, 4096] {
            let (rest, guilds) = split(tricky, chunk);
            assert_eq!(
                rest["d"],
                json!({"note":"\"guilds\":[{]","list":["guilds",{"guilds":[1]}],"guilds":[],
                       "user":{"id":"5","guilds":[{"id":"1"}]},"z":null}),
                "{chunk}"
            );
            let names: Vec<_> = guilds
                .iter()
                .map(|g| g.as_ref().map(|g| g.guild().name.to_string()))
                .collect();
            assert_eq!(
                names,
                [Some("a \"}] b\\".to_owned()), None, Some("ocho".to_owned())],
                "{chunk}"
            );
        }
    }

    #[test]
    fn guilds_that_are_not_a_list_stay() {
        let (rest, guilds) = split(r#"{"t":"READY","d":{"guilds":null,"a":[{"b":1}]}}"#, 5);
        assert_eq!(rest["d"], json!({"guilds":null,"a":[{"b":1}]}));
        assert!(guilds.is_empty());
    }

    #[test]
    fn only_ready_is_split() {
        assert!(ReadySplit::new(br#"{"t":"READY_SUPPLEMENTAL","s":2}"#).is_none());
        assert!(ReadySplit::new(br#"{"op":0,"d":{}}"#).is_none());
    }
}
