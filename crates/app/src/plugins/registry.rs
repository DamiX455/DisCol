//! Registro estático. Solo las opciones modificadas y los plugins activos usan el montón.
use super::Config;
use crate::ui::RowData;
use dl_core::model::Message;
use serde_json::Value;

pub enum Kind {
    Bool(bool),
    Number(i64, i64, i64),
    Text(&'static str),
    Choice(&'static [(&'static str, &'static str)]),
}
pub struct OptionSpec(pub &'static str, pub &'static str, pub Kind);

impl OptionSpec {
    pub fn validate(&self, value: &Value) -> bool {
        match self.2 {
            Kind::Bool(_) => value.is_boolean(),
            Kind::Number(_, min, max) => value.as_i64().is_some_and(|n| (min..=max).contains(&n)),
            Kind::Text(_) => value
                .as_str()
                .is_some_and(|s| s.len() <= 512 && !s.contains('\0')),
            Kind::Choice(options) => options.iter().any(|(k, _)| value == k),
        }
    }

    pub fn default(&self) -> Value {
        match self.2 {
            Kind::Bool(b) => b.into(),
            Kind::Number(n, ..) => n.into(),
            Kind::Text(t) => t.into(),
            Kind::Choice(xs) => xs[0].0.into(),
        }
    }
}

pub struct Native {
    pub name: &'static str,
    pub description: &'static str,
    pub options: &'static [OptionSpec],
}

use Kind::*;
use OptionSpec as Opt;
macro_rules! plugin {
    ($name:literal,$desc:literal $(,$opt:expr)* $(,)?) => {
        Native { name:$name, description:$desc, options:&[$($opt),*] }
    }
}
pub static REGISTRY: &[Native] = &[
    plugin!(
        "MessageClickActions",
        "Haz doble clic para editar tu mensaje o responder al de otra persona.",
        Opt("edit", "Editar mis mensajes", Bool(true)),
        Opt("reply", "Responder a otros", Bool(true))
    ),
    plugin!(
        "BetterRoleDot",
        "Resalta el color del rol junto al autor y en las etiquetas del perfil.",
        Opt(
            "size",
            "Diámetro del punto en píxeles (8–14)",
            Number(11, 8, 14)
        ),
        Opt(
            "chips",
            "Teñir las etiquetas de roles del perfil",
            Bool(true)
        )
    ),
    plugin!(
        "FriendsSince",
        "Muestra la fecha de inicio de la amistad en el perfil si Discord la proporciona.",
        Opt("utc", "Mostrar la fecha en UTC", Bool(false))
    ),
    plugin!(
        "WhoReacted",
        "Haz clic derecho en una reacción para consultar quién reaccionó.",
        Opt("limit", "Número máximo de nombres (1–10)", Number(5, 1, 10))
    ),
    plugin!(
        "ReverseImageSearch",
        "Busca un enlace público de imagen desde el menú del mensaje. Se comparte la URL con el servicio elegido.",
        Opt(
            "engine",
            "Servicio de búsqueda",
            Choice(&[("lens", "Google Lens"), ("tineye", "TinEye")])
        )
    ),
    plugin!(
        "RelationshipNotifier",
        "Avisa cuando cambia el número de amigos o llegan solicitudes.",
        Opt("requests", "Avisar de nuevas solicitudes", Bool(true))
    ),
    plugin!(
        "PermissionsViewer",
        "Muestra tus permisos de escritura y gestión en el canal abierto.",
        Opt("manage", "Incluir permisos de gestión", Bool(true))
    ),
    plugin!(
        "MessageLinkEmbeds",
        "Previsualiza enlaces a mensajes ya cargados del mismo canal.",
        Opt("author", "Mostrar el nombre del autor", Bool(true))
    ),
    plugin!(
        "CopyUserURLs",
        "Copia el enlace de un perfil desde su ficha.",
        Opt("app", "Usar enlaces discord://", Bool(false))
    ),
    plugin!(
        "MemberCount",
        "Muestra el total de miembros bajo los canales cuando hay lista disponible.",
        Opt("online", "Incluir conectados", Bool(true))
    ),
    plugin!(
        "ServerInfo",
        "Muestra la fecha de creación del servidor bajo los canales.",
        Opt("id", "Incluir el identificador", Bool(false))
    ),
    plugin!(
        "NoBlockedMessages",
        "Oculta por completo los mensajes de personas bloqueadas.",
        Opt(
            "mentions",
            "Conservar el aviso de mensajes que me mencionan",
            Bool(false)
        )
    ),
    plugin!(
        "PlatformIndicators",
        "Muestra los dispositivos conocidos junto al autor en el chat.",
        Opt("mobile", "Mostrar solo móviles", Bool(false))
    ),
    plugin!(
        "NoTypingAnimation",
        "Oculta el indicador de escritura recibido en el chat.",
        Opt(
            "private",
            "Ocultarlo también en mensajes privados",
            Bool(true)
        )
    ),
    plugin!(
        "ValidUser",
        "Muestra el identificador en las menciones de usuarios sin nombre conocido.",
        Opt("prefix", "Incluir la palabra usuario", Bool(true))
    ),
    plugin!(
        "AnonymiseFileNames",
        "Cambia el nombre de los archivos al subirlos y conserva la extensión.",
        Opt("prefix", "Prefijo del archivo", Text("archivo"))
    ),
    plugin!(
        "ClearURLs",
        "Elimina parámetros de rastreo de los enlaces antes de enviar.",
        Opt(
            "social",
            "Quitar también el parámetro «si» de YouTube y Spotify",
            Bool(true)
        )
    ),
    plugin!(
        "CustomCommands",
        "Sustituye un comando exacto por tu respuesta al enviar.",
        Opt("command", "Comando con /", Text("/hola")),
        Opt("response", "Respuesta", Text("¡Hola!"))
    ),
    plugin!(
        "FakeNitro",
        "Envía emojis externos como enlaces al CDN de Discord.",
        Opt("enableEmojiBypass", "Convertir emojis externos", Bool(true)),
        Opt(
            "emojiSize",
            "Tamaño en píxeles (16–512)",
            Number(48, 16, 512)
        )
    ),
    plugin!(
        "ImageFilename",
        "Muestra el nombre de las imágenes debajo del texto del mensaje.",
        Opt("includeSize", "Incluir tamaño", Bool(false))
    ),
    plugin!(
        "IrcColors",
        "Asigna un color estable al autor de cada mensaje.",
        Opt("includeSelf", "Colorear también mi nombre", Bool(true))
    ),
    plugin!(
        "NoF1",
        "Intercepta la tecla de ayuda F1 en la ventana principal."
    ),
    plugin!(
        "NoReplyMention",
        "Evita que la respuesta mencione al autor. Conserva las menciones explícitas.",
        Opt("files", "Aplicar también a adjuntos", Bool(true))
    ),
    plugin!(
        "ReplyTimestamp",
        "Añade la hora del mensaje citado a las respuestas.",
        Opt("date", "Incluir fecha si es de otro día", Bool(true))
    ),
    plugin!(
        "SendTimestamps",
        "Convierte /en 15m o /en 2h en una marca de tiempo de Discord.",
        Opt(
            "style",
            "Formato",
            Choice(&[("R", "Relativo"), ("t", "Hora"), ("F", "Fecha y hora")])
        )
    ),
    plugin!(
        "ShowMeYourName",
        "Muestra el usuario junto al nombre visible en el chat.",
        Opt(
            "mode",
            "Orden de nombres",
            Choice(&[
                ("user-nick", "Usuario y nombre"),
                ("nick-user", "Nombre y usuario"),
                ("user", "Solo usuario"),
                ("nick", "Solo nombre")
            ])
        ),
        Opt("inReplies", "También en citas", Bool(false))
    ),
    plugin!(
        "SilentTyping",
        "Oculta el aviso de que estás escribiendo.",
        Opt("isEnabled", "Ocultar escritura", Bool(true)),
        Opt(
            "showTypingIn",
            "Excepto en estos canales (ID separados por comas)",
            Text("")
        )
    ),
    plugin!(
        "TextReplace",
        "Reemplaza texto literal antes del envío. No interpreta expresiones regulares.",
        Opt("find", "Buscar", Text("")),
        Opt("replace", "Sustituir por", Text("")),
        Opt("onlyIfIncludes", "Solo si el mensaje contiene", Text(""))
    ),
    plugin!(
        "Unindent",
        "Quita la sangría común al leer bloques de código.",
        Opt("tabs", "Incluir tabuladores", Bool(true))
    ),
];

pub fn find(name: &str) -> Option<&'static Native> {
    REGISTRY.iter().find(|p| p.name == name)
}

pub struct Paint<'a> {
    pub message: &'a Message,
    /// El mensaje respondido y el nombre con que se ve su autor.
    pub reply: Option<(&'a Message, &'a str)>,
    pub now: u64,
    pub offset: i32,
}

pub trait Plugin {
    fn before_send(
        &self,
        cfg: &Config,
        text: &mut String,
        local: &dyn Fn(u64) -> bool,
        now: u64,
    ) -> super::config::Result<()>;
    fn paint(&self, cfg: &Config, ctx: &Paint<'_>, row: &mut RowData);
    fn suppress_typing(&self, cfg: &Config, channel: u64) -> bool;
}

impl Plugin for Native {
    fn suppress_typing(&self, cfg: &Config, channel: u64) -> bool {
        self.name == "SilentTyping"
            && cfg.flag(self, "isEnabled")
            && !cfg
                .text(self, "showTypingIn")
                .split(',')
                .any(|id| id.trim().parse() == Ok(channel))
    }

    fn before_send(
        &self,
        cfg: &Config,
        text: &mut String,
        local: &dyn Fn(u64) -> bool,
        now: u64,
    ) -> super::config::Result<()> {
        let opt = |key| cfg.text(self, key);
        match self.name {
            "ClearURLs" => *text = clean_urls(text, cfg.flag(self, "social")),
            "CustomCommands" if text.starts_with('/') && text.as_str() == opt("command") => {
                *text = opt("response").into()
            }
            "FakeNitro" if cfg.flag(self, "enableEmojiBypass") => {
                let n = cfg.option(self, "emojiSize").as_i64().unwrap_or(48);
                *text = emoji_links(text, local, n);
            }
            "SendTimestamps" => {
                if let Some(delta) = text.strip_prefix("/en ").and_then(duration) {
                    *text = format!("<t:{}:{}>", now + delta, opt("style"));
                }
            }
            "TextReplace" if !opt("find").is_empty() && text.contains(opt("onlyIfIncludes")) => {
                let (from, to) = (opt("find"), opt("replace"));
                // No multiplicar una entrada grande por el tamaño de la sustitución.
                let count = text.matches(from).count();
                if text.len() - count * from.len() + count * to.len() > 8000 {
                    return Err(t!("TextReplace produciría más de 2000 caracteres."));
                }
                *text = text.replace(from, to);
            }
            _ => {}
        }
        Ok(())
    }

    fn paint(&self, cfg: &Config, ctx: &Paint<'_>, row: &mut RowData) {
        match self.name {
            "Unindent" => {
                for (kind, text) in &mut row.spans {
                    if *kind == "codeblock" {
                        *text = unindent(text, cfg.flag(self, "tabs"));
                    }
                }
            }
            "ImageFilename" => {
                for file in &row.attachments {
                    if file.image.is_some() {
                        let size = if cfg.flag(self, "includeSize") {
                            format!(" · {}", file.size)
                        } else {
                            String::new()
                        };
                        row.spans.push(("text", format!("\n{}{}", file.name, size)));
                    }
                }
            }
            "ShowMeYourName" => {
                let mode = cfg.text(self, "mode");
                row.author = author(&row.author, ctx.message, mode);
                if cfg.flag(self, "inReplies")
                    && let Some((r, name)) = ctx.reply
                {
                    let old = format!("@{name} ");
                    row.reply_to =
                        row.reply_to
                            .replacen(&old, &format!("@{} ", author(name, r, mode)), 1);
                }
            }
            "ReplyTimestamp" => {
                if let Some((r, _)) = ctx.reply {
                    let t = crate::ui::format_time(
                        crate::ui::snowflake_ms(r.id),
                        ctx.now,
                        ctx.offset,
                        !cfg.flag(self, "date"),
                    );
                    row.reply_to = format!("{t} · {}", row.reply_to);
                }
            }
            _ => {}
        }
    }
}

/// `nick`: el nombre con que se ve el autor de `m` (apodo incluido).
fn author(nick: &str, m: &Message, mode: &str) -> String {
    let nick = nick.to_owned();
    let user = dl_core::text::display_line(&m.author.username);
    match mode {
        "user" => format!("@{user}"),
        "nick" => nick,
        _ if nick == user => nick,
        "nick-user" => format!("{nick} (@{user})"),
        _ => format!("@{user} ({nick})"),
    }
}

fn duration(text: &str) -> Option<u64> {
    let unit = match text.as_bytes().last()? {
        b's' => 1,
        b'm' => 60,
        b'h' => 3600,
        b'd' => 86400,
        _ => return None,
    };
    text[..text.len() - 1]
        .parse::<u64>()
        .ok()?
        .checked_mul(unit)
        .filter(|s| (1..=31536000).contains(s))
}

fn unindent(text: &str, tabs: bool) -> String {
    let n = text
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.bytes()
                .take_while(|b| *b == b' ' || (tabs && *b == b'\t'))
                .count()
        })
        .min()
        .unwrap_or(0);
    text.lines()
        .map(|line| {
            if line.trim().is_empty() {
                ""
            } else {
                &line[n..]
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn clean_urls(text: &str, social: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        let url = word
            .trim_start_matches(['<', '('])
            .trim_end_matches(|c: char| c.is_whitespace() || ">).,;!".contains(c));
        let Some((base, query)) = url.split_once('?').filter(|(b, _)| {
            !b.contains('#') && (b.starts_with("https://") || b.starts_with("http://"))
        }) else {
            out.push_str(word);
            continue;
        };
        let (params, hash) = query.split_at(query.find('#').unwrap_or(query.len()));
        let host = base
            .split('/')
            .nth(2)
            .unwrap_or_default()
            .trim_start_matches("www.");
        let kept: Vec<_> = params
            .split('&')
            .filter(|p| {
                let k = p.split('=').next().unwrap_or_default().to_ascii_lowercase();
                !(k.starts_with("utm_")
                    || matches!(
                        &*k,
                        "fbclid" | "gclid" | "msclkid" | "igshid" | "mc_cid" | "mc_eid" | "dclid"
                    )
                    || (social
                        && k == "si"
                        && matches!(host, "youtube.com" | "youtu.be" | "open.spotify.com")))
            })
            .collect();
        let sep = if kept.is_empty() { "" } else { "?" };
        out.push_str(&word.replacen(url, &format!("{base}{sep}{}{hash}", kept.join("&")), 1));
    }
    out
}

fn emoji_links(text: &str, local: &dyn Fn(u64) -> bool, size: i64) -> String {
    let mut result = String::new();
    for (i, part) in text.split('<').enumerate() {
        if i == 0 {
            result.push_str(part);
            continue;
        }
        if let Some((token, tail)) = part.split_once('>')
            && let Some((prefix, rest)) = token.split_once(':')
            && matches!(prefix, "a" | "")
            && let Some((name, id)) = rest.split_once(':')
            && (2..=32).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && id.bytes().all(|b| b.is_ascii_digit())
            && let Ok(id) = id.parse::<u64>()
            && id != 0
            && !local(id)
        {
            let ext = if prefix == "a" { "gif" } else { "png" };
            if !result.is_empty() && !result.ends_with(char::is_whitespace) {
                result.push(' ');
            }
            result.push_str(&format!(
                "https://cdn.discordapp.com/emojis/{id}.{ext}?size={size}"
            ));
            if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
                result.push(' ');
            }
            result.push_str(tail);
        } else {
            result.push('<');
            result.push_str(part);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transforms() {
        assert_eq!(
            clean_urls(
                "a  <https://a/?utm_a=1&x=2#z>\nhttps://youtu.be/b?si=1",
                true
            ),
            "a  <https://a/?x=2#z>\nhttps://youtu.be/b"
        );
        assert_eq!(clean_urls("https://a/?si=a", true), "https://a/?si=a");
        assert_eq!(
            emoji_links("<:cat:1> <a:dog:2>", &|id| id == 1, 64),
            "<:cat:1> https://cdn.discordapp.com/emojis/2.gif?size=64"
        );
        assert_eq!(duration("3h"), Some(10800));
        assert_eq!(duration("18446744073709551615d"), None);
        assert_eq!(unindent("  á\n    a\n\n  b", true), "á\n  a\n\nb");
    }
}
