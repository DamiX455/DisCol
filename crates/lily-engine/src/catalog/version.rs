//! Qué grabación es, por su título: la original, un directo, un remix… Solo
//! cuenta lo que va entre paréntesis, detrás de « - » o al final sin duda:
//! «Live» o «Cover Me» son nombres de canciones.

use lily_proto::Version;

use crate::text::{self, fold};

/// Un título, separado en el nombre de la canción y lo que la distingue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Title {
    /// Solo el nombre, con [`fold`]: «karma police».
    pub name: String,
    /// Sin lo que acabe entre paréntesis: «malamente» en «MALAMENTE (Cap.1:
    /// Augurio)». Si no lleva nada, igual que `name`.
    pub short: String,
    pub version: Version,
    /// «live at wembley», «tiesto remix». Vacío en la original.
    pub tag: String,
}

/// Qué dice una etiqueta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Label {
    /// Nada: «Remastered 2011», «feat. Alguien».
    Noise,
    Is(Version),
    /// Es parte del nombre: «(Forget About Me)».
    Name,
}

/// `artist` quita el «Artista - » que algunos ponen delante. `note` es la nota
/// con la que MusicBrainz distingue una grabación de otra.
pub fn read(title: &str, artist: &str, note: &str) -> Title {
    let mut title = title.trim();
    let by = fold(artist);
    if let Some((head, tail)) = split(title)
        && !by.is_empty()
        && (fold(head) == by || text::artist(head) == text::artist(artist))
        && !fold(tail).is_empty()
        // «Live - Remastered» de Live es la canción «Live».
        && label(&fold(tail)) == Label::Name
    {
        title = tail;
    }
    let mut out = Title::default();
    let mut tags = Vec::new();
    let mut hear = |words: &str| match label(words) {
        Label::Noise => true,
        Label::Is(version) => {
            if out.version == Version::Original || rank(version) < rank(out.version) {
                out.version = version;
            }
            tags.push(words.to_owned());
            true
        }
        Label::Name => false,
    };
    // Los paréntesis, estén donde estén.
    let mut name = String::new();
    // Desde dónde y hasta dónde van los que son parte del nombre.
    let mut extra = None::<(usize, usize)>;
    let mut rest = title;
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let Some(end) = rest[open..].find(close) else {
            break;
        };
        let inside = &rest[open + 1..open + end];
        name.push_str(&rest[..open]);
        let start = name.len();
        // Si todo el título va entre paréntesis, es el título.
        let alone = fold(&name).is_empty() && fold(&rest[open + end + 1..]).is_empty();
        if alone || !hear(&fold(inside)) {
            name.push(' ');
            name.push_str(inside);
            // Dos seguidos cuentan como uno.
            let before = extra.filter(|(_, end)| fold(&name[*end..start]).is_empty());
            extra = Some((before.map_or(start, |(from, _)| from), name.len()));
        }
        name.push(' ');
        rest = &rest[open + end + 1..];
    }
    name.push_str(rest);
    // «Tema - Live at Wembley - Remastered».
    while let Some((head, tail)) = split(&name) {
        if fold(head).is_empty() || !hear(&fold(tail)) {
            break;
        }
        name = head.to_owned();
    }
    let mut words = solo(fold(&name));
    let short = extra
        .filter(|(_, end)| name.get(*end..).is_some_and(|rest| fold(rest).is_empty()))
        .map(|(start, _)| solo(fold(&name[..start])));
    // Sin separar, solo lo que no puede ser otra cosa.
    if let Some((at, version)) = ending(&words) {
        let tag = words.split_off(at).trim().to_owned();
        words.truncate(words.trim_end().len());
        if out.version == Version::Original {
            out.version = version;
        }
        tags.push(tag);
    }
    // Una nota rara no cambia nada: «mono», «take 2», «with intro».
    let note = fold(note);
    if let Label::Is(version) = label(&note) {
        if out.version == Version::Original || rank(version) < rank(out.version) {
            out.version = version;
        }
        tags.push(note);
    }
    out.name = if words.is_empty() { fold(title) } else { words };
    let short = short.filter(|short| !short.is_empty());
    out.short = short.unwrap_or_else(|| out.name.clone());
    out.tag = tags.join(" ");
    // «Karaoke Hits», «Tributo a…»: lo dice quien la canta.
    if out.version == Version::Original
        && let Some(version) = singer(&by)
    {
        out.version = version;
        out.tag = by;
    }
    out
}

/// Sin quien más canta.
fn solo(mut words: String) -> String {
    for mark in [" feat ", " ft ", " featuring "] {
        if let Some(at) = words.find(mark) {
            words.truncate(at);
        }
    }
    words
}

/// Si lo que se escribe en el buscador pide una versión.
pub fn asked(query: &str) -> Option<Version> {
    let query = fold(query);
    let words: Vec<&str> = query.split(' ').collect();
    // Una sola palabra es un nombre: «live», «remix», «demo».
    if words.len() < 2 {
        return None;
    }
    if let Some((_, version)) = ending(&query) {
        return Some(version);
    }
    match label(words[words.len() - 1]) {
        Label::Is(version) => Some(version),
        _ => None,
    }
}

/// Por el último « - »: «A - B - C» → («A - B», «C»).
fn split(title: &str) -> Option<(&str, &str)> {
    [" - ", " – ", " — ", " | "]
        .iter()
        .filter_map(|mark| title.rfind(mark).map(|at| (at, mark.len())))
        .max()
        .map(|(at, len)| (&title[..at], &title[at + len..]))
}

/// Cuál manda si hay dos: un remix en directo es, sobre todo, un remix.
fn rank(version: Version) -> u8 {
    match version {
        Version::SpedUp => 0,
        Version::Slowed => 1,
        Version::Remix => 2,
        Version::Instrumental => 3,
        Version::Cover => 4,
        Version::Live => 5,
        Version::Other => 6,
        Version::Original => 7,
    }
}

fn year(word: &str) -> bool {
    word.len() == 4 && word.starts_with(['1', '2']) && word.bytes().all(|b| b.is_ascii_digit())
}

/// «1993», o «93» si va detrás de «live».
fn when(word: &str) -> bool {
    year(word) || word.len() == 2 && word.bytes().all(|b| b.is_ascii_digit())
}

/// Una etiqueta ya suelta, con [`fold`].
fn label(text: &str) -> Label {
    use Version::*;
    let words: Vec<&str> = text.split(' ').filter(|w| !w.is_empty()).collect();
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return Label::Noise;
    };
    let any = |list: &[&str]| words.iter().any(|w| list.contains(w));
    let has = |part: &str| text::contains(text, part);
    let starts = |list: &[&str]| list.contains(first);

    // Quién más canta, de dónde sale o en qué se grabó no la hace otra.
    if starts(&[
        "feat",
        "ft",
        "featuring",
        "with",
        "con",
        "prod",
        "produced",
        "producido",
    ]) {
        return Label::Noise;
    }
    if any(&[
        "nightcore",
        "sped",
        "spedup",
        "acelerada",
        "acelerado",
        "daycore",
    ]) || has("speed up")
    {
        // Lo lento también tiene su nombre.
        return Label::Is(if any(&["daycore"]) { Slowed } else { SpedUp });
    }
    if any(&["slowed", "ralentizada", "ralentizado"]) {
        return Label::Is(Slowed);
    }
    if any(&[
        "remix", "remixes", "remixed", "rmx", "bootleg", "mashup", "rework", "reworked", "refix",
        "remezcla", "flip", "vip",
    ]) {
        return Label::Is(Remix);
    }
    if any(&["instrumental", "karaoke", "instrumentals"]) || has("backing track") {
        return Label::Is(Instrumental);
    }
    if any(&[
        "cover",
        "covers",
        "tribute",
        "tributo",
        "homenaje",
        "rendition",
        "arrangement",
    ]) || has("originally performed")
        || has("in the style of")
        || has("made famous")
    {
        return Label::Is(Cover);
    }
    if live(&words) {
        return Label::Is(Live);
    }
    let rest: Vec<&str> = words.iter().copied().filter(|w| !year(w)).collect();
    // «2011 Mix», «Mono», «Stereo Version», «Radio Edit», «Original Mix»,
    // «7″ Version», «Dolby Atmos Mix».
    const SAME: [&str; 38] = [
        "radio",
        "single",
        "album",
        "original",
        "mono",
        "stereo",
        "explicit",
        "clean",
        "main",
        "official",
        "oficial",
        "lp",
        "full",
        "deluxe",
        "digital",
        "bonus",
        "track",
        "master",
        "version",
        "edit",
        "mix",
        "edition",
        "edicion",
        "video",
        "audio",
        "lyric",
        "lyrics",
        "letra",
        "visualizer",
        "hd",
        "hq",
        "4k",
        "7",
        "inch",
        "dolby",
        "atmos",
        "spatial",
        "surround",
    ];
    if words.iter().any(|w| w.starts_with("remaster")) || rest.iter().all(|w| SAME.contains(w)) {
        // «Edit» o «Version» a secas no dicen cuál: es otra.
        return if matches!(rest[..], ["edit"] | ["version"]) && rest.len() == words.len() {
            Label::Is(Other)
        } else {
            Label::Noise
        };
    }
    if starts(&["from", "de", "del"]) && words.len() > 1
        || any(&["soundtrack", "theme", "ost"])
        || rest.iter().all(|w| {
            SAME.contains(w) || matches!(*w, "music" | "with" | "con" | "the" | "and" | "y" | "in")
        })
    {
        return Label::Noise;
    }
    if any(&[
        "acoustic",
        "acustico",
        "acustica",
        "acoustique",
        "demo",
        "reprise",
        "extended",
        "rerecorded",
        "orchestral",
        "sinfonico",
        "sinfonica",
        "symphonic",
        "acapella",
        "cappella",
        "medley",
        "stripped",
        "unreleased",
        "8d",
        "reverb",
        "mixed",
        "outtake",
        "alternate",
        "alternative",
        "alternativa",
        "dub",
        "workout",
        "bpm",
    ]) || has("re recorded")
        || has("a capella")
        || matches!(*last, "version" | "edit" | "mix" | "ver")
        || *first == "en" && words.len() <= 4 && language(last)
        // «Versión pop», «Version salsa»: en español va delante.
        || *first == "version" && (2..=4).contains(&words.len()) && words[1] != "of"
    {
        // «Club Mix», «Tiësto Mix»: mezclada por otro.
        return Label::Is(
            if *last == "mix" && !any(&["extended", "acoustic", "alternate"]) {
                Remix
            } else {
                Other
            },
        );
    }
    Label::Name
}

fn language(word: &str) -> bool {
    [
        "espanol",
        "ingles",
        "english",
        "spanish",
        "castellano",
        "portugues",
        "italiano",
        "frances",
        "spanglish",
    ]
    .contains(&word)
}

/// «Live» suelto, seguido de dónde o detrás de cuándo; pero no «Live Forever».
fn live(words: &[&str]) -> bool {
    const AFTER: [&str; 36] = [
        "at",
        "from",
        "in",
        "on",
        "version",
        "session",
        "sessions",
        "acoustic",
        "recording",
        "performance",
        "edit",
        "mix",
        "medley",
        "en",
        "desde",
        "au",
        "a",
        "aus",
        "im",
        "remaster",
        "remastered",
        "bonus",
        "track",
        "studio",
        "lounge",
        "bbc",
        "mtv",
        "video",
        "audio",
        "concert",
        "tour",
        "unplugged",
        "take",
        "for",
        "with",
        "de",
    ];
    const BEFORE: [&str; 9] = [
        "recorded",
        "acoustic",
        "bbc",
        "mtv",
        "performed",
        "unplugged",
        "kexp",
        "npr",
        "version",
    ];
    if words.contains(&"unplugged") || words.contains(&"concert") && words.contains(&"in") {
        return true;
    }
    let pairs = [
        ["en", "vivo"],
        ["en", "directo"],
        ["en", "concierto"],
        ["ao", "vivo"],
        ["en", "direct"],
        ["dal", "vivo"],
    ];
    if words.windows(2).any(|w| pairs.iter().any(|p| w == p)) || matches!(words, ["directo"]) {
        return true;
    }
    if matches!(words.last(), Some(&("session" | "sessions"))) && words.len() > 1 {
        return true;
    }
    // «Live Winterland, San Francisco 10/16/74»: con su fecha.
    let number = |w: &&&str| w.len() <= 2 && w.bytes().all(|b| b.is_ascii_digit());
    let dated = words.iter().any(|w| year(w)) || words.iter().filter(number).count() > 1;
    if words[0] == "live" && dated {
        return true;
    }
    words.iter().enumerate().any(|(i, w)| {
        *w == "live"
            && (words.len() == 1
                || words
                    .get(i + 1)
                    .is_some_and(|w| when(w) || AFTER.contains(w))
                || i > 0
                    && i + 1 == words.len()
                    && (year(words[i - 1]) || BEFORE.contains(&words[i - 1])))
    })
}

/// Lo que se puede quitar del final sin separador, y desde dónde.
fn ending(words: &str) -> Option<(usize, Version)> {
    use Version::*;
    const ENDS: [(&str, Version); 21] = [
        ("slowed reverb", Slowed),
        ("slowed and reverb", Slowed),
        ("slowed", Slowed),
        ("sped up", SpedUp),
        ("speed up", SpedUp),
        ("nightcore", SpedUp),
        ("official remix", Remix),
        ("remix", Remix),
        ("rmx", Remix),
        ("bootleg", Remix),
        ("mashup", Remix),
        ("version karaoke", Instrumental),
        ("karaoke version", Instrumental),
        ("karaoke", Instrumental),
        ("instrumental", Instrumental),
        ("live version", Live),
        ("en vivo", Live),
        ("en directo", Live),
        ("en concierto", Live),
        ("ao vivo", Live),
        ("acoustic version", Other),
    ];
    let end = ENDS.into_iter().find_map(|(end, version)| {
        let head = words.strip_suffix(end)?.strip_suffix(' ')?;
        (!head.is_empty()).then_some((head.len(), version))
    });
    // «Despacito Ana Cover» y «Hello cover by Ana», pero no «Blow My Cover» ni
    // «Under the Cover».
    end.or_else(|| {
        const PART: [&str; 14] = [
            "a", "an", "the", "and", "my", "your", "his", "her", "its", "our", "under", "for",
            "from", "no",
        ];
        let by = words.find(" cover by ").filter(|at| *at > 0);
        let last = || {
            let head = words.strip_suffix(" cover")?;
            let (_, last) = head.rsplit_once(' ')?;
            (!PART.contains(&last)).then_some(head.len())
        };
        by.or_else(last).map(|at| (at, Cover))
    })
}

/// Grupos que solo hacen versiones de otros, por su nombre.
fn singer(by: &str) -> Option<Version> {
    let has = |list: &[&str]| by.split(' ').any(|w| list.contains(&w));
    if has(&["karaoke"]) || text::contains(by, "sing king") {
        return Some(Version::Instrumental);
    }
    (by.split(' ').count() > 1
        && has(&["tribute", "tributo", "covers", "cover"])
        && !by.starts_with("cover "))
    .then_some(Version::Cover)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(title: &str) -> Version {
        read(title, "Alguien", "").version
    }

    #[test]
    fn names_that_look_like_labels_are_names() {
        for title in [
            "Live",
            "Live Forever",
            "Long Live",
            "Live and Let Die",
            "Live Your Life",
            "We Live Again",
            "Cover Me",
            "Don't Judge a Book by Its Cover",
            "Blow My Cover",
            "Run for Cover",
            "Under Cover",
            "Take Cover",
            "Remix",
            "Slow Dancing in the Dark",
            "Don't You (Forget About Me)",
            "(I Can't Get No) Satisfaction",
            "Hung Up (On You)",
            "Demo Tape Days",
            "Vivo",
            "Vivir Mi Vida",
            "Mix",
            "Instrumental",
            "Version of Me",
            "I Want to Live (Long Live)",
            "Forever (Live 4 Life)",
            "Acoustic Soul",
            "Good Life",
        ] {
            assert_eq!(version(title), Version::Original, "{title}");
        }
        // Y el nombre se queda entero.
        assert_eq!(
            read("Don't You (Forget About Me)", "Simple Minds", "").name,
            "dont you forget about me"
        );
        assert_eq!(read("(Official Video)", "X", "").name, "official video");
    }

    #[test]
    fn the_same_recording_with_more_words_is_the_original() {
        for title in [
            "Karma Police",
            "Karma Police - Remastered",
            "Karma Police (Remastered 2017)",
            "Karma Police (2017 Remaster)",
            "Karma Police - 2017 Digital Remaster",
            "Karma Police (Radio Edit)",
            "Karma Police - Single Version",
            "Karma Police (Album Version)",
            "Karma Police [Official Video]",
            "Karma Police (Official Music Video)",
            "Karma Police (Original Mix)",
            "Karma Police (Mono)",
            "Karma Police (2011 Stereo Mix)",
            "Karma Police (Explicit)",
            "Karma Police (feat. Alguien)",
            "Karma Police feat. Alguien",
            "Karma Police (From \"OK Computer\")",
            "Karma Police (Bonus Track)",
            "Karma Police (7″ Version)",
            "Karma Police (Dolby Atmos Mix)",
            "Alguien - Karma Police (Audio)",
        ] {
            let read = read(title, "Alguien", "");
            assert_eq!(read.version, Version::Original, "{title}");
            assert_eq!(
                (read.name.as_str(), read.tag.as_str()),
                ("karma police", ""),
                "{title}"
            );
        }
    }

    #[test]
    fn a_title_may_go_on_in_brackets() {
        for (title, name, short) in [
            ("Creep", "creep", "creep"),
            (
                "MALAMENTE (Cap.1: Augurio)",
                "malamente cap 1 augurio",
                "malamente",
            ),
            ("Tema (Uno) [Dos]", "tema uno dos", "tema"),
            ("Tema (Uno) (Live)", "tema uno", "tema"),
            ("Tema (Uno) - Remastered 2011", "tema uno", "tema"),
            ("Tema ft. Ana (Uno)", "tema", "tema"),
            // Delante o en medio, es el nombre.
            (
                "(I Can't Get No) Satisfaction",
                "i cant get no satisfaction",
                "i cant get no satisfaction",
            ),
            ("Tema (Uno) y Más", "tema uno y mas", "tema uno y mas"),
            ("(Uno)", "uno", "uno"),
            ("Tema (Uno", "tema uno", "tema uno"),
        ] {
            let read = read(title, "Alguien", "");
            assert_eq!((&*read.name, &*read.short), (name, short), "{title}");
        }
    }

    #[test]
    fn versions_are_told_apart() {
        use Version::*;
        assert_eq!(version("Despacito Ana Luna Cover"), Cover);
        for (title, version) in [
            ("Creep (Live)", Live),
            ("Creep cover by Ana Luna", Cover),
            ("Creep (Live at Glastonbury)", Live),
            ("Creep - Live from the Basement", Live),
            ("Creep - Live 1994", Live),
            ("Creep (live ’93)", Live),
            ("Creep (Live Winterland, San Francisco, CA 10/16/74)", Live),
            ("Creep (Live February 1978)", Live),
            ("Creep (Recorded Live)", Live),
            ("Creep (En Vivo)", Live),
            ("Creep en directo", Live),
            ("Creep (MTV Unplugged)", Live),
            ("Creep (Ao Vivo)", Live),
            ("Creep (BBC Session)", Live),
            ("Creep - Live - Remastered", Live),
            ("Creep (Tiësto Remix)", Remix),
            ("Creep - Tiësto Remix", Remix),
            ("Creep remix", Remix),
            ("Creep (Club Mix)", Remix),
            ("Creep (Live Remix)", Remix),
            ("Creep (Instrumental)", Instrumental),
            ("Creep (Karaoke Version)", Instrumental),
            ("Creep (Cover)", Cover),
            ("Creep (Originally Performed by Radiohead)", Cover),
            ("Creep (Lullaby Arrangement of Radiohead)", Cover),
            ("Creep (Sped Up)", SpedUp),
            ("Creep sped up", SpedUp),
            ("Creep (Nightcore)", SpedUp),
            ("Creep (Slowed + Reverb)", Slowed),
            ("Creep slowed", Slowed),
            ("Creep (Acoustic)", Other),
            ("Creep (Acústica)", Other),
            ("Creep (Demo)", Other),
            ("Creep (Extended Mix)", Other),
            ("Creep (Alguien's Version)", Other),
            ("Creep (Versión en Español)", Other),
            ("Creep (Spanish Version)", Other),
            ("Creep (Versión Pop)", Other),
            ("Creep (Tabata Version 128 BPM)", Other),
        ] {
            let read = read(title, "Otra", "");
            assert_eq!(read.version, version, "{title}");
            assert_eq!(read.name, "creep", "{title}");
            assert!(!read.tag.is_empty(), "{title}");
        }
        // Dos remixes no son el mismo.
        assert_ne!(
            read("Creep (Tiësto Remix)", "", "").tag,
            read("Creep (Avicii Remix)", "", "").tag
        );
    }

    #[test]
    fn notes_and_singers_count_too() {
        let live = read(
            "Creep",
            "Radiohead",
            "live, 1994-05-27: The Astoria, London",
        );
        assert_eq!((live.version, live.name.as_str()), (Version::Live, "creep"));
        assert_eq!(
            read("Creep", "Radiohead", "explicit").version,
            Version::Original
        );
        assert_eq!(
            read("Creep", "Radiohead", "take 2").version,
            Version::Original
        );
        assert_eq!(
            read("Creep", "Radiohead", "acoustic").version,
            Version::Other
        );
        assert_eq!(
            read("Despacito", "Luis Fonsi", "versión pop").version,
            Version::Other
        );
        assert_eq!(
            read("Creep", "Ameritz Karaoke Band", "").version,
            Version::Instrumental
        );
        assert_eq!(read("Creep", "The Tribute Co", "").version, Version::Cover);
        assert_eq!(read("Creep", "Cover Drive", "").version, Version::Original);
        // El artista delante no es una etiqueta, ni la canción «Live» de Live.
        assert_eq!(read("Radiohead - Creep", "Radiohead", "").name, "creep");
        assert_eq!(read("Live - Remastered", "Live", "").name, "live");
    }

    #[test]
    fn a_query_may_ask_for_a_version() {
        assert_eq!(asked("despacito remix"), Some(Version::Remix));
        assert_eq!(asked("creep en vivo"), Some(Version::Live));
        assert_eq!(asked("creep live"), Some(Version::Live));
        assert_eq!(asked("creep karaoke"), Some(Version::Instrumental));
        assert_eq!(asked("creep acustica"), Some(Version::Other));
        for query in ["live", "remix", "creep", "cover me", "long way home", ""] {
            assert_eq!(asked(query), None, "{query}");
        }
    }
}
