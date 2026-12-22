//! Modo streamer: encuentra en un texto lo que no debe verse en pantalla
//! (correos, teléfonos, tokens y enlaces de invitación). Puro y sin estado.
//!
//! Ante la duda se tapa: lo tapado se puede revelar con un clic, lo
//! enseñado en directo no se puede recoger. Aun así se descartan fechas,
//! IDs de Discord, importes con puntos e IPs, que no son teléfonos.

use std::borrow::Cow;
use std::ops::Range;

/// Sustituto de un dato oculto donde no se puede revelar (una línea).
pub const HIDDEN: &str = "••••••";

/// Dominios de invitación: lo que sigue a estos prefijos es el código.
const INVITES: [&str; 9] = [
    "discord.gg/",
    "discord.gg/invite/",
    "discord.com/invite/",
    "discordapp.com/invite/",
    "dsc.gg/",
    "discord.me/",
    "chat.whatsapp.com/",
    "t.me/+",
    "t.me/joinchat/",
];

/// Prefijos de claves conocidas (Discord, OpenAI, GitHub, GitLab, Slack…).
const KEYS: [&str; 11] = [
    "mfa.",
    "sk-",
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "AKIA",
];

/// Los trozos de `text` que hay que tapar: ordenados y sin solaparse.
pub fn secrets(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain(Some((text.len(), ' '))) {
        let cut = c.is_whitespace() || "<>\"'`,;()[]{}|«»".contains(c);
        match (start, cut) {
            (None, false) => start = Some(i),
            (Some(s), true) => {
                word(text, s..i, &mut out);
                start = None;
            }
            _ => {}
        }
    }
    phones(text, &mut out);
    out.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(out.len());
    for r in out {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// `text` con cada dato privado sustituido por [`HIDDEN`].
pub fn mask(text: &str) -> Cow<'_, str> {
    let found = secrets(text);
    if found.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for r in found {
        out.push_str(&text[at..r.start]);
        out.push_str(HIDDEN);
        at = r.end;
    }
    out.push_str(&text[at..]);
    Cow::Owned(out)
}

/// Busca en una palabra (sin espacios ni comillas) de `text`.
fn word(text: &str, w: Range<usize>, out: &mut Vec<Range<usize>>) {
    let s = &text[w.clone()];
    if let Some(r) = invite(s) {
        out.push(w.start + r.start..w.start + r.end);
    }
    // Las etiquetas antiguas también pueden llegar como un tramo «#1234».
    for (i, _) in s.match_indices('#') {
        let rest = &s.as_bytes()[i + 1..];
        if rest.len() >= 4
            && rest[..4].iter().all(u8::is_ascii_digit)
            && !rest.get(4).is_some_and(u8::is_ascii_digit)
        {
            out.push(w.start + i..w.start + i + 5);
        }
    }
    emails(s, w.start, out);
    tokens(s, w.start, out);
}

fn invite(s: &str) -> Option<Range<usize>> {
    // `to_ascii_lowercase` no cambia las posiciones.
    let low = s.to_ascii_lowercase();
    let (at, len) = INVITES
        .iter()
        .filter_map(|p| low.find(p).map(|i| (i, p.len())))
        .min_by_key(|&(i, len)| (i, usize::MAX - len))?;
    let code = s[at + len..].trim_end_matches(['.', '!', '?', ':', '*', '_', '~', '…']);
    if !code.starts_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    let start = low[..at].rfind("http").unwrap_or(at);
    Some(start..at + len + code.len())
}

fn is_local(c: char) -> bool {
    c.is_alphanumeric() || "._%+-".contains(c)
}

fn emails(s: &str, base: usize, out: &mut Vec<Range<usize>>) {
    for (at, _) in s.match_indices('@') {
        let local = s[..at].trim_end_matches(is_local).len();
        let rest = &s[at + 1..];
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '.' || c == '-'))
            .unwrap_or(rest.len());
        let domain = rest[..end].trim_end_matches(['.', '-']);
        let Some((host, tld)) = domain.rsplit_once('.') else {
            continue;
        };
        let good = local < at
            && !host.split('.').any(str::is_empty)
            && tld.chars().count() >= 2
            && tld.chars().all(char::is_alphabetic);
        if good {
            out.push(base + local..base + at + 1 + domain.len());
        }
    }
}

fn is_token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn tokens(s: &str, base: usize, out: &mut Vec<Range<usize>>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !is_token(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && (is_token(b[i]) || b[i] == b'.') {
            i += 1;
        }
        let run = s[start..i].trim_end_matches('.');
        if token_like(run) {
            out.push(base + start..base + start + run.len());
        }
    }
}

/// Token de Discord o JWT (tres partes con puntos), clave con prefijo
/// conocido o una parte larga que mezcla mayúsculas, minúsculas y cifras
/// (tokens de webhook, claves de API).
fn token_like(run: &str) -> bool {
    let parts: Vec<&str> = run.split('.').collect();
    if let [a, b, c] = parts[..]
        && a.len() >= 17
        && b.len() >= 5
        && c.len() >= 20
    {
        return true;
    }
    if run.len() >= 20 && KEYS.iter().any(|k| run.starts_with(k)) {
        return true;
    }
    parts.iter().any(|p| {
        p.len() >= 32
            && p.bytes().any(|b| b.is_ascii_lowercase())
            && p.bytes().any(|b| b.is_ascii_uppercase())
            && p.bytes().any(|b| b.is_ascii_digit())
    })
}

// ------------------------------------------------------------- teléfonos

/// Un grupo de cifras: su sitio y si solo un punto lo separa del anterior.
struct Group {
    at: Range<usize>,
    dot: bool,
}

/// Bytes de separadores que puede haber dentro de un teléfono.
fn separator(s: &str) -> usize {
    s.chars()
        .take(3)
        .take_while(|c| {
            matches!(
                c,
                ' ' | '-' | '.' | '(' | ')' | '\u{a0}' | '\u{202f}' | '\u{2011}'
            )
        })
        .map(char::len_utf8)
        .sum()
}

fn digits(s: &str) -> usize {
    s.bytes().take_while(u8::is_ascii_digit).count()
}

fn phones(text: &str, out: &mut Vec<Range<usize>>) {
    let glued = |c: char| c.is_alphanumeric() || c == '_';
    let mut i = 0;
    let mut before = ' ';
    while let Some(c) = text[i..].chars().next() {
        let sign = i;
        let plus = c == '+';
        let first = if plus {
            i + 1 + separator(&text[i + 1..])
        } else {
            i
        };
        if digits(&text[first..]) == 0 {
            before = c;
            i += c.len_utf8();
            continue;
        }
        let mut groups = Vec::new();
        let (mut at, mut dot) = (first, false);
        loop {
            let end = at + digits(&text[at..]);
            groups.push(Group { at: at..end, dot });
            let next = end + separator(&text[end..]);
            if next == end || digits(&text[next..]) == 0 {
                i = end;
                break;
            }
            dot = &text[end..next] == ".";
            at = next;
        }
        // «abc123…» y «…123abc» son parte de una palabra, no un teléfono.
        if !plus && glued(before) {
            groups.remove(0);
        }
        if text[i..].starts_with(glued) {
            groups.pop();
        }
        before = '0';
        let mut g = 0;
        while g < groups.len() {
            if date(text, &groups[g..]) {
                g += 3;
                continue;
            }
            let signed = plus && groups[g].at.start == first;
            // Lo que sigue a un punto es un decimal, un importe o una IP.
            let last = (g + 1..=groups.len())
                .rev()
                .filter(|_| !groups[g].dot)
                .find(|&h| {
                    // «192.168.100» no es un teléfono si detrás sigue «.101».
                    let cut = groups.get(h).is_some_and(|x| x.dot);
                    !cut && phone(text, &groups[g..h], signed)
                });
            match last {
                Some(h) => {
                    let start = if signed { sign } else { groups[g].at.start };
                    out.push(start..groups[h - 1].at.end);
                    g = h;
                }
                None => g += 1,
            }
        }
    }
}

fn year(s: &str) -> bool {
    s.len() == 4 && (s.starts_with("19") || s.starts_with("20"))
}

/// «2026-12-18» o «18.12.2026» al principio de `g`.
fn date(text: &str, g: &[Group]) -> bool {
    let [a, b, c, ..] = g else {
        return false;
    };
    let (a, b, c) = (
        &text[a.at.clone()],
        &text[b.at.clone()],
        &text[c.at.clone()],
    );
    b.len() <= 2 && (year(a) && c.len() <= 2 || a.len() <= 2 && year(c))
}

fn phone(text: &str, g: &[Group], signed: bool) -> bool {
    let len = |x: &Group| x.at.len();
    let total: usize = g.iter().map(len).sum();
    if signed {
        return (8..=15).contains(&total);
    }
    let international = text[g[0].at.clone()].starts_with("00");
    if !(9..=if international { 15 } else { 12 }).contains(&total) {
        return false;
    }
    if g.len() == 1 {
        return true;
    }
    // «1 2 3 4…» es una lista; «2019 2020 2021», años.
    if g.len() > 6
        || g[1..].iter().any(|x| len(x) < 2)
        || g.iter().all(|x| year(&text[x.at.clone()]))
    {
        return false;
    }
    if g[1..].iter().all(|x| x.dot) {
        // Decimal, importe (1.000.000.000) o IP.
        let ip = g.len() == 4
            && g.iter()
                .all(|x| text[x.at.clone()].parse::<u16>().is_ok_and(|n| n < 256));
        return g.len() >= 3 && len(&g[0]) >= 2 && !ip;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(s: &str) -> Vec<&str> {
        secrets(s).into_iter().map(|r| &s[r]).collect()
    }

    #[test]
    fn plain_text_is_borrowed_untouched() {
        for s in [
            "",
            "@",
            "a@b",
            "Hola @ana, ¿quedamos a las 10:30?",
            "precio 1.250.000 y 3.1415926535",
            "correo@",
            "@ana.lopez",
            "discord.gg",
            "https://discord.gg/",
            "discord.com/channels/1/2",
        ] {
            assert!(matches!(mask(s), Cow::Borrowed(_)), "{s}");
        }
    }

    #[test]
    fn streamer_hides_discriminators_and_invites_together() {
        assert_eq!(found("Árbol#0421, #0000 y #12345"), ["#0421", "#0000"]);
        let masked = mask("🎧#1234 ana@example.org https://discord.gg/privado");
        assert_eq!(masked, format!("🎧{HIDDEN} {HIDDEN} {HIDDEN}"));
    }

    #[test]
    fn emails_are_found() {
        assert_eq!(
            found("escribe a ana.lopez+x@mail.example.co."),
            ["ana.lopez+x@mail.example.co"]
        );
        assert_eq!(
            found("<ana@example.com>, (b_c@d.es)"),
            ["ana@example.com", "b_c@d.es"]
        );
        assert_eq!(found("mailto:ñandú@correo.españa"), ["ñandú@correo.españa"]);
        assert_eq!(found("A@B.IO!"), ["A@B.IO"]);
        assert!(found("a@b.c a@.com a@b..com x@1.23").is_empty());
        assert_eq!(mask("di ana@x.com ya"), "di •••••• ya");
    }

    #[test]
    fn invites_are_found() {
        for s in [
            "https://discord.gg/AbC123",
            "discord.gg/rust",
            "HTTPS://Discord.GG/Rust",
            "http://www.discord.com/invite/abc",
            "https://discordapp.com/invite/a-b",
            "https://chat.whatsapp.com/Xyz",
            "https://t.me/+AbCd",
        ] {
            assert_eq!(found(&format!("Entra: {s}. Ya")), [s], "{s}");
            assert_eq!(found(&format!("(<{s}>)")), [s], "{s}");
        }
        assert_eq!(found("**discord.gg/rust**"), ["discord.gg/rust"]);
        assert!(found("t.me/canal").is_empty());
    }

    #[test]
    fn tokens_and_keys_are_found() {
        // Inventados: solo tienen la forma de uno real.
        let discord = format!("{}.{}.{}", "N".repeat(24), "Gabcde", "x".repeat(38));
        let mfa = format!("mfa.{}", "a1".repeat(20));
        let hook = format!("{}aB3", "Zz9_".repeat(16));
        let ghp = format!("ghp_{}", "a".repeat(30));
        assert_eq!(found(&format!("token={discord}")), [discord.as_str()]);
        assert_eq!(found(&format!("`{mfa}`.")), [mfa.as_str()]);
        assert_eq!(found(&ghp), [ghp.as_str()]);
        assert_eq!(
            found(&format!("https://discord.com/api/webhooks/123/{hook}")),
            [hook.as_str()]
        );
        // Ni hashes en minúsculas, ni palabras largas, ni dominios, ni IDs.
        for s in [
            "0123456789abcdef0123456789abcdef01234567",
            "supercalifragilisticoespialidoso.supercalifragilistico",
            "www.example.org",
            "100000000000000003",
        ] {
            assert!(found(s).is_empty(), "{s}");
        }
    }

    #[test]
    fn phone_numbers_are_found() {
        for s in [
            "+34 612 345 678",
            "+57 (300) 123-4567",
            "+573001234567",
            "0034 612345678",
            "612345678",
            "3001234567",
            "612 34 56 78",
            "912.345.678",
            "91.345.67.89",
            "300-123-4567",
            "1-800-555-1234",
        ] {
            assert_eq!(found(&format!("Llama al {s}, gracias")), [s], "{s}");
            assert_eq!(found(s), [s], "{s}");
        }
        // Dos seguidos, y uno tras una fecha.
        assert_eq!(found("3001234567 3109876543"), ["3001234567", "3109876543"]);
        assert_eq!(found("2026-12-18 3001234567"), ["3001234567"]);
    }

    #[test]
    fn numbers_that_are_not_phones() {
        for s in [
            "2026-12-18 10:30",
            "18.12.2026 10 30",
            "100000000000000003",
            "1.000.000.000",
            "192.168.100.101",
            "1 2 3 4 5 6 7 8 9 10",
            "2019 2020 2021",
            "abc3001234567",
            "3001234567x",
            "12345678",
            "+ 12",
            "+",
        ] {
            assert!(found(s).is_empty(), "{s}: {:?}", found(s));
        }
    }

    #[test]
    fn overlapping_finds_are_merged_and_cut_on_chars() {
        // El principio del correo parece un teléfono: un solo trozo.
        assert_eq!(found("3001234567@example.com"), ["3001234567@example.com"]);
        assert_eq!(
            mask("🎉ana@x.com🎉 y 🎉612345678🎉"),
            "🎉••••••🎉 y 🎉••••••🎉"
        );
        // Nada entra en pánico con cortes raros.
        for s in [
            "@@@",
            "+1",
            "é+é",
            "0\u{a0}",
            "….…",
            "(((",
            "a@b.co@c.de",
            "+\u{a0}",
        ] {
            let _ = mask(s);
        }
    }
}
