//! Con qué permiso se oye una canción libre, dicho siempre igual.

/// «http://creativecommons.org/licenses/by-nc/3.0/», «cc-by-nc-3.0» o
/// «Attribution NonCommercial CC BY-NC» → «CC BY-NC 3.0» y dónde se lee.
/// `None` si no es una licencia libre conocida.
pub fn license(text: &str) -> Option<(String, String)> {
    let text = text.trim().to_ascii_lowercase();
    let (kind, version, place) = if let Some((_, path)) = text.split_once("creativecommons.org/") {
        let mut parts = path.split('/').map(str::trim);
        let mut part = || parts.next().unwrap_or_default().to_owned();
        match (part(), part()) {
            (group, kind) if group == "licenses" => (kind, part(), part()),
            (group, kind) if group == "publicdomain" => (kind, part(), String::new()),
            _ => return None,
        }
    } else {
        let words = text.replace([' ', '_'], "-");
        if let Some((_, rest)) = words.split_once("cc0") {
            ("zero".to_owned(), number(rest), String::new())
        } else if let Some((_, rest)) = words.split_once("cc-by") {
            let mut kind = "by".to_owned();
            for part in rest.split('-').filter(|p| !p.is_empty()) {
                if !matches!(part, "nc" | "nd" | "sa") {
                    break;
                }
                kind = format!("{kind}-{part}");
            }
            (kind, number(rest), String::new())
        } else if words.contains("public-domain") || words == "pd" {
            ("publicdomain".to_owned(), String::new(), String::new())
        } else {
            return None;
        }
    };
    let version = number(&version);
    // De un país: «3.0/us». Solo dos letras, que van en la dirección.
    let place = Some(place).filter(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_lowercase()));
    let home = "https://creativecommons.org";
    let join = |name: &str| format!("{name} {version}").trim_end().to_owned();
    Some(match kind.as_str() {
        "zero" => {
            let version = if version.is_empty() { "1.0" } else { &version };
            let url = format!("{home}/publicdomain/zero/{version}/");
            (format!("CC0 {version}"), url)
        }
        "mark" | "publicdomain" => ("Public domain".into(), String::new()),
        "by" | "by-sa" | "by-nd" | "by-nc" | "by-nc-sa" | "by-nc-nd" | "sampling+"
        | "nc-sampling+" => {
            let mut name = join(&format!("CC {}", kind.to_ascii_uppercase()));
            let mut url = format!("{home}/licenses/{kind}/{version}/");
            if let Some(place) = &place {
                name = format!("{name} {}", place.to_ascii_uppercase());
                url = format!("{url}{place}/");
            }
            // Sin versión no se sabe cuál de todas es: se dice sin enlace.
            (
                name,
                if version.is_empty() {
                    String::new()
                } else {
                    url
                },
            )
        }
        _ => return None,
    })
}

/// El primer «3.0» que haya.
fn number(text: &str) -> String {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find(|n| {
            let (a, b) = n.split_once('.').unwrap_or_default();
            a.len() == 1 && b.len() == 1
        })
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_of_writing_a_license() {
        let read = |text: &str| license(text).unwrap_or_default();
        for (text, name, url) in [
            (
                "http://creativecommons.org/licenses/by-nc-sa/3.0/",
                "CC BY-NC-SA 3.0",
                "https://creativecommons.org/licenses/by-nc-sa/3.0/",
            ),
            (
                "https://creativecommons.org/licenses/by/3.0/us/",
                "CC BY 3.0 US",
                "https://creativecommons.org/licenses/by/3.0/us/",
            ),
            (
                "cc-by-4.0",
                "CC BY 4.0",
                "https://creativecommons.org/licenses/by/4.0/",
            ),
            (
                "CC BY-SA 4.0",
                "CC BY-SA 4.0",
                "https://creativecommons.org/licenses/by-sa/4.0/",
            ),
            (
                "Attribution NonCommercial NoDerivatives CC BY-NC-ND",
                "CC BY-NC-ND",
                "",
            ),
            (
                "cc0-1.0",
                "CC0 1.0",
                "https://creativecommons.org/publicdomain/zero/1.0/",
            ),
            (
                "http://creativecommons.org/publicdomain/zero/1.0/",
                "CC0 1.0",
                "https://creativecommons.org/publicdomain/zero/1.0/",
            ),
            (
                "http://creativecommons.org/publicdomain/mark/1.0/",
                "Public domain",
                "",
            ),
            (
                "http://creativecommons.org/licenses/publicdomain/",
                "Public domain",
                "",
            ),
            ("Public domain", "Public domain", ""),
            (
                "http://creativecommons.org/licenses/sampling+/1.0/",
                "CC SAMPLING+ 1.0",
                "https://creativecommons.org/licenses/sampling+/1.0/",
            ),
        ] {
            assert_eq!(read(text), (name.to_owned(), url.to_owned()), "{text}");
        }
        for odd in [
            "",
            "All rights reserved",
            "https://creativecommons.org/",
            "https://creativecommons.org/licenses/evil?x/9.9/",
            "copyright",
        ] {
            assert_eq!(license(odd), None, "{odd}");
        }
        // Lo raro no llega a la dirección.
        let odd = read("https://creativecommons.org/licenses/by/3.0/x?y=/");
        assert_eq!(odd.1, "https://creativecommons.org/licenses/by/3.0/");
    }
}
