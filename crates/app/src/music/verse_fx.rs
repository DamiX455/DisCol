//! Lo que hace la letra: a qué palabra le toca, cuánto laten los bordes, el
//! aspecto de cada género, los puntos del karaoke y el editor de letra y
//! tiempo. Solo cuentas, sin nada de la app, para poder probarlas aparte.

use dl_music::{Line, lrc};

// ---------------------------------------------------------------- palabras

/// Una palabra de la línea que suena y cuándo se canta, en milisegundos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Word {
    pub text: String,
    pub from: u64,
    pub to: u64,
}

/// Reparte renglones del karaoke (texto, desde, hasta) en palabras. Cada una
/// dura según sus letras, y las muy cortas nunca pasan volando.
pub(super) fn words<'a>(rows: impl IntoIterator<Item = (&'a str, u64, u64)>) -> Vec<Word> {
    let weight = |w: &str| 2 + w.chars().filter(|c| c.is_alphanumeric()).count() as u64;
    let mut out = Vec::new();
    for (text, from, to) in rows {
        let total = text.split_whitespace().map(weight).sum::<u64>().max(1);
        let (span, mut past) = (to.saturating_sub(from), 0);
        for word in text.split_whitespace() {
            let start = from + span * past / total;
            past += weight(word);
            out.push(Word {
                text: word.into(),
                from: start,
                to: from + span * past / total,
            });
        }
    }
    out
}

/// La palabra que se canta en `ms`: −1 antes de la primera, y tantas como
/// haya cuando se acaban.
pub(super) fn singing(words: &[Word], ms: u64) -> i32 {
    match words.last() {
        Some(last) if ms < last.to => words.partition_point(|w| w.from <= ms) as i32 - 1,
        _ => words.len() as i32,
    }
}

/// Cuándo cambia la palabra, para dormir hasta entonces.
pub(super) fn next_word(words: &[Word], ms: u64) -> Option<u64> {
    let end = words.last().map(|w| w.to);
    words.iter().map(|w| w.from).chain(end).find(|t| *t > ms)
}

/// La traducción de cada línea: la que empieza a la vez, o en orden si no trae
/// tiempos.
pub(super) fn notes(lines: &[Line], translation: &str) -> Vec<String> {
    let timed = lrc(translation);
    let mut rest = translation.lines();
    let note = |line: &Line| match timed.is_empty() {
        true => rest.next().map(str::to_owned),
        false => timed
            .iter()
            .find(|n| n.at == line.at)
            .map(|n| n.text.clone()),
    };
    lines
        .iter()
        .map(note)
        .map(Option::unwrap_or_default)
        .collect()
}

// ------------------------------------------------------------------ latido

/// El latido de los bordes, a partir de los graves. Nunca destella: entre dos
/// subidas pasa siempre más de un tercio de segundo, y baja despacio.
#[derive(Default)]
pub(super) struct Pulse {
    level: f32,
    /// Lo que suenan los graves de media, y los de antes: un golpe sobresale
    /// de los dos.
    usual: f32,
    before: f32,
    rising: f32,
    rose: Option<u64>,
    at: u64,
}

impl Pulse {
    /// Tres subidas por segundo como mucho, y un poco de margen.
    const GAP: u64 = 350;

    /// Los graves de ahora, de 0 a 1, y la hora en milisegundos. Devuelve el
    /// nivel en pasos de 1/16: menos que eso no se ve y repinta igual.
    pub fn step(&mut self, bass: f32, now: u64) -> f32 {
        let bass = if bass.is_finite() {
            bass.clamp(0., 1.)
        } else {
            0.
        };
        let past = now.saturating_sub(self.at).min(400) as f32;
        self.at = now;
        let hit = bass - self.usual;
        self.usual += hit * (past / 1200.).min(1.);
        let grows = bass > std::mem::replace(&mut self.before, bass) + 0.04;
        let ready = self.rose.is_none_or(|t| now.saturating_sub(t) >= Self::GAP);
        let next = (0.35 + hit * 1.8).min(1.);
        if grows && hit > 0.05 && bass > 0.15 && ready && next > self.level {
            self.rose = Some(now);
            self.rising = next;
        }
        if self.rising > self.level {
            // Sube en dos pasos: un golpe blando, no un fogonazo.
            self.level = self.rising.min(self.level + 0.55);
        } else {
            self.rising = 0.;
            self.level *= (-past / 380.).exp();
        }
        (self.level * 16.).round() / 16.
    }
}

// ------------------------------------------------------------------ género

/// El aspecto de un género. Cambia el color, el ritmo y el grosor; el tamaño y
/// el contraste no, que son los que hacen falta para leer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Feel {
    /// Grosor de la letra, de 700 a 900.
    pub weight: i32,
    /// Viveza del color; 1 es la de la carátula.
    pub vivid: f32,
    /// Cuánto crece la palabra que suena, y lo que tarda (ms).
    pub grow: f32,
    pub pace: i32,
    /// Fuerza del latido y velocidad del fondo.
    pub beat: f32,
    pub drift: f32,
}

impl Feel {
    /// Sin género, o con el ajuste apagado.
    pub const PLAIN: Self = Self {
        weight: 800,
        vivid: 1.,
        grow: 1.06,
        pace: 460,
        beat: 0.75,
        drift: 1.,
    };

    pub fn of(genre: &str) -> Self {
        // «Música clásica» es «musica-clasica», y «Hip Hop», «hip-hop».
        let genre = genre.to_lowercase().replace('á', "a").replace('ú', "u");
        let genre = genre.replace(' ', "-");
        let any = |words: &[&str]| words.iter().any(|w| genre.contains(w));
        // El orden importa: «lo-fi house» es antes tranquilo que electrónico.
        if any(&[
            "lofi", "lo-fi", "chill", "ambient", "balad", "ballad", "acoust", "acust", "folk",
            "jazz", "blues", "soul", "piano", "clasic", "classic", "orquest", "orchest", "bolero",
            "sleep", "study", "new-age",
        ]) && !any(&["rock"])
        {
            Self {
                weight: 700,
                vivid: 0.86,
                grow: 1.045,
                pace: 640,
                beat: 0.45,
                drift: 0.6,
            }
        } else if any(&[
            "reggae", "regga", "salsa", "cumbia", "tropical", "latin", "bachata", "merengue",
            "vallenat", "samba", "afro", "mambo", "champeta", "funk", "disco",
        ]) {
            Self {
                vivid: 1.14,
                grow: 1.08,
                pace: 420,
                beat: 0.9,
                drift: 1.2,
                ..Self::PLAIN
            }
        } else if any(&[
            "electr",
            "house",
            "techno",
            "edm",
            "dance",
            "dubstep",
            "trance",
            "drum",
            "synth",
            "hyperpop",
            "rave",
            "jungle",
            "breakbeat",
        ]) {
            Self {
                vivid: 1.2,
                grow: 1.07,
                pace: 360,
                beat: 1.,
                drift: 1.5,
                ..Self::PLAIN
            }
        } else if any(&["rock", "metal", "punk", "grunge", "hardcore", "industrial"]) {
            Self {
                weight: 900,
                vivid: 1.05,
                grow: 1.05,
                pace: 300,
                beat: 0.9,
                drift: 1.1,
            }
        } else if any(&["hip-hop", "hiphop", "rap", "trap", "drill", "urban"]) {
            Self {
                weight: 900,
                vivid: 0.96,
                grow: 1.05,
                pace: 240,
                beat: 0.85,
                drift: 0.9,
            }
        } else {
            Self::PLAIN
        }
    }
}

// ----------------------------------------------------------------- karaoke

/// Un trozo de voz: por dónde va la canción (ms), su volumen de 0 a 1 y, si se
/// sabe, su nota en hercios.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Voice {
    pub at: u64,
    pub level: f32,
    pub pitch: Option<f32>,
}

/// Cómo fue una línea: puntos de 0 a 100 y nota de 0 a 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Verdict {
    pub points: u32,
    pub grade: i32,
}

/// Los puntos del karaoke. La letra no trae la melodía, así que no se finge
/// que se mide la afinación: cuenta cantar cada palabra cuando toca y, si se
/// conoce la nota, sostenerla sin temblar.
#[derive(Default)]
pub(super) struct Karaoke {
    /// La línea que suena, y lo que falta por cantar de ella.
    line: Option<usize>,
    words: Vec<Word>,
    /// Milisegundos cantados dentro de cada palabra.
    sung: Vec<u64>,
    /// Voz con nota, y cuánta de ella fue firme.
    noted: u64,
    firm: u64,
    last: Option<Voice>,
    /// Lo que se oye sin cantar: un ventilador no puntúa.
    noise: Option<f32>,
    pub total: u32,
    pub streak: u32,
    pub best: u32,
    pub lines: u32,
    pub good: u32,
    sum: u32,
    /// Líneas seguidas sin oír nada.
    pub mute: u32,
}

impl Karaoke {
    /// Lo que se puede uno adelantar o atrasar sin perder puntos.
    const GRACE: u64 = 130;

    /// Sigue a la letra: puntúa la línea que acaba y empieza la que toca, sin
    /// las palabras que ya pasaron. Lo que queda a medias al saltar a otro
    /// sitio de la canción no cuenta.
    pub fn follow(&mut self, line: Option<usize>, words: &[Word], at: u64) -> Option<Verdict> {
        let end = self.words.last().map(|w| w.to);
        let ended = end.is_some_and(|end| (end..end + 1_000).contains(&at));
        let verdict = if ended { self.close() } else { None };
        if self.line != line {
            self.line = line;
            let left = words.iter().filter(|w| w.from + Self::GRACE >= at);
            self.start(left.cloned().collect());
        }
        verdict
    }

    fn start(&mut self, words: Vec<Word>) {
        self.sung = vec![0; words.len()];
        self.words = words;
        (self.noted, self.firm) = (0, 0);
    }

    /// Lo que se canta por encima del ruido, de 0 a 1: para el medidor.
    pub fn over_noise(&self, level: f32) -> f32 {
        ((level - self.noise.unwrap_or(level) - 0.05) * 1.6).clamp(0., 1.)
    }

    pub fn hear(&mut self, voice: Voice) {
        let level = if voice.level.is_finite() {
            voice.level.clamp(0., 1.)
        } else {
            0.
        };
        let noise = self.noise.unwrap_or(level);
        // Baja al momento y sube muy despacio: cantar no cuenta como ruido.
        self.noise = Some(if level < noise {
            level
        } else {
            noise + (level - noise) * 0.0015
        });
        let before = self.last.replace(voice);
        let Some(before) = before.filter(|b| b.at < voice.at) else {
            return;
        };
        if self.over_noise(level) <= 0. {
            return;
        }
        // Si se perdió un trozo, no se inventa lo de en medio.
        let from = before.at.max(voice.at.saturating_sub(120));
        for (word, sung) in self.words.iter().zip(&mut self.sung) {
            let start = word.from.saturating_sub(Self::GRACE).max(from);
            let end = (word.to + Self::GRACE).min(voice.at);
            *sung += end.saturating_sub(start);
        }
        if let (Some(a), Some(b)) = (before.pitch, voice.pitch)
            && a > 0.
            && b > 0.
        {
            self.noted += voice.at - from;
            if (12. * (b / a).log2()).abs() < 0.7 {
                self.firm += voice.at - from;
            }
        }
    }

    /// Acaba la línea. `None` si no había nada que cantar.
    fn close(&mut self) -> Option<Verdict> {
        let words = std::mem::take(&mut self.words);
        let sung = std::mem::take(&mut self.sung);
        let long = |w: &Word| w.to.saturating_sub(w.from).max(1);
        let whole: u64 = words.iter().map(long).sum();
        if words.is_empty() {
            return None;
        }
        // Con seis décimas partes de la palabra cantadas ya vale entera.
        let hit: f32 = words
            .iter()
            .zip(&sung)
            .map(|(w, sung)| (*sung as f32 / (long(w) as f32 * 0.6)).min(1.) * long(w) as f32)
            .sum::<f32>()
            / whole as f32;
        let firm = if self.noted > 300 {
            0.8 + 0.2 * (self.firm as f32 / self.noted as f32)
        } else {
            1.
        };
        let points = (hit * firm * 100.).round() as u32;
        let grade = match points {
            90.. => 3,
            70.. => 2,
            35.. => 1,
            _ => 0,
        };
        self.mute = if points == 0 { self.mute + 1 } else { 0 };
        self.streak = if grade >= 2 { self.streak + 1 } else { 0 };
        self.best = self.best.max(self.streak);
        self.lines += 1;
        self.good += u32::from(grade >= 2);
        self.sum += points;
        // Cada línea buena seguida suma un 10 % más, hasta la mitad.
        self.total += points * (10 + self.streak.saturating_sub(1).min(5)) / 10;
        Some(Verdict { points, grade })
    }

    /// Estrellas del final, de 0 a 5.
    pub fn stars(&self) -> i32 {
        let mean = self.sum / self.lines.max(1);
        match mean {
            88.. => 5,
            72.. => 4,
            52.. => 3,
            30.. => 2,
            1.. => 1,
            _ => 0,
        }
    }
}

// ------------------------------------------------------------------ editor

/// Una línea del editor; sin tiempo, si aún no se marcó.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Verse {
    pub at: Option<u64>,
    pub text: String,
    /// Su traducción, si la hay.
    pub note: String,
    /// Momento de cada palabra y byte donde empieza, si la letra los traía.
    words: Vec<(u64, usize)>,
}

/// La letra mientras se corrige.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Draft {
    pub verses: Vec<Verse>,
    past: Vec<Vec<Verse>>,
    /// Lo último fue escribir en esta línea (o en su traducción).
    typing: Option<(usize, bool)>,
}

/// Lo que admite el lector de letras.
const MAX_VERSES: usize = 512;
const MAX_TEXT: usize = 256;

/// Una línea sin nada que el formato pudiera tomar por una marca de tiempo.
fn tidy(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '[' => '(',
            ']' => ')',
            '<' => '‹',
            '>' => '›',
            c => c,
        })
        .take(MAX_TEXT)
        .collect::<String>()
        .trim()
        .into()
}

/// `01:04.25`, como se guarda.
fn stamp(ms: u64) -> String {
    let hundredths = ms / 10;
    let (m, s) = (hundredths / 6000, hundredths / 100 % 60);
    format!("{m:02}:{s:02}.{:02}", hundredths % 100)
}

impl Verse {
    fn timed(line: Line) -> Self {
        let text = tidy(&line.text);
        Self {
            at: Some(line.at),
            // Si cambia una letra, el sitio de las palabras ya no vale.
            words: if text == line.text {
                line.words
            } else {
                vec![]
            },
            text,
            note: String::new(),
        }
    }

    /// Las palabras se mueven con su línea.
    fn move_to(&mut self, at: u64) {
        let old = self.at.replace(at).unwrap_or(at);
        for (time, _) in &mut self.words {
            *time = (*time + at).saturating_sub(old);
        }
    }

    /// Como va en un LRC; sin marcar, solo el texto.
    fn line(&self) -> String {
        let mut out = self
            .at
            .map_or(String::new(), |at| format!("[{}]", stamp(at)));
        let mut from = 0;
        for (at, byte) in &self.words {
            out += &self.text[from..*byte];
            out += &format!("<{}>", stamp(*at));
            from = *byte;
        }
        out + &self.text[from..] + "\n"
    }
}

impl Draft {
    /// Desde lo guardado: LRC, o el texto si no tiene tiempos. La traducción va
    /// por el momento de cada línea, o en orden si no lo hay.
    pub fn new(synced: &str, plain: &str, translation: &str) -> Self {
        let lines = lrc(synced);
        let notes = notes(&lines, translation);
        let mut verses: Vec<Verse> = lines.into_iter().map(Verse::timed).collect();
        if verses.is_empty() {
            let mut notes = translation.lines();
            let line = |text| Verse {
                text: tidy(text),
                note: notes.next().map(tidy).unwrap_or_default(),
                ..Default::default()
            };
            verses = plain.lines().map(line).collect();
            verses.retain(|v| !v.text.is_empty());
            verses.truncate(MAX_VERSES);
        } else {
            for (verse, note) in verses.iter_mut().zip(notes) {
                verse.note = tidy(&note);
            }
        }
        Self {
            verses,
            ..Default::default()
        }
    }

    /// Antes de cada cambio; se puede volver hasta veinte pasos.
    fn keep(&mut self) {
        if self.past.len() == 20 {
            self.past.remove(0);
        }
        self.past.push(self.verses.clone());
        self.typing = None;
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn undo(&mut self) {
        self.typing = None;
        if let Some(old) = self.past.pop() {
            self.verses = old;
        }
    }

    /// La línea `i` empieza ahora. Devuelve la siguiente que marcar.
    pub fn mark(&mut self, i: usize, at: u64) -> usize {
        if i < self.verses.len() {
            self.keep();
            self.verses[i].move_to(at);
        }
        (i + 1).min(self.verses.len().saturating_sub(1))
    }

    /// Mueve una línea, o todas las que tienen tiempo.
    pub fn nudge(&mut self, i: Option<usize>, by: i64) {
        self.keep();
        for (n, verse) in self.verses.iter_mut().enumerate() {
            if let Some(at) = verse.at
                && i.is_none_or(|i| i == n)
            {
                verse.move_to(at.saturating_add_signed(by));
            }
        }
    }

    /// Cambia el texto de una línea, o su traducción. Lo que se teclea seguido
    /// en el mismo sitio se deshace de una vez.
    pub fn write(&mut self, i: usize, note: bool, text: &str) {
        let text = tidy(text);
        let Some(verse) = self.verses.get(i) else {
            return;
        };
        if text == *(if note { &verse.note } else { &verse.text }) {
            return;
        }
        if self.typing != Some((i, note)) {
            self.keep();
            self.typing = Some((i, note));
        }
        let verse = &mut self.verses[i];
        if note {
            verse.note = text;
        } else {
            verse.text = text;
            verse.words.clear();
        }
    }

    /// Todo el texto a la vez, para copiarlo o cambiarlo.
    pub fn whole(&self) -> String {
        self.verses.iter().map(Verse::line).collect()
    }

    /// Al revés que [`Self::whole`]. Las líneas que siguen igual conservan su
    /// traducción.
    pub fn read(&mut self, text: &str) {
        let mut verses = Vec::new();
        for line in text.lines() {
            let timed = lrc(line);
            // `[ar: …]` y parecidas no se cantan.
            let head =
                line.starts_with('[') && line.trim_end().ends_with(']') && line.contains(':');
            if timed.is_empty() && !head {
                verses.push(Verse {
                    text: tidy(line),
                    ..Default::default()
                });
            }
            verses.extend(timed.into_iter().map(Verse::timed));
        }
        verses.retain(|v| v.at.is_some() || !v.text.is_empty());
        verses.truncate(MAX_VERSES);
        if verses.iter().all(|v| v.at.is_some()) {
            verses.sort_by_key(|v| v.at);
        }
        for verse in &mut verses {
            let same = self.verses.iter().find(|old| old.text == verse.text);
            verse.note = same.map(|old| old.note.clone()).unwrap_or_default();
        }
        if verses != self.verses {
            self.keep();
            self.verses = verses;
        }
    }

    /// Una línea vacía detrás de `i`: vale para una pausa.
    pub fn insert(&mut self, i: usize) {
        if self.verses.len() < MAX_VERSES {
            self.keep();
            let i = (i + 1).min(self.verses.len());
            self.verses.insert(i, Verse::default());
        }
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.verses.len() {
            self.keep();
            self.verses.remove(i);
        }
    }

    /// Las que quedan por marcar.
    pub fn missing(&self) -> usize {
        self.verses.iter().filter(|v| v.at.is_none()).count()
    }

    /// Cómo está cada línea: 0 bien, 1 sin marcar, 2 empieza antes que alguna
    /// de las de arriba.
    pub fn states(&self) -> impl Iterator<Item = i32> {
        let mut top = 0;
        self.verses.iter().map(move |v| match v.at {
            None => 1,
            Some(at) if at < top => 2,
            Some(at) => {
                top = at;
                0
            }
        })
    }

    /// La que suena en `ms`, aunque no estén en orden.
    pub fn sounding(&self, ms: u64) -> Option<usize> {
        let begun = self
            .verses
            .iter()
            .enumerate()
            .filter_map(|(i, v)| Some((v.at?, i)));
        begun.filter(|(at, _)| *at <= ms).max().map(|(_, i)| i)
    }

    /// Reparte las que faltan entre las marcadas; las del final, cada tres
    /// segundos.
    pub fn spread(&mut self) {
        self.keep();
        let mut from = 0;
        let mut i = 0;
        while i < self.verses.len() {
            if let Some(at) = self.verses[i].at {
                from = at;
                i += 1;
                continue;
            }
            let end = (i..self.verses.len()).find(|n| self.verses[*n].at.is_some());
            let count = (end.unwrap_or(self.verses.len()) - i) as u64;
            let to = end.and_then(|n| self.verses[n].at).filter(|to| *to > from);
            let step = to.map_or(3_000, |to| (to - from) / (count + 1));
            for n in 0..count {
                self.verses[i + n as usize].at = Some(from + step * (n + 1));
            }
            i += count as usize;
        }
    }

    /// Las líneas en orden. `None` si falta alguna por marcar.
    fn timed(&self) -> Option<Vec<&Verse>> {
        let mut timed: Vec<&Verse> = self.verses.iter().collect();
        timed.sort_by_key(|v| v.at);
        (self.missing() == 0).then_some(timed)
    }

    /// Lo que se guarda. `None` si falta alguna por marcar.
    pub fn synced(&self) -> Option<String> {
        Some(self.timed()?.into_iter().map(Verse::line).collect())
    }

    /// Solo el texto, para cuando no tiene tiempos.
    pub fn plain(&self) -> String {
        let lines: Vec<&str> = self.verses.iter().map(|v| v.text.as_str()).collect();
        lines.join("\n")
    }

    /// La traducción: con los tiempos de [`Self::synced`], o una línea por cada
    /// una de [`Self::plain`]. Vacía si no hay ninguna.
    pub fn translation(&self) -> String {
        if self.verses.iter().all(|v| v.note.is_empty()) {
            return String::new();
        }
        let note = |v: &Verse| Verse {
            at: v.at,
            text: v.note.clone(),
            ..Default::default()
        };
        match self.timed() {
            Some(timed) => timed.into_iter().map(|v| note(v).line()).collect(),
            None => self.verses.iter().map(|v| v.note.clone() + "\n").collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> Vec<Word> {
        words([
            ("guardo tu voz", 1_000, 2_000),
            ("en un papel", 2_000, 3_200),
        ])
    }

    #[test]
    fn words_share_the_time_of_their_row() {
        let w = line();
        let texts: Vec<&str> = w.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["guardo", "tu", "voz", "en", "un", "papel"]);
        assert_eq!(
            (w[0].from, w[2].to, w[3].from, w[5].to),
            (1_000, 2_000, 2_000, 3_200)
        );
        assert!(w.windows(2).all(|p| p[0].to == p[1].from));
        // La larga dura más, y la corta no pasa volando.
        let long = |w: &Word| w.to - w.from;
        assert!(long(&w[0]) > long(&w[2]) && long(&w[1]) > 200);
        assert!(words([("   ", 0, 10)]).is_empty());
    }

    #[test]
    fn the_word_that_sounds() {
        let w = line();
        assert_eq!(singing(&w, 0), -1);
        assert_eq!(singing(&w, 1_000), 0);
        assert_eq!(singing(&w, 3_199), 5);
        assert_eq!(singing(&w, 3_200), 6);
        assert_eq!(singing(&[], 5), 0);
        assert_eq!(next_word(&w, 0), Some(1_000));
        assert_eq!(next_word(&w, 2_999), Some(3_200));
        assert_eq!(next_word(&w, 3_200), None);
    }

    /// Las veces que sube el nivel en cada segundo, con avisos cada 100 ms.
    fn rises(bass: impl Fn(u64) -> f32) -> usize {
        let mut pulse = Pulse::default();
        let mut up = Vec::new();
        let (mut last, mut climbing) = (0., false);
        for t in (0..20_000).step_by(100) {
            let level = pulse.step(bass(t), t);
            assert!((0. ..=1.).contains(&level));
            if level > last && !climbing {
                up.push(t);
            }
            climbing = level > last;
            last = level;
        }
        up.iter()
            .map(|t| up.iter().filter(|u| (*t..t + 1_000).contains(*u)).count())
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn edges_never_flash() {
        // Un golpe cada 200 ms, uno cada 100 y ruido: tres por segundo o menos.
        assert!((1..=3).contains(&rises(|t| if t % 200 == 0 { 0.95 } else { 0.05 })));
        assert!((1..=3).contains(&rises(|t| if t / 100 % 2 == 0 { 1. } else { 0. })));
        assert!(rises(|t| (t * 7_919 % 101) as f32 / 101.) <= 3);
        // Dos golpes por segundo se notan los dos.
        assert_eq!(rises(|t| if t % 500 == 0 { 0.9 } else { 0.2 }), 2);
        // El silencio y un zumbido seguido no laten.
        assert_eq!(rises(|_| 0.), 0);
        assert!(rises(|_| 0.8) <= 1);
        let mut pulse = Pulse::default();
        assert_eq!(pulse.step(f32::NAN, 0), 0.);
    }

    #[test]
    fn every_genre_stays_readable() {
        let calm = Feel::of("Balada");
        let loud = Feel::of("Heavy Metal");
        assert!(calm.weight < loud.weight && calm.beat < loud.beat && calm.pace > loud.pace);
        assert!(Feel::of("Electrónica").vivid > 1.1);
        assert_eq!(Feel::of("Lo-fi house"), calm);
        assert_eq!((Feel::of("Acústica"), Feel::of("New Age")), (calm, calm));
        assert_eq!(Feel::of("Hip Hop"), Feel::of("trap"));
        assert!(Feel::of("Classic Rock").weight == 900);
        assert_eq!(Feel::of("Reggaetón"), Feel::of("salsa"));
        assert_eq!((Feel::of(""), Feel::of("Pop")), (Feel::PLAIN, Feel::PLAIN));
        for genre in ["", "jazz", "techno", "punk", "trap", "cumbia"] {
            let f = Feel::of(genre);
            assert!((700..=900).contains(&f.weight) && (1. ..=1.1).contains(&f.grow));
            assert!((200..=700).contains(&f.pace) && (0. ..=1.).contains(&f.beat));
        }
    }

    /// Canta la línea con el volumen que diga `level`, un trozo cada 40 ms.
    fn sing(k: &mut Karaoke, level: impl Fn(u64) -> f32, pitch: impl Fn(u64) -> Option<f32>) {
        k.start(line());
        for at in (0..=4_000).step_by(40) {
            k.hear(Voice {
                at,
                level: level(at),
                pitch: pitch(at),
            });
        }
    }

    #[test]
    fn singing_on_time_scores() {
        let mut k = Karaoke::default();
        let on = |t: u64| {
            if (1_000..3_200).contains(&t) {
                0.6
            } else {
                0.05
            }
        };
        sing(&mut k, on, |_| None);
        assert_eq!(
            k.close(),
            Some(Verdict {
                points: 100,
                grade: 3
            })
        );
        // Un segundo tarde, bastante menos; callado, nada.
        sing(&mut k, |t| on(t.saturating_sub(1_000)), |_| None);
        let late = k.close().unwrap();
        assert!((30..80).contains(&late.points), "{late:?}");
        sing(&mut k, |_| 0.05, |_| None);
        assert_eq!(
            k.close(),
            Some(Verdict {
                points: 0,
                grade: 0
            })
        );
        assert_eq!((k.lines, k.good, k.best, k.mute), (3, 1, 1, 1));
        // Una pausa no es una línea.
        k.start(Vec::new());
        assert_eq!((k.close(), k.lines), (None, 3));
    }

    #[test]
    fn a_fan_does_not_sing() {
        let mut k = Karaoke::default();
        sing(&mut k, |_| 0.4, |_| None);
        assert_eq!(k.close().unwrap().points, 0);
        // Y con el ventilador puesto, cantar sigue contando.
        sing(
            &mut k,
            |t| {
                if (1_000..3_200).contains(&t) {
                    0.8
                } else {
                    0.4
                }
            },
            |_| None,
        );
        assert!(k.close().unwrap().points > 95);
    }

    #[test]
    fn a_steady_note_is_worth_more() {
        let on = |t: u64| {
            if (1_000..3_200).contains(&t) {
                0.6
            } else {
                0.05
            }
        };
        let mut k = Karaoke::default();
        sing(&mut k, on, |_| Some(220.));
        assert_eq!(k.close().unwrap().points, 100);
        sing(&mut k, on, |t| {
            Some(if t / 40 % 2 == 0 { 220. } else { 300. })
        });
        assert_eq!(k.close().unwrap().points, 80);
        // Notas imposibles no rompen nada.
        sing(&mut k, on, |_| Some(0.));
        assert_eq!(k.close().unwrap().points, 100);
    }

    #[test]
    fn a_streak_adds_up_and_the_stars_follow_the_mean() {
        let on = |t: u64| {
            if (1_000..3_200).contains(&t) {
                0.6
            } else {
                0.05
            }
        };
        let mut k = Karaoke::default();
        assert_eq!(k.stars(), 0);
        for _ in 0..8 {
            sing(&mut k, on, |_| None);
            k.close();
        }
        assert_eq!((k.streak, k.best, k.stars()), (8, 8, 5));
        // 100, 110, 120, 130, 140 y luego 150.
        assert_eq!(k.total, 1_050);
        for _ in 0..8 {
            sing(&mut k, |_| 0.05, |_| None);
            k.close();
        }
        assert_eq!((k.streak, k.best, k.stars(), k.mute), (0, 8, 2, 8));
    }

    #[test]
    fn the_score_follows_the_lyrics() {
        let second = words([("y otra más", 3_200, 4_000)]);
        let mut k = Karaoke::default();
        let on = |k: &mut Karaoke, from: u64, to: u64| {
            for at in (from..=to).step_by(40) {
                let level = if at % 2_000 < 40 { 0.05 } else { 0.6 };
                k.hear(Voice {
                    at,
                    level,
                    pitch: None,
                });
            }
        };
        assert_eq!(k.follow(None, &[], 0), None);
        assert_eq!(k.follow(Some(0), &line(), 1_000), None);
        on(&mut k, 0, 3_200);
        // Acaba una y empieza la otra: solo se puntúa la que acabó.
        assert_eq!(k.follow(Some(0), &line(), 3_000), None);
        let verdict = k.follow(Some(1), &second, 3_212).unwrap();
        assert!(verdict.points > 90, "{verdict:?}");
        on(&mut k, 3_200, 4_000);
        // Tras la última no cambia la línea, y se puntúa una sola vez.
        assert!(k.follow(Some(1), &second, 4_012).unwrap().points > 90);
        assert_eq!(k.follow(Some(1), &second, 4_100), None);
        assert_eq!((k.lines, k.good), (2, 2));
        // Volver atrás, o saltar una línea a medias, no resta ni suma.
        assert_eq!(k.follow(Some(0), &line(), 1_000), None);
        assert_eq!(k.follow(Some(1), &second, 60_000), None);
        assert_eq!(k.follow(None, &[], 0), None);
        assert_eq!(k.lines, 2);
        // Empezando a mitad de línea, solo cuentan las palabras que faltan.
        assert_eq!(k.follow(Some(0), &line(), 2_000), None);
        on(&mut k, 2_000, 3_200);
        assert!(k.follow(Some(1), &second, 3_212).unwrap().points > 90);
    }

    #[test]
    fn a_translation_without_times_goes_in_order() {
        let lines = lrc("[00:01.00]el mar\n[00:03.00]la luz\n[00:05.00]fin");
        assert_eq!(
            notes(&lines, "the sea\nthe light"),
            ["the sea", "the light", ""]
        );
        assert_eq!(notes(&lines, "[00:03.00]the light"), ["", "the light", ""]);
        assert_eq!(notes(&lines, ""), ["", "", ""]);
        assert!(notes(&[], "nada").is_empty());
    }

    #[test]
    fn a_lost_piece_is_not_made_up() {
        let mut k = Karaoke::default();
        k.start(line());
        k.hear(Voice {
            at: 0,
            level: 0.05,
            pitch: None,
        });
        // Un solo trozo al final no vale por la línea entera.
        k.hear(Voice {
            at: 3_200,
            level: 0.9,
            pitch: None,
        });
        // Ni volver atrás en la canción.
        k.hear(Voice {
            at: 1_000,
            level: 0.9,
            pitch: None,
        });
        assert!(k.close().unwrap().points < 15);
    }

    fn times(d: &Draft) -> Vec<u64> {
        d.verses.iter().map(|v| v.at.unwrap()).collect()
    }

    #[test]
    fn a_draft_is_marked_line_by_line() {
        let text = "Se apagan las farolas\n\n  y el mar repite \n[Coro] quédate";
        let mut d = Draft::new("", text, "");
        assert_eq!((d.verses.len(), d.missing(), d.synced()), (3, 3, None));
        assert_eq!(d.verses[2].text, "(Coro) quédate");
        assert_eq!(d.mark(0, 1_230), 1);
        assert_eq!(d.mark(1, 4_000), 2);
        assert_eq!(d.mark(2, 65_050), 2);
        let saved = d.synced().unwrap();
        assert_eq!(
            saved,
            "[00:01.23]Se apagan las farolas\n[00:04.00]y el mar repite\n[01:05.05](Coro) quédate\n"
        );
        // Lo que se guarda es lo que se vuelve a leer.
        assert_eq!(Draft::new(&saved, "", "").verses, d.verses);
        d.undo();
        assert_eq!(d.missing(), 1);
        d.mark(9, 1);
        assert_eq!(d.missing(), 1);
    }

    #[test]
    fn a_draft_can_be_moved_cut_and_undone() {
        let start = "[00:01.00]a\n[00:02.00]b\n[00:03.00]c";
        let mut d = Draft::new(start, "", "");
        d.mark(1, 4_000);
        assert_eq!(d.states().collect::<Vec<_>>(), [0, 0, 2]);
        assert_eq!(
            [500, 1_000, 3_500, 4_000].map(|ms| d.sounding(ms)),
            [None, Some(0), Some(2), Some(1)]
        );
        // Al guardar va en orden.
        assert_eq!(
            d.synced().unwrap(),
            "[00:01.00]a\n[00:03.00]c\n[00:04.00]b\n"
        );
        d.nudge(Some(1), -2_500);
        d.nudge(None, -1_200);
        assert_eq!(times(&d), [0, 300, 1_800]);
        d.remove(0);
        d.insert(0);
        assert_eq!(d.states().collect::<Vec<_>>(), [0, 1, 0]);
        while d.can_undo() {
            d.undo();
        }
        assert_eq!(d, Draft::new(start, "", ""));
        // La memoria de lo hecho tiene un tope.
        (0..50).for_each(|_| d.insert(0));
        assert_eq!(d.past.len(), 20);
    }

    #[test]
    fn typing_is_undone_at_once() {
        let mut d = Draft::new("[00:01.00]a", "", "");
        for text in ["la", "la ", "la l", "la luz"] {
            d.write(0, false, text);
        }
        d.write(0, true, "the");
        d.write(0, true, "the light");
        d.write(7, true, "nadie");
        assert_eq!(
            (d.verses[0].text.as_str(), d.verses[0].note.as_str()),
            ("la luz", "the light")
        );
        d.undo();
        assert_eq!(
            (d.verses[0].text.as_str(), d.verses[0].note.as_str()),
            ("la luz", "")
        );
        d.undo();
        assert_eq!((d.verses[0].text.as_str(), d.can_undo()), ("a", false));
        d.write(0, false, &"ñ".repeat(2_000));
        assert_eq!(d.verses[0].text.chars().count(), MAX_TEXT);
    }

    #[test]
    fn the_translation_goes_with_its_line() {
        let mut d = Draft::new(
            "[00:01.00]el mar\n[00:03.00]la luz",
            "",
            "[00:03.00]the light\n[00:09.00]nadie",
        );
        assert_eq!(
            (d.verses[0].note.as_str(), d.verses[1].note.as_str()),
            ("", "the light")
        );
        // Se mueve con ella, y al guardar lleva los mismos tiempos.
        d.write(0, true, "the sea");
        d.nudge(Some(0), 2_500);
        assert_eq!(d.synced().unwrap(), "[00:03.00]la luz\n[00:03.50]el mar\n");
        assert_eq!(d.translation(), "[00:03.00]the light\n[00:03.50]the sea\n");
        // Sin tiempos va por orden, y las líneas vacías no la descolocan.
        let d = Draft::new("", "uno\n\ndos\ntres", "one\n\ntwo");
        assert_eq!(
            (d.plain().as_str(), d.translation().as_str()),
            ("uno\ndos\ntres", "one\ntwo\n\n")
        );
        assert_eq!(Draft::new("", &d.plain(), &d.translation()), d);
        assert_eq!(Draft::new("", "uno", "").translation(), "");
    }

    #[test]
    fn moving_a_line_keeps_the_time_of_its_words() {
        let start = "[00:01.00]<00:01.00>la <00:01.40>ñoñ<00:02.25>o luz\n";
        let mut d = Draft::new(start, "", "");
        assert_eq!(d.synced().unwrap(), start);
        d.nudge(None, -500);
        d.mark(0, 4_000);
        assert_eq!(
            d.synced().unwrap(),
            "[00:04.00]<00:04.00>la <00:04.40>ñoñ<00:05.25>o luz\n"
        );
        // Al cambiar el texto ya no se sabe dónde caen.
        d.write(0, false, "la luz");
        assert_eq!(d.synced().unwrap(), "[00:04.00]la luz\n");
        d.undo();
        assert!(d.synced().unwrap().contains("<00:04.40>"));
    }

    #[test]
    fn the_whole_text_can_be_pasted() {
        let mut d = Draft::new("[00:01.00]uno\n[00:09.00]dos", "", "[00:09.00]two");
        d.insert(0);
        d.write(1, false, "y medio");
        assert_eq!(d.whole(), "[00:01.00]uno\ny medio\n[00:09.00]dos\n");
        // Volver con lo mismo no es un cambio.
        let steps = d.past.len();
        d.read(&d.whole());
        assert_eq!(d.past.len(), steps);
        // Una letra de fuera: cabeceras, estribillo repetido y líneas sueltas.
        d.read("[ar: Marea Alta]\n[00:20.00][00:05.00]dos\n[00:01.00]uno\r\n");
        assert_eq!(times(&d), [1_000, 5_000, 20_000]);
        assert_eq!(
            (d.verses[1].note.as_str(), d.verses[2].note.as_str()),
            ("two", "two")
        );
        d.read("uno\n\n[Coro]\n[00:09.00]dos");
        assert_eq!((d.missing(), d.verses[1].text.as_str()), (2, "(Coro)"));
        d.spread();
        assert_eq!(times(&d), [3_000, 6_000, 9_000]);
        d.read(&"x\n".repeat(2_000));
        assert_eq!(d.verses.len(), MAX_VERSES);
        // Sin nada marcado, cada tres segundos.
        let mut d = Draft::new("", "a\nb", "");
        d.spread();
        assert_eq!(times(&d), [3_000, 6_000]);
    }
}
