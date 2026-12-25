//! La letra de lo que suena: el verso y la palabra que tocan, el editor y los
//! puntos del karaoke. Solo se busca con la letra a la vista: su página,
//! Sonando, Ambiente, el modo cine o el escritorio.

use std::{cell::Cell, rc::Rc, time::Instant};

use dl_music::{
    Line,
    poster::MAX_LINES,
    proto::{Answer, Cmd, Code, MAX_OFFSET, Sheet, Song, Source, Track, plain},
};
use slint::{Model, ModelRc, SharedString, Timer, VecModel};

use super::{
    Music, explain, later,
    verse_fx::{self, Draft, Karaoke, Voice, Word},
    with,
};
use crate::{KaraokeRow, LilyDraft, LilyVerse};

/// Letras que caben en un renglón del karaoke.
const WIDTH: usize = 30;
/// Tras el último verso, lo que tarda en salir el resultado del karaoke.
const APPLAUSE: u64 = 1_600;
/// Cada cuánto se mueve el medidor de voz, como mucho.
const METER: u128 = 80;

#[derive(Default)]
pub(super) struct Words {
    /// De qué canción es la letra que hay, o la que se está buscando.
    of: Option<(Source, String)>,
    busy: bool,
    /// Tal como llegó, para poder corregirla.
    sheet: Sheet,
    lines: Vec<Line>,
    shown: Option<usize>,
    /// Cuándo termina de cantarse la línea que se ve.
    ends: Option<u64>,
    /// Sus palabras, y la cita para la siguiente.
    spoken: Vec<Word>,
    next: Timer,
    /// Corrigiendo una letra: no se pierde al cambiar de canción.
    edit: Option<Edit>,
    score: Option<Score>,
}

impl Words {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

struct Edit {
    track: Track,
    draft: Draft,
    rows: Rc<VecModel<LilyDraft>>,
    next: Timer,
}

/// Cantando con puntos.
struct Score {
    game: Karaoke,
    /// Cuándo se movió el medidor por última vez.
    moved: Instant,
    end: Timer,
}

type Mic = fn(bool) -> bool;

thread_local! {
    static MIC: Cell<Option<Mic>> = const { Cell::new(None) };
}

/// Quién abre (`true`) y cierra el micrófono del karaoke. Devuelve si quedó
/// abierto; lo que se oiga se cuenta con [`voice`].
#[allow(dead_code)] // lo conecta quien tiene el micrófono
pub(crate) fn on_mic(f: Mic) {
    MIC.set(Some(f));
}

fn mic(on: bool) -> bool {
    MIC.get().is_some_and(|f| f(on))
}

/// Un trozo de voz: su volumen, de 0 a 1, y su nota en hercios, si se sabe.
/// Desde cualquier hilo.
#[allow(dead_code)] // lo conecta quien tiene el micrófono
pub(crate) fn voice(level: f32, pitch: Option<f32>) {
    let _ = slint::invoke_from_event_loop(move || with(move |m| m.sing(level, pitch)));
}

fn ms(at: u64) -> i32 {
    at.min(i32::MAX as u64) as i32
}

/// Pone filas nuevas tocando solo las que cambian: las demás ni se vuelven a
/// dibujar ni pierden el foco.
pub(super) fn refresh<T: Clone + PartialEq + 'static>(model: &VecModel<T>, new: Vec<T>) {
    let mut same = new.iter().zip(model.iter());
    let head = same.position(|(new, old)| *new != old);
    let head = head.unwrap_or(new.len().min(model.row_count()));
    while model.row_count() > new.len() {
        model.remove(head);
    }
    let more = new.len() - model.row_count();
    for (i, row) in new.into_iter().enumerate().skip(head) {
        if i < head + more {
            model.insert(i, row);
        } else if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
}

impl Music {
    /// ¿Hay alguien leyendo la letra?
    fn reading(&self) -> bool {
        let here = |g: &crate::Lily<'_>| {
            g.get_cinema() || (g.get_opened() && matches!(g.get_page(), 6 | 7 | 13))
        };
        (self.on_screen() && self.lily(false, here)) || (self.desk_on() && self.engine.is_some())
    }

    /// Por dónde va lo cantado, con el ajuste del usuario.
    fn sung(&self) -> u64 {
        self.position()
            .saturating_add_signed(i64::from(self.shift()))
    }

    /// Lo que se adelanta la letra: el ajuste de siempre y el de esta canción.
    fn shift(&self) -> i32 {
        self.prefs.offset.saturating_add(self.words.sheet.offset_ms)
    }

    /// Adelanta o atrasa la letra de esta canción; 0 quita todo el ajuste.
    fn shift_by(&mut self, n: i32) {
        let Some(track) = self.now.clone().filter(|_| !self.veiled()) else {
            return;
        };
        let mut mine = 0;
        if n == 0 {
            self.prefs.offset = 0;
            self.keep();
        } else {
            mine = self.words.sheet.offset_ms.saturating_add(n);
            mine = mine.clamp(-MAX_OFFSET, MAX_OFFSET);
        }
        self.words.sheet.offset_ms = mine;
        self.show_shift();
        self.verse(true);
        let set = Cmd::LyricsSet {
            song: track.into(),
            offset_ms: Some(mine),
            synced: None,
            plain: None,
            translation: None,
        };
        self.ask(set, |m, answer| {
            if let Err(fault) = answer {
                m.say(&explain(&fault));
            }
        });
    }

    fn show_shift(&self) {
        let shift = self.shift();
        self.main(|g| g.set_offset(shift));
    }

    /// Lo que falta, a la velocidad de ahora, para que la letra llegue a `when`.
    fn until(&self, when: u64) -> u64 {
        let left = when.saturating_sub(self.sung()) as f32;
        (left / self.speed.max(0.1)) as u64 + 12
    }

    /// Cambió la canción.
    pub(super) fn words_reset(&mut self) {
        // El resultado de la que se cantó sigue a la vista.
        if self.words.score.is_some() {
            self.stop_singing();
        }
        self.words = Words {
            edit: self.words.edit.take(),
            ..Default::default()
        };
        self.timers.verse.stop();
        self.show_shift();
        self.main(|g| {
            g.set_lyrics(SharedString::new());
            g.set_lyrics_note(SharedString::new());
            g.set_verses(Default::default());
            g.set_verse_times(Default::default());
            g.set_lines(Default::default());
            g.set_rows(Default::default());
            g.set_line_index(-1);
            g.set_word(-1);
            g.set_next_at(-1);
            g.set_resting(false);
            g.set_peaks(Default::default());
            g.set_bpm(0);
        });
        self.show_notes();
        if self.reading() {
            self.fetch_words();
        }
    }

    pub(super) fn fetch_words(&mut self) {
        let Some(track) = self.now.clone() else {
            return;
        };
        let of = (track.source, track.id.clone());
        let have = self.words.of.as_ref() == Some(&of) || self.words.sheet.edited;
        if self.fake || have {
            return;
        }
        if self.veiled() {
            return self.words_note(t!("La letra sale cuando acabe la adivinanza."));
        }
        if track.source == Source::Radio {
            return self.words_note(t!("Una emisora no trae letra."));
        }
        self.words.of = Some(of.clone());
        self.words.busy = true;
        self.words_note(t!("Buscando la letra…"));
        let song = Song::from(track);
        self.ask(Cmd::LyricsGet { song }, move |m, answer| {
            if m.words.of.as_ref() != Some(&of) {
                return;
            }
            m.words.busy = false;
            if m.words.sheet.edited {
                // Mientras llegaba, el usuario puso la suya.
                return;
            }
            match answer {
                Ok(Answer::Sheet(sheet)) => m.words_here(sheet),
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

    fn words_here(&mut self, sheet: Sheet) {
        self.words.lines = dl_music::lrc(&sheet.synced);
        self.words.shown = None;
        let lines = &self.words.lines;
        let verses: Vec<SharedString> = lines.iter().map(|l| l.text.as_str().into()).collect();
        let times: Vec<i32> = lines.iter().map(|l| ms(l.at)).collect();
        let rows: Vec<LilyVerse> = lines
            .iter()
            .zip(verse_fx::notes(lines, &sheet.translation))
            .map(|(line, note)| {
                let words: Vec<SharedString> =
                    line.text.split_whitespace().map(Into::into).collect();
                LilyVerse {
                    words: ModelRc::new(VecModel::from(words)),
                    note: plain(&note, 300).into(),
                }
            })
            .collect();
        // Sin tiempos se lee entera; llega de la red, así que con un tope.
        let text: String = sheet
            .plain
            .lines()
            .take(400)
            .map(|line| plain(line, 300))
            .collect::<Vec<_>>()
            .join("\n");
        let note = match (sheet.instrumental, times.is_empty(), text.is_empty()) {
            (true, ..) => t!("Es instrumental: solo música."),
            (_, true, true) => t!("Nadie ha escrito la letra de esta canción todavía."),
            _ => "",
        };
        self.words.sheet = sheet;
        self.show_shift();
        self.main(|g| {
            g.set_verses(ModelRc::new(VecModel::from(verses)));
            g.set_verse_times(ModelRc::new(VecModel::from(times)));
            g.set_lines(ModelRc::new(VecModel::from(rows)));
            g.set_lyrics(text.into());
            g.set_lyrics_note(note.into());
        });
        self.show_notes();
        self.verse(true);
    }

    /// ¿Tiene traducción la letra puesta? En el editor manda él.
    fn show_notes(&self) {
        if self.words.edit.is_none() {
            self.main(|g| g.set_has_notes(g.get_lines().iter().any(|l| !l.note.is_empty())));
        }
    }

    /// La letra inventada de la app falsa.
    #[cfg(feature = "mock")]
    pub(super) fn sample_words(&mut self, synced: &str, translation: &str) {
        self.words.of = self.now.as_ref().map(|t| (t.source, t.id.clone()));
        self.words_here(Sheet {
            synced: synced.into(),
            translation: translation.into(),
            ..Default::default()
        });
    }

    /// Pone el verso que toca y se cita para el siguiente.
    pub(super) fn verse(&mut self, force: bool) {
        self.timers.verse.stop();
        self.look();
        self.tend_singing();
        let reading = self.reading();
        if force && reading && self.engine.is_some() {
            self.fetch_words();
        }
        if force {
            self.follow_draft();
        }
        if self.words.lines.is_empty() || !reading {
            self.words.next.stop();
            return self.tend_desk();
        }
        let at = self.sung();
        let line = dl_music::current(&self.words.lines, at);
        if force || line != self.words.shown {
            let rows = line.map_or_else(Vec::new, |i| dl_music::rows(&self.words.lines, i, WIDTH));
            self.words.ends = rows.last().map(|r| r.to);
            self.words.shown = line;
            let parts = rows.iter().map(|r| (r.text.as_str(), r.from, r.to));
            self.words.spoken = verse_fx::words(parts);
            let next = self.words.lines.get(line.map_or(0, |i| i + 1));
            let next = next.map_or(-1, |l| ms(l.at));
            let rows: Vec<KaraokeRow> = rows
                .into_iter()
                .map(|r| KaraokeRow {
                    text: r.text.into(),
                    from: ms(r.from),
                    to: ms(r.to),
                })
                .collect();
            let word = verse_fx::singing(&self.words.spoken, at);
            self.main(|g| {
                // Antes que la línea: si no, brilla un momento la que no es.
                g.set_word(word);
                g.set_line_index(line.map_or(-1, |i| i as i32));
                g.set_rows(ModelRc::new(VecModel::from(rows)));
                g.set_next_at(next);
            });
        }
        let resting = dl_music::pause(&self.words.lines, at).is_some();
        self.main(|g| {
            g.set_resting(resting);
            g.set_clock(ms(at));
            g.set_sync(g.get_sync().wrapping_add(1));
        });
        self.judge(at);
        self.tend_desk();
        self.speak();
        if !self.playing {
            return;
        }
        // Lo primero que pase: acabar este verso o empezar el siguiente.
        let next = self.words.lines.iter().map(|l| l.at).find(|t| *t > at);
        let ends = self.words.ends.filter(|t| *t > at);
        if let Some(when) = next.into_iter().chain(ends).min() {
            later(&self.timers.verse, self.until(when), |m| m.verse(false));
        }
    }

    /// La palabra que se canta, y la cita para la siguiente. Entre una y otra
    /// no se despierta nadie.
    fn speak(&mut self) {
        self.words.next.stop();
        // El modo cine y la página de la letra van por renglones.
        if !(self.staged() || self.has_desk()) {
            return;
        }
        let at = self.sung();
        let word = verse_fx::singing(&self.words.spoken, at);
        self.main(|g| g.set_word(word));
        self.mirror();
        if self.playing
            && let Some(when) = verse_fx::next_word(&self.words.spoken, at)
        {
            later(&self.words.next, self.until(when), Self::speak);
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

    /// Las órdenes de la letra. `false`: no es de aquí.
    pub(super) fn words_act(&mut self, name: &str, n: i32, text: &str) -> bool {
        match name {
            "verse-style" => {
                self.prefs.verse_style = n.clamp(0, 4) as u8;
                self.keep();
                self.mirror();
            }
            "translate" => {
                self.prefs.translate = n == 1;
                self.keep();
                self.mirror();
            }
            "offset" => self.shift_by(n),
            // El verso pulsado, con el ajuste de la letra descontado.
            "at" => self.seek((i64::from(n) - i64::from(self.shift())).max(0) as u64),
            "mic" | "sing-again" => self.start_singing(),
            "sing-close" => self.stop_singing(),
            "edit" if n == 1 => self.open_editor(),
            "edit" => self.close_editor(),
            name if name.starts_with("draft-") => self.draft_act(name, n, text),
            _ => return false,
        }
        true
    }
}

// ------------------------------------------------------------------ editor

impl Music {
    fn open_editor(&mut self) {
        let Some(track) = self.now.clone().filter(|_| !self.veiled()) else {
            return;
        };
        if track.source == Source::Radio {
            return self.say(t!("Una emisora no trae letra."));
        }
        if self.words.busy {
            return self.say(t!("Un momento: aún se está buscando la letra."));
        }
        let sheet = &self.words.sheet;
        let draft = Draft::new(&sheet.synced, &sheet.plain, &sheet.translation);
        let at = draft.sounding(self.sung()).unwrap_or(0);
        let song = if track.artist.is_empty() {
            track.title.clone()
        } else {
            format!("{} · {}", track.title, track.artist)
        };
        let rows = Rc::new(VecModel::default());
        self.main(|g| {
            g.set_draft_own(sheet.edited);
            g.set_draft_song(song.into());
            g.set_draft_text(SharedString::new());
            g.set_draft(ModelRc::from(rows.clone()));
        });
        self.words.edit = Some(Edit {
            track,
            draft,
            rows,
            next: Timer::default(),
        });
        self.show_draft(Some(at));
        // Lo último: con el borrador vacío, el editor se abre para pegarlo.
        self.main(|g| g.set_editing(true));
    }

    fn close_editor(&mut self) {
        self.words.edit = None;
        self.main(|g| {
            g.set_editing(false);
            g.set_draft(Default::default());
            g.set_draft_text(SharedString::new());
        });
        self.show_notes();
        self.verse(true);
    }

    fn draft_act(&mut self, name: &str, n: i32, text: &str) {
        let (at, away) = (self.sung(), self.draft_away());
        let picked = self.lily(0, |g| g.get_draft_at()).max(0) as usize;
        let i = usize::try_from(n).unwrap_or(usize::MAX);
        let Some(edit) = &mut self.words.edit else {
            return;
        };
        let draft = &mut edit.draft;
        let mut to = None;
        match name {
            // Con otra canción no se sabe cuándo empieza nada.
            "draft-mark" if away => return,
            "draft-mark" => to = Some(draft.mark(i, at)),
            "draft-nudge" => {
                let one = (text != "all").then_some(picked);
                draft.nudge(one, i64::from(n.clamp(-60_000, 60_000)));
            }
            "draft-write" => draft.write(i, false, text),
            "draft-note" => draft.write(i, true, text),
            "draft-insert" => {
                draft.insert(i);
                to = Some(i.saturating_add(1));
            }
            "draft-remove" => draft.remove(i),
            "draft-spread" => draft.spread(),
            "draft-undo" => draft.undo(),
            "draft-read" => draft.read(text),
            "draft-whole" => {
                let text = draft.whole();
                return self.main(|g| g.set_draft_text(text.into()));
            }
            "draft-play" => {
                let track = edit.track.clone();
                return self.play_track(track, 0);
            }
            "draft-save" => return self.save_draft(),
            "draft-restore" => return self.put_sheet(Sheet::default()),
            _ => return,
        }
        self.show_draft(to);
    }

    /// Suena otra canción que la que se corrige.
    fn draft_away(&self) -> bool {
        let now = self.now.as_ref();
        let edit = self.words.edit.as_ref();
        edit.is_some_and(|e| !now.is_some_and(|now| now.same(&e.track)))
    }

    /// Pone en la ventana lo que cambió del borrador, y elige la línea `to`.
    fn show_draft(&mut self, to: Option<usize>) {
        let Some(edit) = &self.words.edit else {
            return;
        };
        let draft = &edit.draft;
        let row = |(verse, state): (&verse_fx::Verse, i32)| LilyDraft {
            at: verse.at.map_or(-1, ms),
            text: verse.text.as_str().into(),
            note: verse.note.as_str().into(),
            state,
        };
        refresh(
            &edit.rows,
            draft.verses.iter().zip(draft.states()).map(row).collect(),
        );
        let last = draft.verses.len() as i32 - 1;
        self.main(|g| {
            let to = to.map_or(g.get_draft_at(), |to| to.min(1_000) as i32);
            g.set_draft_at(to.min(last).max(0));
            g.set_draft_missing(draft.missing() as i32);
            g.set_draft_undo(draft.can_undo());
        });
        self.follow_draft();
    }

    /// La línea del borrador que suena, y la cita para la siguiente.
    fn follow_draft(&mut self) {
        let Some(edit) = &self.words.edit else {
            return;
        };
        edit.next.stop();
        let (at, away) = (self.sung(), self.draft_away());
        let sounds = edit.draft.sounding(at).filter(|_| !away);
        self.main(|g| {
            g.set_draft_now(sounds.map_or(-1, |i| i as i32));
            g.set_draft_away(away);
        });
        let times = edit.draft.verses.iter().filter_map(|v| v.at);
        if self.playing
            && !away
            && self.staged()
            && let Some(when) = times.filter(|t| *t > at).min()
        {
            later(&edit.next, self.until(when), Self::follow_draft);
        }
    }

    /// Guarda la letra corregida. A medias, reparte las líneas que faltan; sin
    /// ninguna marcada, es solo el texto.
    fn save_draft(&mut self) {
        let Some(Edit { draft, .. }) = &mut self.words.edit else {
            return;
        };
        if (1..draft.verses.len()).contains(&draft.missing()) {
            draft.spread();
        }
        let sheet = Sheet {
            synced: draft.synced().unwrap_or_default(),
            plain: draft.plain(),
            translation: draft.translation(),
            ..Default::default()
        };
        self.put_sheet(sheet);
    }

    /// El motor guarda la letra corregida, suene o no esa canción; vacía,
    /// devuelve la original. El editor no se cierra hasta que está guardada.
    fn put_sheet(&mut self, sheet: Sheet) {
        let Some(track) = self.words.edit.as_ref().map(|e| e.track.clone()) else {
            return;
        };
        let set = Cmd::LyricsSet {
            song: track.clone().into(),
            offset_ms: None,
            synced: Some(sheet.synced),
            plain: Some(sheet.plain),
            translation: Some(sheet.translation),
        };
        self.ask(set, move |m, answer| match answer {
            Ok(Answer::Sheet(sheet)) => {
                m.close_editor();
                if m.now.as_ref().is_some_and(|now| now.same(&track)) {
                    m.words_here(sheet);
                }
                m.say(t!("Letra guardada."));
            }
            Ok(_) => {}
            Err(fault) => m.say(&explain(&fault)),
        });
    }
}

// ----------------------------------------------------------------- karaoke

impl Music {
    /// El karaoke está delante y con música: solo así se abre el micrófono. En
    /// pausa, se cierra con el motor.
    fn singing_here(&self) -> bool {
        self.engine.is_some()
            && self.lily(false, |g| g.get_seen() && g.get_cinema() && g.get_karaoke())
    }

    /// Cuenta desde aquí; con el resultado delante, desde el principio.
    fn start_singing(&mut self) {
        if !self.singing_here() || self.words.is_empty() || self.words.score.is_some() {
            return;
        }
        if !mic(true) {
            return self.say(t!("No se pudo abrir el micrófono."));
        }
        let again = self.lily(false, |g| g.get_sing_state() == 2);
        self.words.score = Some(Score {
            game: Karaoke::default(),
            moved: Instant::now(),
            end: Timer::default(),
        });
        self.main(|g| {
            g.set_voice(0.);
            g.set_points(0);
            g.set_streak(0);
            g.set_best_streak(0);
            g.set_lines_sung(0);
            g.set_lines_good(0);
            g.set_unheard(false);
            g.set_sing_state(1);
        });
        if again {
            self.seek(0);
            if !self.playing {
                self.play();
            }
        }
        self.verse(true);
    }

    pub(super) fn tend_singing(&mut self) {
        let open = self.lily(false, |g| g.get_cinema() && g.get_karaoke());
        if !open || (self.words.score.is_some() && !self.singing_here()) {
            self.stop_singing();
        }
    }

    pub(super) fn stop_singing(&mut self) {
        if self.words.score.take().is_some() {
            mic(false);
        }
        self.main(|g| g.set_sing_state(0));
    }

    fn sing(&mut self, level: f32, pitch: Option<f32>) {
        let (at, playing) = (self.sung(), self.playing);
        let Some(score) = &mut self.words.score else {
            return;
        };
        if playing {
            score.game.hear(Voice { at, level, pitch });
        }
        if score.moved.elapsed().as_millis() < METER {
            return;
        }
        score.moved = Instant::now();
        // En doce pasos: menos que eso no se ve y repinta igual.
        let voice = (score.game.over_noise(level) * 12.).round() / 12.;
        self.main(|g| g.set_voice(voice));
    }

    /// Puntúa la línea que acaba y empieza a oír la que toca.
    fn judge(&mut self, at: u64) {
        let Words {
            lines,
            shown,
            ends,
            spoken,
            score: Some(score),
            ..
        } = &mut self.words
        else {
            return;
        };
        let verdict = score.game.follow(*shown, spoken, at);
        let last = lines.iter().rposition(|l| !l.text.is_empty());
        let over = *shown >= last && ends.is_none_or(|t| at >= t);
        if over && score.game.lines > 0 && !score.end.running() {
            later(&score.end, APPLAUSE, Self::finish_singing);
        }
        let (Some(verdict), Some(Score { game, .. })) = (verdict, &self.words.score) else {
            return;
        };
        self.main(|g| {
            g.set_line_points(verdict.points as i32);
            g.set_line_grade(verdict.grade);
            g.set_points(game.total as i32);
            g.set_streak(game.streak as i32);
            g.set_best_streak(game.best as i32);
            g.set_lines_good(game.good as i32);
            g.set_unheard(game.mute >= 2);
            // La última: es la que enseña la nota.
            g.set_lines_sung(game.lines as i32);
        });
    }

    /// Se acabó la letra: fuera el micrófono, y las estrellas.
    fn finish_singing(&mut self) {
        let Some(Score { game, .. }) = self.words.score.take() else {
            return;
        };
        mic(false);
        self.main(|g| {
            g.set_stars(game.stars());
            g.set_unheard(game.total == 0);
            g.set_sing_state(2);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::refresh;
    use slint::{Model, VecModel};

    #[test]
    fn only_the_rows_that_change_are_touched() {
        let model = VecModel::from(vec![1, 2, 3]);
        for new in [
            vec![1, 9, 2, 3],
            vec![9, 2, 3],
            vec![9, 2, 4],
            vec![],
            vec![5, 6],
            vec![5, 6],
            vec![7],
        ] {
            refresh(&model, new.clone());
            assert_eq!(model.iter().collect::<Vec<_>>(), new);
        }
    }
}
