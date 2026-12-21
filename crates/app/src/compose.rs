//! Composer helpers with no Slint or Store inside: the word being typed
//! for autocompletion (`@usuario`, `#canal`, `:emoji`), ranking, turning
//! the readable `@Nombre` the editor shows into Discord's `<@id>` before
//! sending (and back when editing), and the built-in emoji list.

/// What the word at the cursor asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// `@`: users (and roles when known).
    At,
    /// `#`: channels.
    Hash,
    /// `:` followed by two or more letters: emoji.
    Colon,
}

/// The word being completed: its trigger, where it starts (byte offset of
/// the trigger) and the text typed after the trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub trigger: Trigger,
    pub start: usize,
    pub query: String,
}

/// Longest query looked at; longer words are not completed.
const MAX_QUERY: usize = 32;

/// The word ending at `cursor` (a byte offset into `text`) if it starts
/// with a trigger at the start of the text or after a space.
pub fn word_at(text: &str, cursor: usize) -> Option<Word> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let start = before
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());
    let word = &before[start..];
    let mut chars = word.chars();
    let trigger = match chars.next()? {
        '@' => Trigger::At,
        '#' => Trigger::Hash,
        ':' => Trigger::Colon,
        _ => return None,
    };
    let query: String = chars.collect();
    if query.chars().count() > MAX_QUERY || query.contains(['@', '#', ':', '<', '>']) {
        return None;
    }
    if trigger == Trigger::Colon && query.chars().count() < 2 {
        return None;
    }
    Some(Word {
        trigger,
        start,
        query,
    })
}

/// `s` en minúsculas y sin tildes, para comparar.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
            'ç' => 'c',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

/// How well `name` matches `query` (lower is better): 0 prefix, 1 a later
/// word starts with it, 2 contains it. `None`: no match. Case and accents
/// are ignored; an empty query matches everything with 0.
pub fn rank(query: &str, name: &str) -> Option<u8> {
    let q = fold(query);
    if q.is_empty() {
        return Some(0);
    }
    let n = fold(name);
    if n.starts_with(&q) {
        return Some(0);
    }
    if n.split([' ', '-', '_', '.'])
        .skip(1)
        .any(|w| w.starts_with(&q))
    {
        return Some(1);
    }
    n.contains(&q).then_some(2)
}

/// Readable forms the editor shows (`@Ana`, `#general`, `:gato:`) and the
/// Discord syntax they stand for (`<@1>`, `<#2>`, `<:gato:3>`). Bounded;
/// the newest entry for a form wins.
#[derive(Debug, Default, Clone)]
pub struct Mentions(Vec<(String, String)>);

/// Forms remembered at most.
pub const MAX_MENTIONS: usize = 64;

impl Mentions {
    pub fn add(&mut self, shown: &str, token: &str) {
        self.0.retain(|(s, _)| s != shown);
        if self.0.len() == MAX_MENTIONS {
            self.0.remove(0);
        }
        self.0.push((shown.to_owned(), token.to_owned()));
    }

    /// Las formas que se ven en el editor.
    pub fn forms(&self) -> Vec<String> {
        self.0.iter().map(|m| m.0.clone()).collect()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// `text` with every remembered form that stands as a word replaced by
    /// its syntax. Longer forms first, so `@Ana María` wins over `@Ana`.
    /// Code spans and blocks are left alone.
    pub fn expand(&self, text: &str) -> String {
        if self.0.is_empty() {
            return text.to_owned();
        }
        let mut forms: Vec<&(String, String)> = self.0.iter().collect();
        forms.sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        let bytes = text.as_bytes();
        let mut in_code = false;
        while i < text.len() {
            if bytes[i] == b'`' {
                in_code = !in_code;
                out.push('`');
                i += 1;
                continue;
            }
            let boundary_before = i == 0
                || text[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_whitespace() || c == '(');
            if !in_code && boundary_before {
                let hit = forms.iter().find(|(shown, _)| {
                    text[i..].starts_with(shown.as_str())
                        && text[i + shown.len()..]
                            .chars()
                            .next()
                            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
                });
                if let Some((shown, token)) = hit {
                    out.push_str(token);
                    i += shown.len();
                    continue;
                }
            }
            let c = text[i..].chars().next().unwrap_or(' ');
            out.push(c);
            i += c.len_utf8();
        }
        out
    }
}

/// What a piece of Discord syntax names, for [`collapse`].
pub enum Named {
    User(u64),
    Channel(u64),
}

/// The editor form of `content`: `<@id>` / `<@!id>` become `@Nombre` and
/// `<#id>` `#canal` when `name` knows them, custom emoji `<:x:id>` become
/// `:x:`; each replacement is remembered in `mentions` so sending turns it
/// back. Unknown ids stay as they are.
pub fn collapse(
    content: &str,
    name: &dyn Fn(Named) -> Option<String>,
    mentions: &mut Mentions,
) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        let Some(close) = tail.find('>') else {
            out.push_str(tail);
            return out;
        };
        let token = &tail[..=close];
        let inner = &tail[1..close];
        let shown = if let Some(id) = inner
            .strip_prefix("@!")
            .or_else(|| inner.strip_prefix('@'))
            .filter(|s| !s.starts_with('&'))
            .and_then(|s| s.parse::<u64>().ok())
        {
            name(Named::User(id)).map(|n| (format!("@{n}"), format!("<@{id}>")))
        } else if let Some(id) = inner.strip_prefix('#').and_then(|s| s.parse().ok()) {
            name(Named::Channel(id)).map(|n| (format!("#{n}"), token.to_owned()))
        } else {
            let emoji = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':'));
            emoji.and_then(|e| {
                let (n, id) = e.rsplit_once(':')?;
                (!n.is_empty() && id.parse::<u64>().is_ok())
                    .then(|| (format!(":{n}:"), token.to_owned()))
            })
        };
        match shown {
            Some((shown, token)) => {
                mentions.add(&shown, &token);
                out.push_str(&shown);
            }
            None => out.push_str(token),
        }
        rest = &tail[close + 1..];
    }
    out.push_str(rest);
    out
}

/// `text` with the word that starts at `start` and ends at `cursor`
/// replaced by `insert` and a space; returns the new text and the cursor
/// after the space (byte offsets).
pub fn complete(text: &str, start: usize, cursor: usize, insert: &str) -> (String, usize) {
    let cursor = cursor.min(text.len());
    let start = start.min(cursor);
    if !text.is_char_boundary(start) || !text.is_char_boundary(cursor) {
        return (text.to_owned(), cursor);
    }
    let mut out = String::with_capacity(text.len() + insert.len() + 1);
    out.push_str(&text[..start]);
    out.push_str(insert);
    let after = &text[cursor..];
    if !after.starts_with(' ') {
        out.push(' ');
    }
    let pos = out.len() + usize::from(after.starts_with(' '));
    out.push_str(after);
    (out, pos)
}

/// Unicode emoji offered by the picker and by `:` completion, with Spanish
/// and English search words. Drawn by the system font.
pub const EMOJIS: &[(&str, &str)] = &[
    ("😀", "sonrisa feliz grinning smile"),
    ("😃", "sonrisa alegre smiley"),
    ("😄", "risa feliz smile"),
    ("😁", "dientes sonrisa grin"),
    ("😆", "carcajada laughing"),
    ("😅", "sudor risa sweat smile"),
    ("🤣", "rofl revolcarse risa"),
    ("😂", "lagrimas risa joy llorar de risa"),
    ("🙂", "leve sonrisa slight smile"),
    ("🙃", "al reves upside down"),
    ("😉", "guino wink"),
    ("😊", "sonrojo blush feliz"),
    ("😇", "angel inocente innocent"),
    ("🥰", "enamorado corazones love"),
    ("😍", "ojos corazon heart eyes"),
    ("🤩", "estrellas star struck"),
    ("😘", "beso kiss"),
    ("😋", "rico delicioso yum"),
    ("😛", "lengua tongue"),
    ("😜", "lengua guino crazy"),
    ("🤪", "loco zany"),
    ("🤑", "dinero money"),
    ("🤗", "abrazo hug"),
    ("🤭", "risita tapar boca"),
    ("🤫", "silencio shush"),
    ("🤔", "pensando thinking"),
    ("🤐", "boca cerrada zipper"),
    ("🤨", "ceja sospecha raised eyebrow"),
    ("😐", "neutral"),
    ("😑", "sin expresion expressionless"),
    ("😶", "sin boca no mouth"),
    ("😏", "picaro smirk"),
    ("😒", "aburrido unamused"),
    ("🙄", "ojos en blanco roll eyes"),
    ("😬", "mueca grimace"),
    ("😌", "aliviado relieved"),
    ("😔", "pensativo triste pensive"),
    ("😪", "sueno sleepy"),
    ("😴", "dormido sleeping"),
    ("😷", "mascarilla mask"),
    ("🤒", "enfermo fiebre sick"),
    ("🤢", "nauseas nauseated"),
    ("🤮", "vomito vomit"),
    ("🥵", "calor hot"),
    ("🥶", "frio cold"),
    ("😵", "mareado dizzy"),
    ("🤯", "explota cabeza mind blown"),
    ("🤠", "vaquero cowboy"),
    ("🥳", "fiesta party"),
    ("😎", "gafas guay cool sunglasses"),
    ("🤓", "nerd empollon"),
    ("🧐", "monoculo monocle"),
    ("😕", "confundido confused"),
    ("😟", "preocupado worried"),
    ("🙁", "triste leve frown"),
    ("😮", "sorpresa open mouth wow"),
    ("😲", "asombro astonished"),
    ("😳", "sonrojado flushed"),
    ("🥺", "suplica pleading"),
    ("😦", "frunce frowning"),
    ("😨", "miedo fearful"),
    ("😰", "ansioso anxious"),
    ("😥", "decepcion sad relieved"),
    ("😢", "llorar lagrima cry"),
    ("😭", "llanto sollozo sob"),
    ("😱", "grito miedo scream"),
    ("😖", "confundido confounded"),
    ("😣", "perseverar persevere"),
    ("😞", "decepcionado disappointed"),
    ("😓", "sudor frio sweat"),
    ("😩", "cansado weary"),
    ("😫", "agotado tired"),
    ("🥱", "bostezo yawn"),
    ("😤", "resoplido triumph"),
    ("😡", "enfadado furioso rage"),
    ("😠", "enojado angry"),
    ("🤬", "insultos cursing"),
    ("😈", "diablo sonrisa smiling imp"),
    ("💀", "calavera skull muerto"),
    ("💩", "caca poop"),
    ("🤡", "payaso clown"),
    ("👻", "fantasma ghost"),
    ("👽", "alien extraterrestre"),
    ("🤖", "robot"),
    ("😺", "gato sonrisa cat"),
    ("🙈", "mono no ver see no evil"),
    ("🙉", "mono no oir hear no evil"),
    ("🙊", "mono no hablar speak no evil"),
    ("👋", "hola saludo wave"),
    ("🤚", "mano levantada raised back"),
    ("✋", "mano alto hand"),
    ("👌", "ok vale"),
    ("🤌", "pellizco pinched"),
    ("✌️", "victoria paz victory"),
    ("🤞", "dedos cruzados suerte crossed fingers"),
    ("🤟", "te quiero love you gesture"),
    ("🤘", "rock cuernos metal"),
    ("🤙", "llamame call me"),
    ("👈", "izquierda point left"),
    ("👉", "derecha point right"),
    ("👆", "arriba point up"),
    ("👇", "abajo point down"),
    ("👍", "pulgar arriba bien like thumbs up si"),
    ("👎", "pulgar abajo mal dislike thumbs down no"),
    ("✊", "puno fist"),
    ("👊", "punetazo punch"),
    ("👏", "aplausos clap"),
    ("🙌", "celebrar manos arriba raised hands"),
    ("👐", "manos abiertas open hands"),
    ("🤝", "acuerdo apreton handshake"),
    ("🙏", "por favor gracias rezar pray"),
    ("💪", "fuerza musculo muscle"),
    ("👀", "ojos mirar eyes"),
    ("🧠", "cerebro brain"),
    ("❤️", "corazon rojo amor heart love"),
    ("🧡", "corazon naranja orange heart"),
    ("💛", "corazon amarillo yellow heart"),
    ("💚", "corazon verde green heart"),
    ("💙", "corazon azul blue heart"),
    ("💜", "corazon morado purple heart"),
    ("🖤", "corazon negro black heart"),
    ("🤍", "corazon blanco white heart"),
    ("💔", "corazon roto broken heart"),
    ("💕", "dos corazones two hearts"),
    ("💖", "corazon brillante sparkling heart"),
    ("💯", "cien perfecto hundred"),
    ("💢", "enfado anger"),
    ("💥", "explosion boom"),
    ("💫", "mareo dizzy star"),
    ("💦", "gotas sweat drops"),
    ("💤", "dormir zzz"),
    ("🔥", "fuego fire genial"),
    ("✨", "brillos sparkles"),
    ("⭐", "estrella star"),
    ("🌟", "estrella brillante glowing star"),
    ("⚡", "rayo energia zap"),
    ("🌈", "arcoiris rainbow"),
    ("☀️", "sol sun"),
    ("🌙", "luna moon"),
    ("❄️", "nieve copo snowflake"),
    ("☕", "cafe coffee"),
    ("🍕", "pizza"),
    ("🍔", "hamburguesa burger"),
    ("🍟", "patatas papas fries"),
    ("🌮", "taco"),
    ("🍿", "palomitas popcorn"),
    ("🍰", "pastel tarta cake"),
    ("🎂", "cumpleanos birthday cake"),
    ("🍺", "cerveza beer"),
    ("🍻", "brindis cheers"),
    ("🍷", "vino wine"),
    ("🎉", "fiesta celebrar tada party"),
    ("🎊", "confeti confetti"),
    ("🎁", "regalo gift"),
    ("🏆", "trofeo ganador trophy"),
    ("🥇", "oro primero gold medal"),
    ("⚽", "futbol soccer"),
    ("🏀", "baloncesto basketball"),
    ("🎮", "videojuego mando game"),
    ("🎧", "auriculares headphones"),
    ("🎵", "musica nota music"),
    ("🎤", "microfono mic"),
    ("📷", "camara foto camera"),
    ("💻", "portatil ordenador laptop"),
    ("📱", "movil telefono phone"),
    ("💡", "idea bombilla bulb"),
    ("📌", "chincheta pin"),
    ("📎", "clip paperclip"),
    ("🔗", "enlace link"),
    ("🔒", "candado bloqueado lock"),
    ("🔔", "campana bell"),
    ("⏰", "alarma reloj alarm"),
    ("⌛", "reloj arena hourglass"),
    ("🚀", "cohete rocket"),
    ("🚗", "coche car"),
    ("✈️", "avion airplane"),
    ("🏠", "casa house"),
    ("🐶", "perro dog"),
    ("🐱", "gato cat"),
    ("🐸", "rana frog"),
    ("🐧", "pinguino penguin"),
    ("🦄", "unicornio unicorn"),
    ("🌹", "rosa flor rose"),
    ("🌻", "girasol sunflower"),
    ("🍀", "trebol suerte clover"),
    ("✅", "hecho check si listo done"),
    ("☑️", "casilla marcada ballot"),
    ("❌", "cruz no error x"),
    ("❗", "exclamacion exclamation"),
    ("❓", "pregunta question"),
    ("⚠️", "aviso cuidado warning"),
    ("🚫", "prohibido no entry"),
    ("🆗", "ok boton"),
    ("➕", "mas plus"),
    ("➖", "menos minus"),
    ("➡️", "flecha derecha arrow right"),
    ("⬅️", "flecha izquierda arrow left"),
    ("⬆️", "flecha arriba arrow up"),
    ("⬇️", "flecha abajo arrow down"),
    ("🔄", "repetir actualizar refresh"),
    ("👑", "corona rey crown"),
    ("💎", "diamante gem"),
    ("💰", "bolsa dinero money bag"),
    ("📈", "subida grafica chart up"),
    ("📉", "bajada grafica chart down"),
    ("🗿", "moai piedra"),
    ("🫡", "saludo militar salute"),
    ("🫠", "derretirse melting"),
    ("🥲", "sonrisa lagrima smile tear"),
];

const EMOJIS_PT: &[(&str, &str)] = include!("emoji_pt.rs");

pub fn emoji_index() -> &'static [(&'static str, &'static str)] {
    if dl_core::idioma::actual() == dl_core::idioma::Idioma::Pt {
        EMOJIS_PT
    } else {
        EMOJIS
    }
}

/// Built-in emoji matching `query` (all of them when it is empty), best
/// matches first, at most `max`.
pub fn emoji_matches(query: &str, max: usize) -> Vec<&'static str> {
    matching(emoji_index(), query, max)
}

fn matching(index: &[(&'static str, &str)], query: &str, max: usize) -> Vec<&'static str> {
    if query.is_empty() {
        return index.iter().take(max).map(|e| e.0).collect();
    }
    let mut hits: Vec<(u8, usize, &str)> = index
        .iter()
        .enumerate()
        .filter_map(|(i, (e, words))| rank(query, words).map(|r| (r, i, *e)))
        .collect();
    hits.sort_unstable();
    hits.into_iter().take(max).map(|h| h.2).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portuguese_search_covers_the_picker_without_changing_global_language() {
        assert!(EMOJIS.iter().map(|e| e.0).eq(EMOJIS_PT.iter().map(|e| e.0)));
        for (query, emoji) in [
            ("coração", "❤️"),
            ("CORACAO", "❤️"),
            ("aviao", "✈️"),
            ("cachorro", "🐶"),
            ("foguete", "🚀"),
        ] {
            assert_eq!(matching(EMOJIS_PT, query, 1), [emoji]);
        }
        assert!(matching(EMOJIS, "cachorro", 1).is_empty());
    }

    #[test]
    fn word_needs_a_trigger_at_a_word_start() {
        let w = word_at("hola @an", 8).unwrap();
        assert_eq!(
            (w.trigger, w.start, w.query.as_str()),
            (Trigger::At, 5, "an")
        );
        assert_eq!(word_at("#gen", 4).unwrap().trigger, Trigger::Hash);
        assert_eq!(word_at("hola @", 6).unwrap().query, "");
        // Inside an e-mail address or a word: nothing.
        assert!(word_at("ana@correo", 10).is_none());
        // `:` needs two letters (so «a las 10:30» stays quiet).
        assert!(word_at("hey :g", 6).is_none());
        assert_eq!(word_at("hey :gat", 8).unwrap().trigger, Trigger::Colon);
        assert!(word_at("12:30", 5).is_none());
        // Cursor before the end: only what is before the cursor counts.
        assert_eq!(word_at("@ana hola", 4).unwrap().query, "ana");
        assert!(word_at("@ana hola", 9).is_none());
        // Not a char boundary or past the end: no panic.
        assert!(word_at("@ñ", 2).is_none());
        assert_eq!(word_at("@ñ", 99).unwrap().query, "ñ");
    }

    #[test]
    fn ranking_ignores_case_and_accents() {
        assert_eq!(rank("jose", "José Luis"), Some(0));
        assert_eq!(rank("lu", "José Luis"), Some(1));
        assert_eq!(rank("ui", "José Luis"), Some(2));
        assert_eq!(rank("x", "José Luis"), None);
        assert_eq!(rank("", "nada"), Some(0));
    }

    #[test]
    fn mentions_expand_whole_words_outside_code() {
        let mut m = Mentions::default();
        m.add("@Ana", "<@1>");
        m.add("@Ana María", "<@2>");
        m.add("#general", "<#3>");
        assert_eq!(
            m.expand("hola @Ana María y @Ana, mira #general"),
            "hola <@2> y <@1>, mira <#3>"
        );
        // Part of a longer word or name: left alone.
        assert_eq!(m.expand("@Anabel y x@Ana"), "@Anabel y x@Ana");
        // In code: left alone.
        assert_eq!(m.expand("`@Ana` @Ana"), "`@Ana` <@1>");
    }

    #[test]
    fn mentions_stay_bounded() {
        let mut m = Mentions::default();
        for i in 0..(MAX_MENTIONS + 10) {
            m.add(&format!("@u{i}"), &format!("<@{i}>"));
        }
        assert_eq!(m.len(), MAX_MENTIONS);
        assert_eq!(m.expand("@u0"), "@u0");
        let last = MAX_MENTIONS + 9;
        assert_eq!(m.expand(&format!("@u{last}")), format!("<@{last}>"));
    }

    #[test]
    fn collapse_round_trips() {
        let names = |n: Named| match n {
            Named::User(1) => Some("Ana".to_owned()),
            Named::Channel(3) => Some("general".to_owned()),
            _ => None,
        };
        let mut m = Mentions::default();
        let shown = collapse(
            "<@1> <@!1> en <#3> <:gato:9> <@77> <@&5> <a:baila:8>",
            &names,
            &mut m,
        );
        assert_eq!(shown, "@Ana @Ana en #general :gato: <@77> <@&5> :baila:");
        assert_eq!(
            m.expand(&shown),
            "<@1> <@1> en <#3> <:gato:9> <@77> <@&5> <a:baila:8>"
        );
        // A lone `<` never loses text.
        assert_eq!(collapse("a < b", &names, &mut m), "a < b");
    }

    #[test]
    fn completion_replaces_the_word() {
        assert_eq!(
            complete("hola @an", 5, 8, "@Ana"),
            ("hola @Ana ".to_owned(), 10)
        );
        assert_eq!(
            complete("@an que tal", 0, 3, "@Ana"),
            ("@Ana que tal".to_owned(), 5)
        );
        assert_eq!(complete("x :ga", 2, 5, "🐱"), ("x 🐱 ".to_owned(), 7));
    }

    #[test]
    fn emoji_search() {
        assert_eq!(emoji_matches("gato", 3)[0], "😺");
        assert!(emoji_matches("corazon", 20).contains(&"❤️"));
        assert!(emoji_matches("zzzzqq", 5).is_empty());
        assert_eq!(emoji_matches("", 4).len(), 4);
    }
}
