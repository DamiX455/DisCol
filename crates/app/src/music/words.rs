//! La letra de lo que suena, y el verso que toca. Solo se busca con la
//! página de la letra, el modo cine o el karaoke a la vista.

use dl_music::{
    Line,
    poster::MAX_LINES,
    proto::{Answer, Cmd, Code, Source, plain},
};
use slint::{ModelRc, SharedString, VecModel};

use super::{Music, explain, later};
use crate::KaraokeRow;

/// Letras que caben en un renglón del karaoke.
const WIDTH: usize = 30;

#[derive(Default)]
pub(super) struct Words {
    /// De qué canción es la letra que hay, o la que se está buscando.
    of: Option<(Source, String)>,
    lines: Vec<Line>,
    shown: Option<usize>,
    /// Cuándo termina de cantarse la línea que se ve.
    ends: Option<u64>,
}

impl Music {
    /// ¿Hay alguien leyendo la letra?
    fn reading(&self) -> bool {
        self.on_screen()
            && self.lily(false, |g| {
                g.get_cinema() || (g.get_opened() && g.get_page() == 7)
            })
    }

    /// Por dónde va lo cantado, con el ajuste del usuario.
    fn sung(&self) -> u64 {
        self.position()
            .saturating_add_signed(i64::from(self.prefs.offset))
    }

    /// Cambió la canción.
    pub(super) fn words_reset(&mut self) {
        self.words = Words::default();
        self.timers.verse.stop();
        self.main(|g| {
            g.set_lyrics(SharedString::new());
            g.set_lyrics_note(SharedString::new());
            g.set_verses(Default::default());
            g.set_verse_times(Default::default());
            g.set_rows(Default::default());
            g.set_line_index(-1);
            g.set_next_at(-1);
            g.set_resting(false);
        });
        if self.reading() {
            self.fetch_words();
        }
    }

    pub(super) fn fetch_words(&mut self) {
        let Some(track) = self.now.clone() else {
            return;
        };
        let of = (track.source, track.id.clone());
        if self.fake || self.words.of.as_ref() == Some(&of) {
            return;
        }
        if self.veiled() {
            return self.words_note(t!("La letra sale cuando acabe la adivinanza."));
        }
        if track.source == Source::Radio {
            return self.words_note(t!("Una emisora no trae letra."));
        }
        self.words.of = Some(of.clone());
        self.words_note(t!("Buscando la letra…"));
        self.ask(Cmd::Lyrics { track }, move |m, answer| {
            if m.words.of.as_ref() != Some(&of) {
                return;
            }
            match answer {
                Ok(Answer::Lyrics {
                    synced,
                    plain,
                    instrumental,
                }) => m.words_here(&synced, &plain, instrumental),
                Ok(_) => {}
                Err(fault) if fault.code == Code::NotFound => {
                    m.words_note(t!("Nadie ha escrito la letra de esta canción todavía."));
                }
                Err(fault) => {
                    // La próxima vez que se mire, otro intento.
                    m.words.of = None;
                    m.words_note(&explain(&fault));
                }
            }
        });
    }

    fn words_note(&self, note: &str) {
        self.main(|g| g.set_lyrics_note(note.into()));
    }

    fn words_here(&mut self, synced: &str, text: &str, instrumental: bool) {
        self.words.lines = dl_music::lrc(synced);
        self.words.shown = None;
        let verses: Vec<SharedString> = self
            .words
            .lines
            .iter()
            .map(|l| l.text.as_str().into())
            .collect();
        let times: Vec<i32> = self
            .words
            .lines
            .iter()
            .map(|l| l.at.min(i32::MAX as u64) as i32)
            .collect();
        // Sin tiempos se lee entera; llega de la red, así que con un tope.
        let text: String = text
            .lines()
            .take(400)
            .map(|line| plain(line, 300))
            .collect::<Vec<_>>()
            .join("\n");
        let note = match (instrumental, times.is_empty(), text.is_empty()) {
            (true, ..) => t!("Es instrumental: solo música."),
            (_, true, true) => t!("Nadie ha escrito la letra de esta canción todavía."),
            _ => "",
        };
        self.main(|g| {
            g.set_verses(ModelRc::new(VecModel::from(verses)));
            g.set_verse_times(ModelRc::new(VecModel::from(times)));
            g.set_lyrics(text.into());
            g.set_lyrics_note(note.into());
        });
        self.verse(true);
    }

    /// La letra inventada de la app falsa.
    #[cfg(feature = "mock")]
    pub(super) fn sample_words(&mut self, synced: &str) {
        self.words.of = self.now.as_ref().map(|t| (t.source, t.id.clone()));
        self.words_here(synced, "", false);
    }

    /// Pone el verso que toca y se cita para el siguiente.
    pub(super) fn verse(&mut self, force: bool) {
        self.timers.verse.stop();
        self.look();
        if self.words.lines.is_empty() || !self.reading() {
            return;
        }
        let at = self.sung();
        let line = dl_music::current(&self.words.lines, at);
        if force || line != self.words.shown {
            let rows = line.map_or_else(Vec::new, |i| dl_music::rows(&self.words.lines, i, WIDTH));
            self.words.ends = rows.last().map(|r| r.to);
            self.words.shown = line;
            let next = self.words.lines.get(line.map_or(0, |i| i + 1));
            let next = next.map_or(-1, |l| l.at.min(i32::MAX as u64) as i32);
            let rows: Vec<KaraokeRow> = rows
                .into_iter()
                .map(|r| KaraokeRow {
                    text: r.text.into(),
                    from: r.from.min(i32::MAX as u64) as i32,
                    to: r.to.min(i32::MAX as u64) as i32,
                })
                .collect();
            self.main(|g| {
                g.set_line_index(line.map_or(-1, |i| i as i32));
                g.set_rows(ModelRc::new(VecModel::from(rows)));
                g.set_next_at(next);
            });
        }
        let resting = dl_music::pause(&self.words.lines, at).is_some();
        self.main(|g| {
            g.set_resting(resting);
            g.set_clock(at.min(i32::MAX as u64) as i32);
            g.set_sync(g.get_sync().wrapping_add(1));
        });
        if !self.playing {
            return;
        }
        // Lo primero que pase: acabar este verso o empezar el siguiente.
        let next = self.words.lines.iter().map(|l| l.at).find(|t| *t > at);
        let ends = self.words.ends.filter(|t| *t > at);
        if let Some(when) = next.into_iter().chain(ends).min() {
            let wait = (when - at) as f32 / self.speed.max(0.1);
            later(&self.timers.verse, wait as u64 + 12, |m| m.verse(false));
        }
    }

    /// El trozo de letra que suena ahora, para una tarjeta: pocas líneas.
    pub(super) fn current_lines(&self) -> Vec<String> {
        let from = dl_music::current(&self.words.lines, self.sung()).unwrap_or(0);
        self.words
            .lines
            .iter()
            .skip(from)
            .map(|l| plain(&l.text, 120))
            .filter(|l| !l.is_empty())
            .take(MAX_LINES)
            .collect()
    }
}
