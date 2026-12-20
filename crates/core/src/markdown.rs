//! Minimal Discord markdown parser. Spans borrow from the input; no nesting.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Span<'a> {
    Text(&'a str),
    Bold(&'a str),
    Italic(&'a str),
    Strike(&'a str),
    Code(&'a str),
    CodeBlock {
        lang: Option<&'a str>,
        code: &'a str,
    },
    Spoiler(&'a str),
    UserMention(u64),
    ChannelMention(u64),
    RoleMention(u64),
    CustomEmoji {
        name: &'a str,
        id: u64,
        animated: bool,
    },
    Link(&'a str),
}

pub fn parse(s: &str) -> Vec<Span<'_>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut text_start) = (0, 0);
    while i < b.len() {
        let m = match b[i] {
            b'`' => code(s, i),
            b'*' => delim(s, i, "**", false, Span::Bold)
                .or_else(|| delim(s, i, "*", true, Span::Italic)),
            b'_' => delim(s, i, "_", true, Span::Italic),
            b'~' => delim(s, i, "~~", false, Span::Strike),
            b'|' => delim(s, i, "||", false, Span::Spoiler),
            b'<' => {
                let start = i + 1;
                let rest = &s[start..];
                let Some((inner, _)) = rest.split_once('>') else {
                    // Keep an unclosed token literal up to the next whitespace.
                    i = start + rest.find(char::is_whitespace).unwrap_or(rest.len());
                    continue;
                };
                let end = start + inner.len() + 1;
                let Some(span) = angle(inner) else {
                    // A stray '<' must not hide a later token, as in "1 < 2 <@123>".
                    i = inner.find('<').map_or(end, |n| start + n);
                    continue;
                };
                Some((span, end))
            }
            b'h' => link(s, i),
            _ => None,
        };
        match m {
            Some((span, end)) => {
                if text_start < i {
                    out.push(Span::Text(&s[text_start..i]));
                }
                out.push(span);
                i = end;
                text_start = end;
            }
            None => i += 1,
        }
    }
    if text_start < b.len() {
        out.push(Span::Text(&s[text_start..]));
    }
    out
}

fn delim<'a>(
    s: &'a str,
    i: usize,
    m: &str,
    word: bool,
    make: fn(&'a str) -> Span<'a>,
) -> Option<(Span<'a>, usize)> {
    let rest = s[i..].strip_prefix(m)?;
    let n = rest.find(m)?;
    let body = &rest[..n];
    let end = i + m.len() * 2 + n;
    let ws = |c: char| c.is_whitespace();
    if body.is_empty() || (m != "`" && (body.starts_with(ws) || body.ends_with(ws))) {
        return None;
    }
    if word
        && (s[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
            || (m == "_"
                && s[end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')))
    {
        return None;
    }
    Some((make(body), end))
}

fn code(s: &str, i: usize) -> Option<(Span<'_>, usize)> {
    if let Some(rest) = s[i..].strip_prefix("```") {
        let n = rest.find("```")?;
        let body = &rest[..n];
        let (lang, code) = match body.split_once('\n') {
            Some((l, c)) if !l.is_empty() && !l.contains(char::is_whitespace) => (Some(l), c),
            _ => (None, body),
        };
        return Some((Span::CodeBlock { lang, code }, i + 6 + n));
    }
    delim(s, i, "`", false, Span::Code)
}

fn angle(inner: &str) -> Option<Span<'_>> {
    if let Some((span, len)) = link(inner, 0) {
        return (len == inner.len()).then_some(span);
    }
    let id = |t: &str| t.parse::<u64>().ok();
    let span = if let Some(t) = inner.strip_prefix("@&") {
        Span::RoleMention(id(t)?)
    } else if let Some(t) = inner.strip_prefix("@!").or_else(|| inner.strip_prefix('@')) {
        Span::UserMention(id(t)?)
    } else if let Some(t) = inner.strip_prefix('#') {
        Span::ChannelMention(id(t)?)
    } else {
        let (animated, t) = match inner.strip_prefix("a:") {
            Some(t) => (true, t),
            None => (false, inner.strip_prefix(':')?),
        };
        let (name, idt) = t.split_once(':')?;
        if name.is_empty() {
            return None;
        }
        Span::CustomEmoji {
            name,
            id: id(idt)?,
            animated,
        }
    };
    Some(span)
}

fn link(s: &str, i: usize) -> Option<(Span<'_>, usize)> {
    let rest = &s[i..];
    let pre = if rest.starts_with("https://") {
        8
    } else if rest.starts_with("http://") {
        7
    } else {
        return None;
    };
    let n = rest.find(char::is_whitespace).unwrap_or(rest.len());
    if n <= pre {
        return None;
    }
    Some((Span::Link(&rest[..n]), i + n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Span::*;

    #[test]
    fn bold_italic_code() {
        assert_eq!(
            parse("**a** *b* `c`"),
            vec![Bold("a"), Text(" "), Italic("b"), Text(" "), Code("c")]
        );
    }

    #[test]
    fn code_block_with_lang() {
        assert_eq!(
            parse("```rust\nfn x() {}\n```"),
            vec![CodeBlock {
                lang: Some("rust"),
                code: "fn x() {}\n"
            }]
        );
        assert_eq!(
            parse("```hi there```"),
            vec![CodeBlock {
                lang: None,
                code: "hi there"
            }]
        );
    }

    #[test]
    fn mentions_and_custom_emoji() {
        assert_eq!(
            parse("<@123> <#456> <:ok:789> <a:go:5> <@!1> <@&9>"),
            vec![
                UserMention(123),
                Text(" "),
                ChannelMention(456),
                Text(" "),
                CustomEmoji {
                    name: "ok",
                    id: 789,
                    animated: false
                },
                Text(" "),
                CustomEmoji {
                    name: "go",
                    id: 5,
                    animated: true
                },
                Text(" "),
                UserMention(1),
                Text(" "),
                RoleMention(9),
            ]
        );
    }

    #[test]
    fn links_detected() {
        assert_eq!(
            parse("ve a https://x.io/a?b=1 ya"),
            vec![Text("ve a "), Link("https://x.io/a?b=1"), Text(" ya")]
        );
    }

    #[test]
    fn angle_bracket_link_strips_brackets() {
        assert_eq!(
            parse("<https://slint.dev>"),
            vec![Link("https://slint.dev")]
        );
        assert_eq!(
            parse("ve a <http://x.io/ñ_a?b=1>."),
            vec![Text("ve a "), Link("http://x.io/ñ_a?b=1"), Text(".")]
        );
    }

    #[test]
    fn unclosed_angle_is_text() {
        for s in [
            "<",
            "mira <https://slint.dev",
            "<http://x.io/a",
            "<https://x.io/?next=http://y.io",
        ] {
            assert_eq!(parse(s), vec![Text(s)]);
        }
    }

    #[test]
    fn angle_non_url_is_text() {
        for s in [
            "<hola>",
            "<ftp://x.io>",
            "<t:123:R>",
            "<https://>",
            "< https://x.io>",
            "<http://x.io/a b>",
            "<https://x.io/\tb>",
        ] {
            assert_eq!(parse(s), vec![Text(s)]);
        }
    }

    #[test]
    fn angle_link_preserves_mentions() {
        assert_eq!(
            parse("1 < 2 <@123>"),
            vec![Text("1 < 2 "), UserMention(123)]
        );
        assert_eq!(
            parse("<@123><https://slint.dev><#456>"),
            vec![
                UserMention(123),
                Link("https://slint.dev"),
                ChannelMention(456)
            ]
        );
    }

    #[test]
    fn angle_link_preserves_custom_emoji() {
        assert_eq!(
            parse("<http://x.io><:ok:789>"),
            vec![
                Link("http://x.io"),
                CustomEmoji {
                    name: "ok",
                    id: 789,
                    animated: false
                }
            ]
        );
    }

    #[test]
    fn strike_spoiler_underscore() {
        assert_eq!(
            parse("~~a~~ ||b|| _c_"),
            vec![Strike("a"), Text(" "), Spoiler("b"), Text(" "), Italic("c")]
        );
    }

    #[test]
    fn snake_case_word() {
        assert_eq!(
            parse("my_var and other_var"),
            vec![Text("my_var and other_var")]
        );
        assert_eq!(
            parse("__init__ snake_case_names"),
            vec![Text("__init__ snake_case_names")]
        );
    }

    #[test]
    fn spaced_asterisks() {
        assert_eq!(parse("2 * 3 * 4"), vec![Text("2 * 3 * 4")]);
    }

    #[test]
    fn url_with_underscore() {
        assert_eq!(
            parse("see foo_bar https://x.io/a_b"),
            vec![Text("see foo_bar "), Link("https://x.io/a_b")]
        );
    }

    #[test]
    fn unclosed_marker_is_text() {
        assert_eq!(parse("**a"), vec![Text("**a")]);
        assert_eq!(parse("<@abc> http://"), vec![Text("<@abc> http://")]);
    }

    #[test]
    fn unicode_safe_spans() {
        let s = "**ñandú 👍🏽** ñ *é*";
        let spans = parse(s);
        assert_eq!(spans[0], Bold("ñandú 👍🏽"));
        for sp in &spans {
            if let Text(t) | Bold(t) | Italic(t) = sp {
                let off = t.as_ptr() as usize - s.as_ptr() as usize;
                assert!(s.is_char_boundary(off) && s.is_char_boundary(off + t.len()));
            }
        }
    }
}
