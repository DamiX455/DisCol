//! Partir el párrafo antes de pintar, conservando los trozos interactivos.
//! Solo existe para las filas montadas. Un nodo por estilo y línea, no por palabra.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::pin::Pin;

use i_slint_core::graphics::FontRequest;
use i_slint_core::item_rendering::{HasFont, PlainOrStyledText, RenderString};
use i_slint_core::items::{ItemRc, TextWrap};
use i_slint_core::lengths::LogicalLength;
use i_slint_core::textlayout::sharedparley;
use i_slint_core::window::WindowInner;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use unicode_segmentation::UnicodeSegmentation;

use crate::{AppWindow, Replies, SpanItem, Theme};

struct Sample(FontRequest, SharedString);
impl HasFont for Sample {
    fn font_request(self: Pin<&Self>, _: &ItemRc) -> FontRequest {
        self.0.clone()
    }
}
impl RenderString for Sample {
    fn text(self: Pin<&Self>) -> PlainOrStyledText {
        PlainOrStyledText::Plain(self.1.clone())
    }
}

pub(super) fn connect(w: &AppWindow) {
    let weak = w.as_weak();
    let replies = w.global::<Replies>();
    replies.on_readable(|msg| label(&msg.author, &msg.time, msg.spans.iter()).into());
    replies.on_flow(move |spans, width, name, extra| {
        if width <= 0. || spans.row_count() == 0 {
            return spans;
        }
        let Some(w) = weak.upgrade() else {
            return spans;
        };
        let inner = WindowInner::from_pub(w.window());
        let Some(item) = inner.window_item_rc() else {
            return spans;
        };
        let adapter = inner.window_adapter();
        let theme = w.global::<Theme>();
        let measure = |kind: &str, text: &str| {
            let code = kind == "code";
            let request = FontRequest {
                family: Some(if code {
                    "Consolas".into()
                } else {
                    theme.get_font_family()
                }),
                pixel_size: Some(LogicalLength::new(if code {
                    13.
                } else {
                    theme.get_font_size()
                })),
                weight: Some(match kind {
                    "bold" => theme.get_weight_bold(),
                    "mention" => theme.get_weight_title(),
                    _ => theme.get_weight(),
                }),
                italic: matches!(kind, "italic" | "system"),
                letter_spacing: None,
            };
            // La caché del renderizador identifica texto por ItemRc; estas muestras
            // comparten ventana pero no son el mismo texto.
            let sample = Sample(request, text.into());
            sharedparley::text_size(
                adapter.renderer(),
                Pin::<&Sample>::new(&sample),
                &item,
                None,
                TextWrap::NoWrap,
                None,
            )
            .map_or(0., |size| size.width.ceil())
        };
        let indent = extra
            + if name.is_empty() {
                0.
            } else {
                measure("mention", &name).min(240.)
            };
        if indent == 0.
            && spans.row_count() == 1
            && spans.row_data(0).is_some_and(|s| {
                !matches!(s.kind.as_str(), "code" | "link" | "spoiler" | "mention")
                    && leave_whole(&s.text, (width / theme.get_font_size() / 1.4) as usize)
            })
        {
            return spans;
        }
        let lines = flow(spans.iter(), width, indent, measure);
        if lines.len() == spans.row_count()
            && lines
                .iter()
                .zip(spans.iter())
                .all(|(a, b)| a.kind == b.kind && a.text == b.text && a.url == b.url)
        {
            return spans;
        }
        ModelRc::new(VecModel::from(lines))
    });
    replies.set_measure(true);
}

/// Párrafo de un solo estilo que `Text` pinta igual o mejor que nosotros: el
/// que cabe de sobra en una línea (`letters`), el que se escribe de derecha a
/// izquierda o sin espacios y el que trae una palabra enorme. Los demás se
/// parten aquí, para que todos los mensajes tengan el mismo interlineado.
fn leave_whole(text: &str, letters: usize) -> bool {
    let (mut count, mut word, mut broken) = (0, 0, false);
    for c in text.chars() {
        count += 1;
        word = if c.is_whitespace() { 0 } else { word + 1 };
        broken |= c == '\n';
        if word > 60
            || matches!(c,
                // Hebreo, árabe y afines; tailandés, lao, birmano y jemer;
                // chino, japonés y coreano.
                '\u{590}'..='\u{8ff}' | '\u{e00}'..='\u{eff}' | '\u{1000}'..='\u{109f}'
                | '\u{1780}'..='\u{17ff}' | '\u{2e80}'..='\u{d7ff}' | '\u{f900}'..='\u{fdff}'
                | '\u{fe70}'..='\u{feff}' | '\u{ff00}'..='\u{ffef}' | '\u{10800}'..='\u{10fff}'
                | '\u{1e800}'..='\u{1efff}' | '\u{20000}'..='\u{3ffff}')
        {
            return true;
        }
    }
    !broken && count <= letters
}

fn label(author: &str, time: &str, spans: impl Iterator<Item = SpanItem>) -> String {
    let mut out = format!("{author}, {time}");
    for (i, span) in spans.enumerate() {
        if i == 0 {
            out.push_str(", ");
        }
        out.push_str(match span.kind.as_str() {
            "secret" | "spoiler" => t!("Contenido oculto"),
            "break" | "rule" => "\n",
            _ => span.text.as_str(),
        });
    }
    out
}

// Una sola cadena permite partir «pa**la**bra» como una palabra. Un objeto
// indivisible (p. ej. emoji) ocupa una posición, sin exponer datos ocultos.
struct Run {
    range: Range<usize>,
    span: SpanItem,
}

impl Run {
    fn object(&self) -> bool {
        matches!(
            self.span.kind.as_str(),
            "emoji-img" | "secret" | "button" | "button-link" | "mention"
        )
    }

    fn part(&self, range: Range<usize>) -> &str {
        if self.object() {
            return &self.span.text;
        }
        let start = range.start.saturating_sub(self.range.start);
        let end = range.end.min(self.range.end) - self.range.start;
        &self.span.text[start..end]
    }
}

fn intersect(runs: &[Run], range: Range<usize>) -> &[Run] {
    let first = runs.partition_point(|r| r.range.end <= range.start);
    let end = runs.partition_point(|r| r.range.start < range.end);
    &runs[first..end]
}

// Búsqueda exponencial: al estrechar la ventana nunca se mide repetidamente
// todo el resto del mensaje. Devuelve el número de cortes que caben.
fn fitting(cuts: &[usize], fits: impl Fn(usize) -> bool) -> usize {
    let mut lo = 0;
    let mut hi = 1;
    while hi <= cuts.len() && fits(cuts[hi - 1]) {
        lo = hi;
        hi *= 2;
    }
    hi = hi.min(cuts.len() + 1);
    while hi > lo + 1 {
        let mid = (lo + hi) / 2;
        if fits(cuts[mid - 1]) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

fn flow(
    spans: impl Iterator<Item = SpanItem>,
    width: f32,
    mut indent: f32,
    measure: impl Fn(&str, &str) -> f32,
) -> Vec<SpanItem> {
    let mut out = Vec::new();
    let mut runs = Vec::new();
    let mut text = String::new();
    let newline = || SpanItem {
        kind: "break".into(),
        ..Default::default()
    };
    let flush = |runs: &[Run], text: &str, indent: &mut f32, out: &mut Vec<SpanItem>| {
        let mut base = 0;
        for line in text.split('\n') {
            if base > 0 {
                out.push(newline());
                *indent = 0.;
            }
            if line.is_empty() && !text.is_empty() {
                out.push(SpanItem {
                    kind: "text".into(),
                    text: " ".into(),
                    ..Default::default()
                });
            }
            let mut start = base;
            let end = base + line.len();
            let mut cuts = Vec::new();
            let mut space = false;
            let mut object = false;
            for (i, ch) in line.char_indices() {
                let gap = ch.is_whitespace() && !matches!(ch, '\u{a0}' | '\u{202f}');
                // Se puede cortar a ambos lados de una imagen incluso si no
                // hay espacios. Una frontera de estilo sola no es un corte.
                if i > 0 && !space && (gap || object || ch == '\u{fffc}') {
                    cuts.push(base + i);
                }
                space = gap;
                object = ch == '\u{fffc}';
            }
            cuts.push(end);
            let mut remaining = cuts.as_slice();
            let mut graphemes = Vec::new();
            while start < end {
                let fits = |stop| {
                    let mut used = *indent;
                    for run in intersect(runs, start..stop) {
                        let kind = run.span.kind.as_str();
                        let part = run.part(start..stop);
                        used += match kind {
                            "emoji-img" => 22.,
                            "secret" => measure(kind, "••••••••") + 6.,
                            "code" | "mention" | "spoiler" => measure(kind, part) + 6.,
                            "button" | "button-link" => measure(kind, part) + 16.,
                            _ => measure(kind, part),
                        };
                        if used > width {
                            return false;
                        }
                    }
                    true
                };
                // Atajo habitual de una sola línea. Si estamos dentro de una
                // palabra gigante no volver a medirla entera por cada línea.
                let mut n = if end - start <= 128 && fits(end) {
                    remaining.len()
                } else if graphemes.is_empty() {
                    fitting(remaining, fits)
                } else {
                    0
                };
                let stop = if n > 0 {
                    remaining[n - 1]
                } else if *indent > 0. {
                    out.push(newline());
                    *indent = 0.;
                    continue;
                } else {
                    // Una palabra más ancha que la columna. Ni un emoji ZWJ
                    // ni una letra con marcas combinantes se parten por bytes.
                    if graphemes.is_empty() {
                        graphemes.extend(
                            text[start..remaining[0]]
                                .grapheme_indices(true)
                                .map(|(i, g)| start + i + g.len()),
                        );
                    }
                    let tail = &graphemes[graphemes.partition_point(|&p| p <= start)..];
                    let count = fitting(tail, fits).max(1);
                    if count == tail.len() {
                        // La última fracción aún puede compartir su línea.
                        n = 1 + fitting(&remaining[1..], fits);
                        remaining[n - 1]
                    } else {
                        tail[count - 1]
                    }
                };
                for r in intersect(runs, start..stop) {
                    let mut span = r.span.clone();
                    let part = r.part(start..stop);
                    if part != span.text.as_str() {
                        if span.kind == "link" {
                            span.url = span.text.clone();
                        }
                        span.text = part.into();
                    }
                    out.push(span);
                }
                start = stop;
                if n > 0 {
                    remaining = &remaining[n..];
                    graphemes.clear();
                    // El espacio separador lo representa el cambio de línea.
                    start += text[start..end]
                        .chars()
                        .take_while(|c| c.is_whitespace() && !matches!(*c, '\u{a0}' | '\u{202f}'))
                        .map(char::len_utf8)
                        .sum::<usize>();
                }
                if start < end {
                    out.push(newline());
                    *indent = 0.;
                }
            }
            base = end + 1;
        }
    };
    for (index, mut span) in spans.enumerate() {
        // Todos los fragmentos del mismo spoiler comparten la clave, incluso
        // tras cambiar de ancho. Dos spoilers iguales se revelan por separado.
        if matches!(span.kind.as_str(), "secret" | "spoiler") {
            let mut key = DefaultHasher::new();
            (index, span.kind.as_str(), span.text.as_str()).hash(&mut key);
            span.url = key.finish().to_string().into();
        }
        if matches!(span.kind.as_str(), "break" | "rule" | "codeblock") {
            flush(&runs, &text, &mut indent, &mut out);
            text.clear();
            runs.clear();
            out.push(span);
            indent = 0.;
        } else {
            let mut run = Run {
                range: text.len()..text.len(),
                span,
            };
            if run.object() {
                text.push('\u{fffc}');
            } else {
                text.push_str(&run.span.text);
            }
            run.range.end = text.len();
            if !run.range.is_empty() {
                runs.push(run);
            }
        }
    }
    flush(&runs, &text, &mut indent, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(kind: &str, text: &str) -> SpanItem {
        SpanItem {
            kind: kind.into(),
            text: text.into(),
            ..Default::default()
        }
    }

    fn cells(_: &str, s: &str) -> f32 {
        s.graphemes(true).count() as f32
    }

    fn lines(spans: &[SpanItem]) -> String {
        spans
            .iter()
            .map(|s| {
                if s.kind == "break" {
                    "\n"
                } else {
                    s.text.as_str()
                }
            })
            .collect()
    }

    #[test]
    fn words_cross_styles_and_refill_after_resize() {
        let source = [
            span("text", "Ya pa"),
            span("bold", "la"),
            span("italic", "bra  final"),
        ];
        let wrap = |width| lines(&flow(source.iter().cloned(), width, 0., cells));
        assert_eq!(wrap(9.), "Ya\npalabra\nfinal");
        assert_eq!(wrap(10.), "Ya palabra\nfinal");
        assert_eq!(wrap(17.), "Ya palabra  final");
        assert_eq!(wrap(7.), "Ya\npalabra\nfinal");
    }

    #[test]
    fn link_and_spoiler_keep_the_same_target_on_each_line() {
        let url = "https://example.org/👨‍👩‍👧‍👦á";
        let result = flow([span("link", url)].into_iter(), 3., 0., cells);
        assert_eq!(lines(&result).replace('\n', ""), url);
        assert!(lines(&result).contains("👨‍👩‍👧‍👦"));
        assert!(lines(&result).contains("á"));
        for part in result.iter().filter(|s| s.kind == "link") {
            assert_eq!(part.url.as_str(), url);
            assert!(cells("", &part.text) <= 3.);
        }
        let result = flow(
            [span("spoiler", "uno dos tres")].into_iter(),
            10.,
            0.,
            cells,
        );
        assert_eq!(lines(&result), "uno\ndos\ntres");
        assert!(!result[0].url.is_empty());
        assert!(
            result
                .iter()
                .filter(|s| s.kind == "spoiler")
                .all(|s| s.url == result[0].url)
        );
        let two = flow(
            [
                span("spoiler", "uno dos tres"),
                span("spoiler", "uno dos tres"),
            ]
            .into_iter(),
            60.,
            0.,
            cells,
        );
        assert_eq!(result[0].url, two[0].url);
        assert_ne!(two[0].url, two[1].url);
    }

    #[test]
    fn compact_header_objects_and_code_use_their_real_padding() {
        let source = [
            span("text", "hola "),
            span("emoji-img", ":risa:"),
            span("text", " "),
            span("mention", "@Ana M"),
            span("text", " "),
            span("code", "x = 3"),
        ];
        let result = flow(source.into_iter(), 26., 4., cells);
        assert_eq!(lines(&result), "hola\n:risa:\n@Ana M x = 3");
        let source = [span("text", "uno dos\ntres "), span("bold", "más")];
        assert_eq!(
            lines(&flow(source.into_iter(), 8., 3., cells)),
            "uno\ndos\ntres más"
        );
    }

    #[test]
    fn plain_paragraphs_share_the_line_step() {
        assert!(leave_whole("Hola 👋🏽", 20));
        assert!(!leave_whole("Una frase que no cabe entera", 20));
        assert!(!leave_whole("Dos\nlíneas", 20));
        // Donde partir por espacios quedaría peor.
        for text in ["שלום לכולם", "مرحبا بالجميع", "長い文章です", "สวัสดีทุกคน"]
        {
            assert!(leave_whole(text, 1), "{text}");
        }
        assert!(leave_whole(&"a".repeat(61), 1) && !leave_whole(&"a".repeat(60), 1));
        let result = flow([span("text", "uno dos tres")].into_iter(), 8., 0., cells);
        assert_eq!(lines(&result), "uno dos\ntres");
    }

    #[test]
    fn huge_words_do_not_rescan_the_entire_suffix_per_line() {
        let text = "a".repeat(4000);
        let measured = std::cell::Cell::new(0);
        let result = flow(
            [span("bold", &text), span("text", " fin")].into_iter(),
            18.,
            0.,
            |_, s| {
                measured.set(measured.get() + s.len());
                s.len() as f32
            },
        );
        assert!(lines(&result).ends_with("aaaa fin"));
        assert!(measured.get() < 40 * text.len());
    }

    #[test]
    fn two_hundred_short_rows_keep_runs_instead_of_per_word_nodes() {
        let source = [
            span("text", "Una frase de varias palabras "),
            span("bold", "y un cierre"),
        ];
        let measured = std::cell::Cell::new(0);
        for _ in 0..200 {
            let result = flow(source.iter().cloned(), 60., 0., |_, text| {
                measured.set(measured.get() + 1);
                cells("", text)
            });
            assert_eq!(result.len(), 2);
            assert_eq!(lines(&result), "Una frase de varias palabras y un cierre");
        }
        assert_eq!(measured.get(), 400);
    }

    #[test]
    fn message_label_has_author_time_and_visible_content_only() {
        let source = [
            span("text", "Hola "),
            span("mention", "@Alba"),
            span("text", " "),
            span("bold", "hoy"),
        ];
        assert_eq!(
            label("Ana", "08:12", source.into_iter()),
            "Ana, 08:12, Hola @Alba hoy"
        );
        for kind in ["spoiler", "secret"] {
            assert!(
                !label("Ana", "08:12", [span(kind, "privado")].into_iter()).contains("privado")
            );
        }
    }
}
