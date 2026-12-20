//! Text prepared for display outside the message list: names, balloons and
//! the typing notice. Control, line-separator and bidi characters could
//! cut a Win32 string (NUL), break a one-line field or reorder what the
//! user reads (U+202E), so they never reach those places as they are.

use crate::markdown::{self, Span};

#[path = "blank.rs"]
mod blank;

/// Stands in for a bidi control, so the trick stays visible.
pub const BIDI_MARK: char = '\u{FFFD}';

pub(crate) fn is_bidi(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
}

/// `true` if something of `s` can be seen. Some people are called with
/// characters that draw nothing (Hangul filler, zero width, blank Braille,
/// lone combining marks, private use…): something must draw by itself.
pub fn visible(s: &str) -> bool {
    s.chars().any(blank::draws)
}

/// One line of plain text: NUL, control characters and U+2028/2029 become a
/// space, bidi controls become [`BIDI_MARK`]; runs of spaces collapse and the
/// ends are trimmed.
pub fn display_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        let c = if is_bidi(c) {
            BIDI_MARK
        } else if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            ' '
        } else {
            c
        };
        if c == ' ' {
            if !space && !out.is_empty() {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// At most `max` characters, with «…» when cut.
pub fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// A message as balloon text: spoilers hidden as «[spoiler]», mentions as
/// generic words, one clean line.
pub fn preview(content: &str) -> String {
    let mut out = String::new();
    for span in markdown::parse(content) {
        match span {
            Span::Text(t)
            | Span::Bold(t)
            | Span::Italic(t)
            | Span::Strike(t)
            | Span::Code(t)
            | Span::Link(t) => out.push_str(t),
            Span::CodeBlock { code, .. } => out.push_str(code),
            Span::Spoiler(_) => out.push_str("[spoiler]"),
            Span::UserMention(_) => out.push_str(t!("@usuario")),
            Span::RoleMention(_) => out.push_str(t!("@rol")),
            Span::ChannelMention(_) => out.push_str(t!("#canal")),
            Span::CustomEmoji { name, .. } => {
                out.push(':');
                out.push_str(name);
                out.push(':');
            }
        }
    }
    display_line(&out)
}

/// «Autor · #canal» in at most `max` characters: the channel always shows
/// (cut to half of `max` at most), the author is cut first.
pub fn balloon_title(author: &str, channel: Option<&str>, max: usize) -> String {
    let author = display_line(author);
    let Some(channel) = channel else {
        return cut(&author, max);
    };
    let channel = cut(&display_line(channel), max / 2);
    let suffix = format!(" · #{channel}");
    let room = max.saturating_sub(suffix.chars().count()).max(1);
    format!("{}{suffix}", cut(&author, room))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_and_bidi_are_neutralised() {
        assert_eq!(display_line("a\0b\nc\r\td"), "a b c d");
        assert_eq!(display_line("x\u{2028}y\u{2029}z"), "x y z");
        assert_eq!(display_line("ab\u{202E}gnp.exe"), "ab\u{FFFD}gnp.exe");
        assert_eq!(display_line("\u{2066}a\u{2069}"), "\u{FFFD}a\u{FFFD}");
        assert_eq!(display_line("  hola   mundo \n"), "hola mundo");
        assert!(!display_line("a\u{0}b").contains('\0'));
    }

    #[test]
    fn invisible_names_are_told_apart() {
        for s in [
            "",
            "  ",
            "\u{3164}",
            "\u{200B}\u{2800} ",
            "\u{FFA0}\u{E0020}",
            "\u{115F}\u{1160}\u{17B4}\u{180E}",
            "\u{301}\u{20DD}\u{FE0F}",
            "\u{1D159}\u{1D173}\u{1D17A}",
            "\u{13441}\u{13446}\u{13430}",
            "\u{16FE4}\u{FFF9}\u{2065}",
            "\u{E000}\u{F8FF}\u{10FFFD}",
            "\u{378}\u{E0FFF}\u{FFFE}",
            "\u{202E}\u{200D}\u{AD}\u{34F}\u{3000}",
        ] {
            assert!(!visible(s), "{s:?}");
        }
        for s in [
            "a",
            "...",
            "\u{200B}x",
            "𝓓𝓪𝓶",
            "🔥",
            "ñ",
            "e\u{301}",
            "わたし",
            "دمشق",
            "한",
            "꧁",
            "♡",
            "㋡",
            "¿",
            "٣",
            "✿",
            "🇨🇴",
            "ツ",
            "─",
            "\u{6DD}",
            "\u{13000}",
        ] {
            assert!(visible(s), "{s:?}");
        }
    }

    #[test]
    fn preview_hides_spoilers() {
        assert_eq!(
            preview("mira ||el final|| <@12> **ya**\nok"),
            "mira [spoiler] @usuario ya ok"
        );
    }

    #[test]
    fn balloon_title_keeps_channel() {
        let long = "a".repeat(200);
        let t = balloon_title(&long, Some("general"), 63);
        assert!(t.ends_with(" · #general"));
        assert_eq!(t.chars().count(), 63);
        let t = balloon_title("Ana", Some(&"c".repeat(200)), 63);
        assert!(t.starts_with("Ana · #"));
        assert!(t.chars().count() <= 63);
        assert_eq!(balloon_title("Ana\u{202E}", None, 63), "Ana\u{FFFD}");
    }
}
