//! Comparar títulos y artistas escritos de mil maneras.

/// Minúsculas, sin acentos ni signos, con un solo espacio entre palabras.
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        let plain = base(c);
        // «don't» y «dont» son lo mismo.
        if matches!(c, '\'' | '’' | '‘' | '`' | '´') || ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        if plain.is_empty() && !c.is_alphanumeric() {
            gap = !out.is_empty();
            continue;
        }
        if std::mem::take(&mut gap) {
            out.push(' ');
        }
        if plain.is_empty() {
            out.push(c)
        } else {
            out.push_str(plain)
        }
    }
    out
}

/// La letra sin acento, para las latinas; vacío si no cambia.
fn base(c: char) -> &'static str {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' | 'ǎ' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ð' | 'ď' | 'đ' => "d",
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'œ' => "oe",
        'ŕ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ț' => "t",
        'þ' => "th",
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ý' | 'ÿ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        _ => "",
    }
}

/// «Tema (Official Video) [4K] ft. Alguien» → «tema». Lo que cambia la
/// canción («Remix», «Live») se queda.
pub fn title(text: &str) -> String {
    const NOISE: [&str; 20] = [
        "official",
        "oficial",
        "video",
        "lyric",
        "lyrics",
        "letra",
        "audio",
        "visualizer",
        "hd",
        "hq",
        "4k",
        "remaster",
        "remastered",
        "remasterizado",
        "explicit",
        "feat",
        "ft",
        "featuring",
        "with",
        "con",
    ];
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let Some(end) = rest[open..].find(close) else {
            break;
        };
        out.push_str(&rest[..open]);
        let inside = fold(&rest[open + 1..open + end]);
        if !inside.split(' ').any(|w| NOISE.contains(&w)) {
            out.push(' ');
            out.push_str(&inside);
        }
        out.push(' ');
        rest = &rest[open + end + 1..];
    }
    out.push_str(rest);
    // «Hey Jude - Remastered 2015», «Tema feat. Alguien».
    if let Some((head, tail)) = out.split_once(" - ")
        && !head.trim().is_empty()
        && fold(tail).split(' ').any(|w| w.starts_with("remaster"))
    {
        out = head.to_owned();
    }
    let folded = fold(&out);
    let cut = [" feat ", " ft ", " featuring "]
        .iter()
        .filter_map(|w| folded.find(w))
        .min();
    let short = cut.map_or(folded.as_str(), |i| &folded[..i]).to_owned();
    if short.is_empty() { fold(text) } else { short }
}

/// Lo que separa a varios artistas.
const MARKS: [&str; 10] = [
    ",", ";", " & ", " feat", " ft.", " ft ", " x ", " y ", " and ", " with ",
];

/// Si `by`, que ya pasó por [`artist`], es uno de «Ana, Luis & Eva».
pub fn sings(text: &str, by: &str) -> bool {
    let list = MARKS
        .iter()
        .fold(text.replace(" featuring ", ";"), |t, mark| {
            t.replace(mark, ";")
        });
    artist(text) == by || list.split(';').any(|one| artist(one) == by)
}

/// El primero de «Ana, Luis & Eva».
pub fn artist(text: &str) -> String {
    let mut first = text;
    for mark in MARKS {
        if let Some((head, _)) = first.split_once(mark)
            && !head.trim().is_empty()
        {
            first = head;
        }
    }
    let folded = fold(first);
    folded.strip_prefix("the ").unwrap_or(&folded).to_owned()
}

/// Versiones que son otra canción aunque se llamen igual.
fn flavor(title: &str) -> Vec<&'static str> {
    const FLAVORS: [&str; 14] = [
        "remix",
        "live",
        "acoustic",
        "cover",
        "karaoke",
        "instrumental",
        "slowed",
        "sped",
        "nightcore",
        "mashup",
        "bootleg",
        "edit",
        "demo",
        "reverb",
    ];
    let folded = fold(title);
    FLAVORS
        .into_iter()
        .filter(|f| folded.split(' ').any(|w| w == *f))
        .collect()
}

/// De 0 a 1, cuánto se parece una canción encontrada a la que se buscaba.
/// Por debajo de 0,7 no es la misma.
pub fn likeness(want: (&str, &str, u64), got: (&str, &str, u64)) -> f32 {
    let (want_title, got_title) = (title(want.0), title(got.0));
    if want_title.is_empty() || got_title.is_empty() || flavor(want.0) != flavor(got.0) {
        return 0.;
    }
    let (want_artist, got_artist) = (artist(want.1), artist(got.1));
    let whole = fold(&format!("{} {}", got.0, got.1));
    // A veces quien la sube pone «Artista - Título» en el título.
    let by = if want_artist.is_empty() {
        0.6
    } else if want_artist == got_artist {
        1.
    } else if contains(&whole, &want_artist) {
        0.85
    } else {
        0.
    };
    if by == 0. {
        return 0.;
    }
    let trimmed = got_title
        .strip_prefix(&want_artist)
        .map_or(got_title.as_str(), str::trim_start);
    let same = if want_title == got_title || want_title == trimmed {
        1.
    } else {
        let (a, b) = (words(&want_title), words(trimmed));
        let both = a.iter().filter(|w| b.contains(w)).count() as f32;
        both * 2. / (a.len() + b.len()) as f32
    };
    let far = if want.2 > 0 && got.2 > 0 {
        want.2.abs_diff(got.2)
    } else {
        0
    };
    let time = match far {
        0..=4_000 => 1.,
        4_001..=12_000 => 0.9,
        12_001..=30_000 => 0.75,
        _ => 0.4,
    };
    same * by * time
}

fn words(text: &str) -> Vec<&str> {
    text.split(' ').filter(|w| !w.is_empty()).collect()
}

/// Si `text` contiene `part` como palabras enteras. Ambos ya con [`fold`].
pub fn contains(text: &str, part: &str) -> bool {
    !part.is_empty() && format!(" {text} ").contains(&format!(" {part} "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding() {
        assert_eq!(fold("  ¡Canción—Ñandú!  Ça "), "cancion nandu ca");
        assert_eq!(fold("Don’t Stop"), "dont stop");
        assert_eq!(fold("cafe\u{301}"), "cafe");
        assert_eq!(fold("夜に駆ける"), "夜に駆ける");
        assert_eq!(fold("Straße"), "strasse");
        assert_eq!(fold("!!!"), "");
    }

    #[test]
    fn titles_lose_only_the_noise() {
        assert_eq!(title("Tema (Official Video) [4K]"), "tema");
        assert_eq!(title("Hey Jude (Remastered 2015)"), "hey jude");
        assert_eq!(title("Hey Jude - Remastered 2015"), "hey jude");
        assert_eq!(title("Tema feat. Alguien"), "tema");
        assert_eq!(title("Tema (Live at Wembley)"), "tema live at wembley");
        assert_eq!(title("(Official Video)"), "official video");
        assert_eq!(title("Sin cerrar (oops"), "sin cerrar oops");
        assert_eq!(artist("The Beatles"), "beatles");
        assert_eq!(artist("Ana, Luis & Eva"), "ana");
        let song = "Luis Fonsi feat. Daddy Yankee & The Beatles";
        assert!(sings(song, "luis fonsi") && sings(song, "daddy yankee") && sings(song, "beatles"));
        assert!(!sings("Queen Latifah", "queen") && sings("Queen & David Bowie", "queen"));
    }

    #[test]
    fn the_same_song_and_the_ones_that_are_not() {
        let want = ("Midnight City", "M83", 243_000);
        assert!(likeness(want, ("Midnight City", "M83", 244_000)) > 0.95);
        assert!(
            likeness(
                want,
                ("M83 - Midnight City (Official Audio)", "canal", 243_500)
            ) > 0.8
        );
        assert!(likeness(want, ("Midnight City", "Otra persona", 243_000)) < 0.7);
        assert!(likeness(want, ("Midnight City (Remix)", "M83", 243_000)) < 0.7);
        assert!(likeness(want, ("City", "M83", 243_000)) < 0.7);
        assert!(likeness(want, ("Midnight City", "M83", 600_000)) < 0.7);
        assert!(likeness(("", "", 0), ("", "", 0)) < 0.7);
    }
}
