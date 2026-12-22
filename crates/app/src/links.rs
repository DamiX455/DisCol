//! A dónde lleva de verdad un enlace: si el dominio es conocido, si imita a
//! uno conocido o si su texto dice otro. Solo lógica: la dirección se lee
//! como la leerá el navegador (`url`, la de `reqwest`).

use reqwest::Url;

/// Descarta parámetros de seguimiento antes de consultar oEmbed o reproducir.
pub fn spotify_track(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.host_str()? != "open.spotify.com"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    let path = if let Some(localized) = path.strip_prefix("/intl-") {
        let (lang, rest) = localized.split_once('/')?;
        if lang.len() != 2 || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        rest
    } else {
        path.strip_prefix('/')?
    };
    let id = path.strip_prefix("track/")?;
    (id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| id.to_owned())
}

/// Solo se ofrece la invitación para el enlace exacto del mensaje.
pub fn listening_at(message: &str, url: &str, now: u64) -> Option<i32> {
    let (at, sent) = message
        .trim()
        .strip_prefix(url)?
        .strip_prefix(" [DiscolFy ")?
        .strip_suffix(']')?
        .split_once(' ')?;
    let at = at.parse::<u64>().ok()?;
    let sent = sent.parse::<u64>().ok()?;
    let elapsed = now.saturating_sub(sent);
    if sent.saturating_sub(now) > 5000 || elapsed > 120_000 || at > 86_400_000 {
        return None;
    }
    Some((at + elapsed) as i32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Se parece a una web conocida.
    Lookalike,
    /// Mezcla alfabetos para que unas letras pasen por otras.
    Alphabets,
    /// El texto del enlace nombra otra dirección.
    Label,
    /// Un número en vez de un nombre.
    Address,
    /// `https://discord.com@otro.com`.
    User,
}

impl Reason {
    pub fn text(self) -> &'static str {
        match self {
            Reason::Lookalike => {
                t!(
                    "Usa el nombre de una web conocida, o uno parecido, pero no es esa. Suele ser una trampa para robar cuentas."
                )
            }
            Reason::Alphabets => {
                t!("Mezcla letras de varios alfabetos para parecer otra dirección.")
            }
            Reason::Label => t!("El texto del enlace dice una dirección y lleva a otra."),
            Reason::Address => t!("Lleva a una dirección numérica, sin nombre."),
            Reason::User => {
                t!("Lo que hay delante de la @ no es la web: solo está para confundir.")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Se abre sin preguntar.
    Trusted,
    Unknown,
    Suspicious(Reason),
}

/// Webs conocidas, con sus subdominios.
const KNOWN: [&str; 42] = [
    "discord.com",
    "discord.gg",
    "discord.media",
    "discord.new",
    "discordapp.com",
    "discordapp.net",
    "discord.gift",
    "dis.gd",
    "discord.js.org",
    "discordjs.guide",
    "discordstatus.com",
    "youtube.com",
    "youtu.be",
    "google.com",
    "github.com",
    "wikipedia.org",
    "twitch.tv",
    "twitter.com",
    "x.com",
    "reddit.com",
    "instagram.com",
    "tiktok.com",
    "facebook.com",
    "whatsapp.com",
    "telegram.org",
    "spotify.com",
    "steampowered.com",
    "steamcommunity.com",
    "roblox.com",
    "minecraft.net",
    "microsoft.com",
    "apple.com",
    "amazon.com",
    "amazon.es",
    "netflix.com",
    "paypal.com",
    "mozilla.org",
    "linkedin.com",
    "stackoverflow.com",
    "tenor.com",
    "giphy.com",
    "imgur.com",
];
/// Dentro de una conocida, páginas que hace cualquiera.
const NOT_KNOWN: [&str; 2] = ["sites.google.com", "docs.google.com"];
/// Dos nombres de la misma web.
const ALIASES: [[&str; 2]; 5] = [
    ["youtu.be", "youtube.com"],
    ["discord.gg", "discord.com"],
    ["discordapp.com", "discord.com"],
    ["x.com", "twitter.com"],
    ["discordapp.net", "discord.com"],
];
/// Las que más se imitan. `true`: también cuenta si va dentro de otra
/// palabra («discord-nitro»).
const BRANDS: [(&str, bool); 13] = [
    ("discord", true),
    ("discordapp", true),
    ("steamcommunity", true),
    ("steampowered", true),
    ("paypal", true),
    ("roblox", true),
    ("youtube", false),
    ("google", false),
    ("instagram", false),
    ("microsoft", false),
    ("whatsapp", false),
    ("spotify", false),
    ("twitch", false),
];
/// Finales que delatan una dirección dentro del texto («nota.txt» no lo es).
const ENDINGS: [&str; 34] = [
    "com", "net", "org", "gg", "io", "co", "es", "me", "tv", "app", "dev", "xyz", "info", "gift",
    "gifts", "br", "mx", "ar", "pt", "cl", "pe", "uk", "us", "eu", "link", "ru", "be", "site",
    "online", "shop", "store", "top", "club", "ws",
];

/// El servidor al que iría el navegador, en ASCII y sin «www.».
pub fn host(url: &str) -> Option<String> {
    let h = Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    let h = h.trim_end_matches('.');
    Some(h.strip_prefix("www.").unwrap_or(h).to_owned())
}

/// El servidor como se lee, si está en otro alfabeto; si no, "".
pub fn readable(host: &str) -> String {
    let r = unicode(host);
    if r == host { String::new() } else { r }
}

/// `host` es `domain` o está dentro de él.
fn under(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

fn known(host: &str) -> bool {
    (KNOWN.iter().any(|d| under(host, d)) || google(host))
        && !NOT_KNOWN.iter().any(|d| under(host, d))
}

/// «google.es», «google.com.br»: la de cada país es suya.
fn google(host: &str) -> bool {
    let parts: Vec<&str> = host.rsplit('.').collect();
    let country = parts[0].len() == 2;
    match parts.as_slice() {
        [_, "google", ..] => country,
        [_, "com" | "co", "google", ..] => country,
        _ => false,
    }
}

/// `label`: el texto con el que se ve el enlace ("" si es la dirección).
/// `trusted`: dominios en los que confía el usuario.
pub fn check(url: &str, label: &str, trusted: &[String]) -> Verdict {
    let (Ok(parsed), Some(host)) = (Url::parse(url), host(url)) else {
        return Verdict::Unknown;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Verdict::Suspicious(Reason::User);
    }
    if label.split_whitespace().any(|w| says_other(w, &host)) {
        return Verdict::Suspicious(Reason::Label);
    }
    if known(&host) || trusted.iter().any(|d| under(&host, d)) {
        return Verdict::Trusted;
    }
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if host.starts_with('[') || digits(&host) {
        return Verdict::Suspicious(Reason::Address);
    }
    let shown = unicode(&host);
    if !NOT_KNOWN.iter().any(|d| under(&host, d)) && lookalike(&shown) {
        return Verdict::Suspicious(Reason::Lookalike);
    }
    if shown.split('.').any(mixed) {
        return Verdict::Suspicious(Reason::Alphabets);
    }
    Verdict::Unknown
}

/// Una palabra del texto que nombra una dirección distinta de `host`.
fn says_other(word: &str, real: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '/');
    // Un correo no es una dirección.
    if word.contains('@') {
        return false;
    }
    let lower = word.to_lowercase();
    let with_scheme = lower.starts_with("http://") || lower.starts_with("https://");
    let said = if with_scheme {
        host(word)
    } else {
        host(&format!("https://{word}"))
    };
    let Some(said) = said else { return false };
    let Some((name, ending)) = said.rsplit_once('.') else {
        return false;
    };
    if name.is_empty() || !(with_scheme || ENDINGS.contains(&ending)) {
        return false;
    }
    let same = |a: &str, b: &str| under(a, b) || under(b, a);
    !same(&said, real)
        && !ALIASES.iter().any(|[a, b]| {
            (under(&said, a) && under(real, b)) || (under(&said, b) && under(real, a))
        })
}

// ------------------------------------------------------------- imitaciones

/// Letras de otros alfabetos que se ven como las latinas.
const TWINS: [(&str, char); 24] = [
    ("аαàáâãäåāą", 'a'),
    ("вβ", 'b'),
    ("сϲçćč", 'c'),
    ("ԁďđ", 'd'),
    ("еёεèéêëēęě", 'e'),
    ("ғ", 'f'),
    ("ɡğĝġ", 'g'),
    ("һн", 'h'),
    ("іїιìíîïıįī", 'i'),
    ("јʝ", 'j'),
    ("кκķ", 'k'),
    ("ӏłļľĺ", 'l'),
    ("мṃ", 'm'),
    ("пηñńņňո", 'n'),
    ("оοσòóôõöøōօ", 'o'),
    ("рρ", 'p'),
    ("гŕřŗ", 'r'),
    ("ѕśšşș", 's'),
    ("тτťţț", 't'),
    ("υùúûüūůս", 'u'),
    ("νѵ", 'v'),
    ("ԝω", 'w'),
    ("хχ", 'x'),
    ("уүγýÿ", 'y'),
];

/// Cómo se ve una palabra de un vistazo.
fn skeleton(s: &str) -> String {
    let flat: String = s
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .map(|c| match c {
            '0' => 'o',
            '1' | 'i' | '!' | '|' => 'l',
            '3' => 'e',
            '4' => 'a',
            '5' => 's',
            '7' => 't',
            c if c.is_ascii() => c,
            c => match TWINS.iter().find(|(t, _)| t.contains(c)) {
                Some((_, 'i')) => 'l',
                Some((_, l)) => *l,
                None => c,
            },
        })
        .collect();
    flat.replace("rn", "m")
        .replace("vv", "w")
        .replace("cl", "d")
}

/// Cambios (poner, quitar, cambiar o cruzar dos letras) de una a otra.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut before = vec![0; b.len() + 1];
    let mut last: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut row = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let same = usize::from(a[i - 1] != b[j - 1]);
            row[j] = (last[j] + 1).min(row[j - 1] + 1).min(last[j - 1] + same);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        before = std::mem::replace(&mut last, row);
    }
    last[b.len()]
}

/// `shown` (ya se sabe que no es de las conocidas) usa el nombre de una.
fn lookalike(shown: &str) -> bool {
    let parts: Vec<&str> = shown.split('.').collect();
    let names = &parts[..parts.len().saturating_sub(1).max(1)];
    names.iter().any(|name| {
        let seen = skeleton(name);
        if seen.chars().count() < 4 {
            return false;
        }
        BRANDS.iter().any(|&(brand, inside)| {
            let brand = skeleton(brand);
            let slack = if brand.len() >= 10 { 2 } else { 1 };
            (inside && seen.contains(&brand))
                // Una errata en la primera letra se ve: «switch» no es «twitch».
                || (seen.chars().next() == brand.chars().next()
                    && distance(&seen, &brand) <= slack)
                // «google-login»: la marca como palabra suelta.
                || name.split('-').any(|w| skeleton(w) == brand)
        })
    })
}

/// Una misma palabra con letras latinas y de otro alfabeto parecido.
fn mixed(label: &str) -> bool {
    let latin = label.chars().any(|c| c.is_ascii_alphabetic());
    let other = label
        .chars()
        .any(|c| matches!(c, '\u{370}'..='\u{58f}') && c.is_alphabetic());
    latin && other
}

/// `xn--…` como se lee; lo que no se entiende queda igual.
fn unicode(host: &str) -> String {
    let part = |p: &str| {
        p.strip_prefix("xn--")
            .and_then(punycode)
            .unwrap_or_else(|| p.to_owned())
    };
    host.split('.').map(part).collect::<Vec<_>>().join(".")
}

/// RFC 3492.
fn punycode(s: &str) -> Option<String> {
    let (plain, rest) = s.rsplit_once('-').unwrap_or(("", s));
    let mut out: Vec<char> = plain.chars().collect();
    let (mut n, mut i, mut bias) = (128u32, 0u32, 72u32);
    let mut digits = rest.bytes().peekable();
    let mut first = true;
    while digits.peek().is_some() {
        let (from, mut w, mut k) = (i, 1u32, 36u32);
        loop {
            let d = match digits.next()? {
                b @ b'a'..=b'z' => b - b'a',
                b @ b'0'..=b'9' => b - b'0' + 26,
                _ => return None,
            };
            i = i.checked_add(u32::from(d).checked_mul(w)?)?;
            let t = k.saturating_sub(bias).clamp(1, 26);
            if u32::from(d) < t {
                break;
            }
            w = w.checked_mul(36 - t)?;
            k += 36;
        }
        let len = u32::try_from(out.len()).ok()? + 1;
        let mut delta = (i - from) / if first { 700 } else { 2 };
        first = false;
        delta += delta / len;
        k = 0;
        while delta > 455 {
            delta /= 35;
            k += 36;
        }
        bias = k + 36 * delta / (delta + 38);
        n = n.checked_add(i / len)?;
        i %= len;
        out.insert(i as usize, char::from_u32(n)?);
        i += 1;
    }
    Some(out.into_iter().collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn spotify_links_are_canonical() {
        let id = "6rqhFgbbKwnb9MLmUQDhG6";
        for prefix in ["", "intl-es/"] {
            let raw = format!("https://open.spotify.com/{prefix}track/{id}?si=abc");
            assert_eq!(super::spotify_track(&raw).as_deref(), Some(id));
        }
        for invalid in [
            "http://open.spotify.com/track/",
            "https://open.spotify.com.ejemplo.org/track/",
            "https://a@open.spotify.com/track/",
            "https://open.spotify.com:8443/track/",
            "https://open.spotify.com/album/",
            "https://open.spotify.com/track/x",
        ] {
            assert_eq!(super::spotify_track(&format!("{invalid}{id}")), None);
        }
    }

    #[test]
    fn listening_compensates_delay_only_for_recent_matching_messages() {
        let msg = "url [DiscolFy 2000 300000]";
        assert_eq!(super::listening_at(msg, "url", 303500), Some(5500));
        assert_eq!(super::listening_at(msg, "url", 299999), Some(2000));
        assert_eq!(super::listening_at(msg, "otro", 303500), None);
        assert_eq!(super::listening_at(msg, "url", 420001), None);
        assert_eq!(super::listening_at(msg, "url", 200000), None);
        assert_eq!(
            super::listening_at("url [DiscolFy 18446744073709551615 300000]", "url", 300001),
            None
        );
    }
    use super::*;

    fn go(url: &str) -> Verdict {
        check(url, "", &[])
    }

    #[test]
    fn the_host_is_the_one_the_browser_uses() {
        for (url, want) in [
            ("https://Discord.com/app", "discord.com"),
            ("https://www.ejemplo.org:8080/a?b#c", "ejemplo.org"),
            ("https://discord.com@malo.example/x", "malo.example"),
            ("https://malo.example?discord.com", "malo.example"),
            ("https://malo.example./", "malo.example"),
            ("https:///malo.example/x", "malo.example"),
            ("https://malo%2Eexample/", "malo.example"),
            ("https://0x7f.1/", "127.0.0.1"),
            ("https://discоrd.com/", "xn--discrd-zqf.com"),
        ] {
            assert_eq!(host(url).as_deref(), Some(want), "{url}");
        }
        assert_eq!(host("https://"), None);
    }

    #[test]
    fn known_trusted_and_unknown() {
        for url in [
            "https://discord.com/channels/1/2",
            "https://cdn.discordapp.com/a.png",
            "https://es.wikipedia.org/wiki/Gato",
            "https://youtu.be/abc",
            "https://gist.github.com/x",
            "https://www.google.es/",
            "https://maps.google.com.br/",
        ] {
            assert_eq!(go(url), Verdict::Trusted, "{url}");
        }
        for url in [
            "https://ejemplo.org/",
            "https://tienda.ejemplo.es/oferta",
            "https://sites.google.com/view/x",
            "https://xn--espaa-rta.example/",
            "https://switch.example/",
            "https://google.example/".replace("google", "goma").as_str(),
        ] {
            assert_eq!(go(url), Verdict::Unknown, "{url}");
        }
        let mine = ["ejemplo.org".to_owned()];
        assert_eq!(check("https://a.ejemplo.org/", "", &mine), Verdict::Trusted);
        assert_eq!(
            check("https://maloejemplo.org/", "", &mine),
            Verdict::Unknown
        );
        assert_eq!(
            check("https://ejemplo.org.malo.example/", "", &mine),
            Verdict::Unknown
        );
    }

    #[test]
    fn imitations_are_told() {
        for url in [
            "https://dlscord.com/nitro",
            "https://disc0rd.gift/",
            "https://discrod.com/",
            "https://discord.com.malo.example/",
            "https://discord-nitro.example/",
            "https://free.dіscord.example/",
            "https://steamcomrnunity.com/trade",
            "https://steamcommunlty.com/",
            "https://steancomunity.com/",
            "https://store.steampowered.malo.example/",
            "https://goog1e.com/",
            "https://google-login.example/",
            "https://google.com.malo.example/",
            "https://paypaI.com/",
            "https://discord.gifts/",
        ] {
            assert_eq!(go(url), Verdict::Suspicious(Reason::Lookalike), "{url}");
        }
        for url in ["https://10.0.0.1/", "https://2130706433/", "https://[::1]/"] {
            assert_eq!(go(url), Verdict::Suspicious(Reason::Address), "{url}");
        }
        assert_eq!(
            go("https://discord.com@malo.example/"),
            Verdict::Suspicious(Reason::User)
        );
        // «tiendа», con la última en cirílico.
        assert_eq!(
            go("https://tiend\u{430}.example/"),
            Verdict::Suspicious(Reason::Alphabets)
        );
    }

    #[test]
    fn the_label_cannot_name_another_site() {
        let with = |url: &str, label: &str| check(url, label, &["ejemplo.org".to_owned()]);
        let other = Verdict::Suspicious(Reason::Label);
        assert_eq!(
            with("https://malo.example/", "https://discord.com/app"),
            other
        );
        assert_eq!(with("https://ejemplo.org/", "discord.gg/abc"), other);
        assert_eq!(with("https://ejemplo.org/", "entra en «steam.com»"), other);
        for (url, label) in [
            ("https://ejemplo.org/a", "ejemplo.org"),
            ("https://ejemplo.org/a", "www.ejemplo.org/b"),
            ("https://a.ejemplo.org/", "ejemplo.org"),
            ("https://youtu.be/x", "youtube.com/watch?v=x"),
            ("https://discord.com/invite/x", "discord.gg/x"),
            ("https://ejemplo.org/a", "notas.txt y main.rs"),
            ("https://ejemplo.org/a", "Ver la web."),
            ("https://ejemplo.org/a", "v1.2 y 3.5"),
            ("https://ejemplo.org/a", "yo@correo.com"),
        ] {
            assert_eq!(with(url, label), Verdict::Trusted, "{label}");
        }
    }

    #[test]
    fn punycode_is_read() {
        assert_eq!(unicode("xn--espaa-rta.com"), "españa.com");
        assert_eq!(unicode("xn--mnchen-3ya.de"), "münchen.de");
        assert_eq!(unicode("xn--wgv71a119e.jp"), "日本語.jp");
        assert_eq!(unicode("xn--!.com"), "xn--!.com");
        assert_eq!(readable("ejemplo.org"), "");
        assert_eq!(readable("xn--espaa-rta.com"), "españa.com");
    }

    #[test]
    fn distances() {
        assert_eq!(distance("gato", "gato"), 0);
        assert_eq!(distance("gato", "gaot"), 1);
        assert_eq!(distance("gato", "pato"), 1);
        assert_eq!(distance("", "gato"), 4);
    }
}
